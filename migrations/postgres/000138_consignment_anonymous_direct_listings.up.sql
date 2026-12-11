-- 寄售：未登录登记人以自填 HV 角色名登记非寄售挂单。
-- owner: auction-storage（consignment_listings 卖家身份、命令账本 actor 闭集与登记事件门）
-- 不变量 1、2、3、6、7、8：
--   - 挂单卖家二选一：本站账户 seller_user_id，或自填游戏名 seller_game_name；后者只能是非寄售（direct）。
--   - 匿名登记的命令账本 actor_kind = 'anonymous'，只允许 register，actor_ref 是原样自填名；
--     登记事件仍须同事务匹配命令（000132 起的事件门），名称必须与挂单逐字节一致。
--   - 同名（lower）同世界同装备至多一条未终结的匿名挂单；匿名挂单的自填名登记后不可改。
--   - 匿名挂单不能改价（改价门要求 actor_ref 等于账户 ID，NULL 失败关闭）；v2 撤回只接受与自填名
--     lower 等值的本站账户；过期、Admin 下架与强制终止沿用原有路径。
--   - 名称不含装备链接、key 或行分隔符（consignment_safe_observation_text），不让秘密经名称落库。
-- 等级：breaking。旧程序把 seller_user_id 解码为非空，读到匿名挂单会失败；须在停机门禁下与同版程序一起切换。

ALTER TABLE public.consignment_listings
    ALTER COLUMN seller_user_id DROP NOT NULL,
    ADD COLUMN seller_game_name text,
    ADD CONSTRAINT consignment_listing_seller CHECK ((
        CASE WHEN seller_user_id IS NULL
            THEN mode = 'direct' AND public.consignment_safe_observation_text(seller_game_name, 128)
            ELSE seller_game_name IS NULL
        END
    ) IS TRUE);

-- 匿名挂单的同名同装备占用（账户挂单由 consignment_listings_seller_active_idx 约束）。
CREATE UNIQUE INDEX consignment_listings_anonymous_active_idx
    ON public.consignment_listings (lower(seller_game_name), world_id, external_equipment_id)
    WHERE seller_user_id IS NULL AND state IN ('resolving', 'displayed', 'awaiting_deposit', 'available');
-- 按自填名计数（每小时登记数、未终结挂单数）与同名账户列出自己的匿名挂单。
CREATE INDEX consignment_listings_anonymous_seller_idx
    ON public.consignment_listings (lower(seller_game_name), created_at DESC, id DESC)
    WHERE seller_user_id IS NULL;
-- 全站匿名 resolving 总量上限的计数。
CREATE INDEX consignment_listings_anonymous_resolving_idx
    ON public.consignment_listings (created_at)
    WHERE seller_user_id IS NULL AND state = 'resolving';

-- 自填名与账户 ID 一样属于挂单的不可变身份；运行账号本就没有该列的 UPDATE 权限，这里对所有角色兜底。
CREATE FUNCTION public.consignment_guard_listing_seller_name() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF NEW.seller_game_name IS DISTINCT FROM OLD.seller_game_name THEN
        RAISE EXCEPTION '寄售挂单的卖家游戏名不可修改'
            USING ERRCODE = '23514', CONSTRAINT = 'consignment_listing_seller';
    END IF;
    RETURN NEW;
END
$function$;
REVOKE ALL ON FUNCTION public.consignment_guard_listing_seller_name() FROM PUBLIC;
CREATE TRIGGER consignment_guard_listing_seller_name
    BEFORE UPDATE OF seller_game_name ON public.consignment_listings
    FOR EACH ROW EXECUTE FUNCTION public.consignment_guard_listing_seller_name();;;;

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (138, 'breaking');
