//! 测量 v2 本人与 Admin 分页 SQL 在较大历史库中的访问路径。

use std::io::{Write, stdout};

use auction_application::consignment::{AdminListingQuery, PrivateListingQuery};
use auction_domain::World;
use auction_domain::consignment::ListingMode;

use super::fixture::{Fixture, SELLER, batch, private_query, seller};

#[tokio::test]
async fn postgres_read_access_paths_with_large_history() {
    let fixture = Fixture::new().await;
    fixture.lot("main", "00042", 1).await;
    let mut tx = fixture.pool().begin().await.unwrap();
    batch(&mut tx, &format!(r#"
        INSERT INTO public.equipment (id,world_id,external_equipment_id,name,category,collected_at)
        SELECT gen_random_uuid(),'main',(100000+n)::text,'Fake Equipment','Weapon',statement_timestamp()
        FROM generate_series(1,20000) n;
        INSERT INTO public.lots
            (id,auction_id,equipment_id,lot_number,status,start_price,category_key,category_number)
        SELECT gen_random_uuid(),a.id,e.id,row_number() OVER ()::integer + 1,'unsold',50000,'Weapon',
               row_number() OVER ()::integer + 1
        FROM public.auctions a CROSS JOIN public.equipment e
        WHERE a.sequence=1 AND e.external_equipment_id <> '00042';

        INSERT INTO public.users(id,username,public_key_hash)
        SELECT md5('p2r-seller-' || n)::uuid, 'Fake Plan Seller ' || n,
               decode(repeat(md5('p2r-key-' || n), 2), 'hex')
        FROM generate_series(1,99) n;

        -- 仅计划用的合成历史，隔离的夹具库内仍保留行形状和唯一约束。
        ALTER TABLE public.consignment_listings DISABLE TRIGGER USER;
        INSERT INTO public.consignment_listings
            (id,seller_user_id,world_id,external_equipment_id,mode,state,price,pricing_version,fee_bps,
             state_version,service_epoch,blacklist_count_at_register,blacklist_baseline_ids,reason_code,
             created_at,updated_at,expires_at,registration_xact_id)
        SELECT gen_random_uuid(),CASE WHEN n <= 300 THEN '{SELLER}'::uuid
                   ELSE md5('p2r-seller-' || ((n-1)/300))::uuid END,
               CASE WHEN n <= 400 THEN 'main' ELSE 'isekai' END,
               CASE WHEN n = 1 THEN '42' ELSE (n+50000)::text END,
               CASE WHEN n <= 400 THEN 'direct' ELSE 'consigned' END,
               'closed',101,1,CASE WHEN n <= 400 THEN 0 ELSE 500 END,2,1,0,ARRAY[]::uuid[],'seller_cancelled',
               statement_timestamp() - interval '1 day',
               statement_timestamp() - n * interval '1 second',
               statement_timestamp() + interval '1 hour', pg_current_xact_id()
        FROM generate_series(1,30000) n;
        INSERT INTO public.consignment_snapshots
            (id,listing_id,generation,adapter,observed_at,digest,world_id,external_equipment_id,
             name,category,level_kind,level_number,tradeable,owner_name,stat_groups)
        SELECT gen_random_uuid(),l.id,1,'hvdata-equip-v1',l.updated_at,decode(repeat('11',32),'hex'),
               l.world_id,l.external_equipment_id,'Fake Equipment','Weapon','assigned',100,true,'FakeSeller','[]'
        FROM public.consignment_listings l WHERE l.world_id='main';
        UPDATE public.consignment_listings l
        SET state='displayed',reason_code=NULL,current_snapshot_id=s.id
        FROM public.consignment_snapshots s WHERE s.listing_id=l.id;
        SET CONSTRAINTS ALL IMMEDIATE;
        ALTER TABLE public.consignment_listings ENABLE TRIGGER USER;
    "#)).await;
    tx.commit().await.unwrap();
    fixture.sql("ANALYZE").await;
    let filtered = PrivateListingQuery {
        world: Some(World::Main),
        mode: Some(ListingMode::Direct),
        ..private_query()
    };
    let owned = AdminListingQuery { seller_user_id: Some(seller()), listings: private_query() };
    let plans = fixture.store.test_consignment_read_plans(owned, filtered).await.unwrap();
    for (name, plan) in &plans {
        writeln!(stdout().lock(), "\n2R PG18 {name}\n{}", plan.join("\n")).unwrap();
        assert!(plan.iter().any(|row| row.contains("Buffers: shared")));
    }
    let owned_page =
        plans.iter().find(|(name, _)| *name == "owned_page").map(|(_, rows)| rows).unwrap();
    // 有效原因逐行判定碰撞，取页必须经两条索引而不是扫描全部装备与 lot。
    for index in ["equipment_consignment_eid_alias_idx", "lots_equipment_id_idx"] {
        assert!(
            owned_page.iter().any(|row| row.contains(index) && !row.contains("never executed")),
            "碰撞检查缺少索引 {index}"
        );
    }
    let admin_seller =
        plans.iter().find(|(name, _)| *name == "admin_seller").map(|(_, rows)| rows).unwrap();
    // 卖家筛选取页：规划器可按卖家索引取全部再排序，也可沿全局 (updated_at, id) 索引带过滤读到页大小即停
    // （占比 1% 时预计读约 2000 行）；两者都不是整表读后排序。
    assert!(
        admin_seller.iter().any(|row| {
            row.contains("consignment_listings_seller_idx")
                || row.contains("consignment_listings_updated_idx")
        }),
        "Admin 卖家筛选页应走卖家索引或全局时间索引"
    );
    // 本人取页与计数：账户支与匿名同名支各走卖家索引，不整表扫描挂单。
    for name in ["owned_page", "owned_count"] {
        let plan = plans.iter().find(|(plan, _)| *plan == name).map(|(_, rows)| rows).unwrap();
        // 取页带 LIMIT 时规划器也可沿全局 (updated_at, id) 索引带过滤读到页大小即停，不整表读后排序。
        let by_time = name == "owned_page"
            && plan.iter().any(|row| {
                row.contains("consignment_listings_updated_idx") && !row.contains("never executed")
            });
        for index in
            ["consignment_listings_seller_idx", "consignment_listings_anonymous_seller_idx"]
                .into_iter()
                .filter(|_| !by_time)
        {
            assert!(
                plan.iter().any(|row| row.contains(index) && !row.contains("never executed")),
                "{name} 缺少索引 {index}"
            );
        }
        assert!(
            !plan.iter().any(|row| row.contains("Seq Scan on consignment_listings ")),
            "{name} 整表扫描了挂单"
        );
    }
    // Admin 无筛选页按 (updated_at, id) 倒序读到页大小即停：走全局排序索引、没有 Sort 节点。
    let admin_unfiltered =
        plans.iter().find(|(name, _)| *name == "admin_unfiltered").map(|(_, rows)| rows).unwrap();
    assert!(
        admin_unfiltered.iter().any(|row| row.contains("consignment_listings_updated_idx")
            && !row.contains("never executed")),
        "Admin 无筛选页缺少索引 consignment_listings_updated_idx"
    );
    // 根 Limit 的直接子节点不能是 Sort（各行内 LATERAL 里的 Sort 只排单个挂单的几行，不计入）。
    let first_child = admin_unfiltered
        .iter()
        .find(|row| row.trim_start().starts_with("->"))
        .expect("计划应有子节点");
    assert!(!first_child.contains("Sort"), "Admin 无筛选页不应先排序再取页：{first_child}");
    // 无有效态筛选的计数免连接：只数挂单表，不触碰账户与准入连接。
    let admin_count =
        plans.iter().find(|(name, _)| *name == "admin_count").map(|(_, rows)| rows).unwrap();
    assert!(
        !admin_count
            .iter()
            .any(|row| row.contains(" on users ") || row.contains("consignment_lookup_control")),
        "Admin 无筛选计数不应连接账户与准入"
    );
    let count_text = admin_count.iter().find(|row| row.contains("rows=30000")).is_some();
    assert!(count_text, "计数应扫过全部 30000 条挂单：{admin_count:?}");
}
