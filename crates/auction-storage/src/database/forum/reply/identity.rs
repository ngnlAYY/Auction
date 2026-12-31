//! 论坛稳定数字账号与可变 MM 玩家名称的 Users-owner 解析。

use auction_application::core::ApplicationError;
use auction_application::forum::ForumBidderIdentity;
use auction_domain::valid_text;
use auction_domain::{UserId, World};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;

use super::validation::{MAX_FORUM_ACCOUNT_ID_BYTES, MAX_PLAYER_NAME_BYTES};
use crate::database::DatabaseStore;
use crate::database::forum::sync::validation::valid_decimal_id;
use crate::database::operations::audit_health::AuditWriteResult as _;
use crate::database::storage_error_from;

enum ResolveError {
    Sqlx { error: sqlx::Error, context: &'static str },
    App(ApplicationError),
}

impl ResolveError {
    fn retryable(&self) -> bool {
        matches!(
            self,
            Self::Sqlx { error, .. } if crate::database::observed_serialization_conflict(error)
        )
    }

    fn into_app(self) -> ApplicationError {
        match self {
            Self::Sqlx { error, context } => storage_error_from(error, context),
            Self::App(error) => error,
        }
    }
}

fn sql_err(error: sqlx::Error, context: &'static str) -> ResolveError {
    ResolveError::Sqlx { error, context }
}

/// 写 users 时撞上用户名或 game_player_id 唯一键：这是权威的身份冲突，不是暂时失败。
/// 保护不变量：用户名与 game_player_id 全局唯一；冲突失败关闭为身份拒绝（让 Worker 跳过该楼层），
/// 不改写他人行；拒绝文本是静态字符串，不含对方用户标识。只认这四个具名约束，其余 23505 原样上抛。
fn unique_name_conflict(error: sqlx::Error, context: &'static str) -> ResolveError {
    let name_conflict = error.as_database_error().is_some_and(|database| {
        database.code().as_deref() == Some("23505")
            && matches!(
                database.constraint(),
                Some(
                    "users_username_key"
                        | "users_game_player_id_key"
                        | "users_username_case_insensitive_unique"
                        | "users_game_player_id_case_insensitive_unique"
                )
            )
    });
    if name_conflict {
        return name_taken_rejection();
    }
    sql_err(error, context)
}

fn name_taken_rejection() -> ResolveError {
    ResolveError::App(ApplicationError::ForumIdentityRejected("论坛显示名已被其他用户占用"))
}

/// 预检显示名是否已被其他用户占用（用户名与 game_player_id 两个大小写不敏感唯一键）。
/// 事务为 Serializable：并发提交的同名行要么在此被读到，要么在提交时 40001 重试后再被读到；
/// 仍漏过的写写竞争由 `unique_name_conflict` 兜底。
async fn ensure_name_available(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    player_name: &str,
    exclude_user_id: Option<Uuid>,
) -> Result<(), ResolveError> {
    let taken = sqlx::query(
        "SELECT 1 FROM public.users
         WHERE (lower(username) = lower($1) OR lower(game_player_id) = lower($1))
           AND ($2::uuid IS NULL OR id <> $2)
         LIMIT 1",
    )
    .bind(player_name)
    .bind(exclude_user_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| sql_err(error, "检查论坛显示名占用失败"))?;
    if taken.is_some() {
        return Err(name_taken_rejection());
    }
    Ok(())
}

struct LockedUserRow {
    id: Uuid,
    key_status: String,
    username: String,
    forum_account_id: Option<String>,
}

/// 按论坛 `showuser` 数字键解析用户；名称变化只更新 MM/展示名，不改变稳定账号归属。
pub(super) async fn resolve_bidder_postgres(
    store: &DatabaseStore,
    world: World,
    external_account_id: &str,
    player_name: &str,
) -> Result<ForumBidderIdentity, ApplicationError> {
    if !valid_decimal_id(external_account_id, MAX_FORUM_ACCOUNT_ID_BYTES)
        || !valid_text(player_name, MAX_PLAYER_NAME_BYTES)
    {
        return Err(ApplicationError::ForumIdentityRejected("论坛账号数字 ID 或玩家名称无效"));
    }
    let world_id = world.as_str();
    crate::database::retry_serializable(
        store.pool(),
        auction_observability::DatabaseTransactionOwner::PublicIdentity,
        ResolveError::retryable,
        || resolve_bidder_once(store, world_id, external_account_id, player_name),
    )
    .await
    .map_err(ResolveError::into_app)
}

async fn resolve_bidder_once(
    store: &DatabaseStore,
    world_id: &str,
    external_account_id: &str,
    player_name: &str,
) -> Result<ForumBidderIdentity, ResolveError> {
    let mut transaction = store
        .pool()
        .begin_serializable()
        .await
        .map_err(|error| sql_err(error, "开启论坛身份事务失败"))?;
    // 同一 showuser 在 main/isekai 必须串行决定唯一 Users owner；行锁遵循 users -> forum_bidder_identities。
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(external_account_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| sql_err(error, "锁定论坛账号数字 ID 失败"))?;

    // 先只读快照确定归属用户，再按全局锁序先锁 users、后按 id 升序锁 forum_bidder_identities 并复核。
    let snapshot_identities = sqlx::query(
        "SELECT id, world_id, external_account_id, user_id, registration_state, status
         FROM public.forum_bidder_identities
         WHERE provider = 'ehentai' AND external_account_id = $1
         ORDER BY id",
    )
    .bind(external_account_id)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| sql_err(error, "读取论坛账号跨世界归属失败"))?;

    let mut linked_user_id: Option<Uuid> = None;
    let mut snapshot_world_identity = false;
    for row in snapshot_identities {
        let identity_id: Uuid =
            row.try_get("id").map_err(|error| sql_err(error, "读取论坛身份标识失败"))?;
        let row_world_id: String =
            row.try_get("world_id").map_err(|error| sql_err(error, "读取论坛身份世界失败"))?;
        let canonical_external_account_id: String = row
            .try_get("external_account_id")
            .map_err(|error| sql_err(error, "读取论坛账号数字 ID 失败"))?;
        let user_id: Uuid =
            row.try_get("user_id").map_err(|error| sql_err(error, "读取论坛账号归属用户失败"))?;
        let registration_state: String = row
            .try_get("registration_state")
            .map_err(|error| sql_err(error, "读取论坛身份注册状态失败"))?;
        let identity_status: String =
            row.try_get("status").map_err(|error| sql_err(error, "读取论坛身份状态失败"))?;
        if identity_id.is_nil()
            || user_id.is_nil()
            || identity_status != "active"
            || !matches!(registration_state.as_str(), "forum_only" | "mm_bound")
            || canonical_external_account_id != external_account_id
            || linked_user_id.is_some_and(|existing_user_id| existing_user_id != user_id)
        {
            return Err(ResolveError::App(ApplicationError::ForumIdentityRejected(
                "论坛账号跨世界身份已阻止或稳定归属不一致",
            )));
        }
        linked_user_id = Some(user_id);
        if row_world_id == world_id {
            snapshot_world_identity = true;
        }
    }

    let user_rows = sqlx::query(
        "SELECT account.id, account.status, account.key_status, account.username,
                account.forum_account_id
         FROM public.users AS account
         WHERE ($1::uuid IS NOT NULL AND account.id = $1)
            OR ($1::uuid IS NULL AND (
                account.forum_account_id = $2
                OR (account.forum_account_id IS NULL AND lower(account.username) = lower($3))
            ))
         ORDER BY account.id
         FOR UPDATE OF account",
    )
    .bind(linked_user_id)
    .bind(external_account_id)
    .bind(player_name)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| sql_err(error, "读取论坛账号对应用户失败"))?;
    if user_rows.len() > 1 {
        return Err(ResolveError::App(ApplicationError::ForumIdentityRejected(
            "论坛账号数字 ID 与玩家名称指向不同用户",
        )));
    }

    let existing_user = if let Some(row) = user_rows.first() {
        let user_id: Uuid =
            row.try_get("id").map_err(|error| sql_err(error, "读取论坛用户标识失败"))?;
        let user_status: String =
            row.try_get("status").map_err(|error| sql_err(error, "读取论坛用户状态失败"))?;
        let key_status: String = row
            .try_get("key_status")
            .map_err(|error| sql_err(error, "读取论坛用户 key 状态失败"))?;
        let username: String =
            row.try_get("username").map_err(|error| sql_err(error, "读取论坛玩家名称失败"))?;
        let forum_account_id: Option<String> = row
            .try_get("forum_account_id")
            .map_err(|error| sql_err(error, "读取用户论坛账号 ID 失败"))?;
        if user_id.is_nil()
            || user_status != "active"
            || !matches!(key_status.as_str(), "active" | "revoked")
            || !valid_text(&username, MAX_PLAYER_NAME_BYTES)
            || linked_user_id.is_some_and(|existing_user_id| existing_user_id != user_id)
            || forum_account_id.as_deref().is_some_and(|value| value != external_account_id)
            || (!snapshot_world_identity
                && key_status == "revoked"
                && linked_user_id != Some(user_id))
        {
            return Err(ResolveError::App(ApplicationError::ForumIdentityRejected(
                "论坛玩家对应用户已被阻止或账号归属无法证明",
            )));
        }
        Some(LockedUserRow { id: user_id, key_status, username, forum_account_id })
    } else {
        if linked_user_id.is_some() {
            return Err(ResolveError::App(ApplicationError::ForumIdentityRejected(
                "论坛账号既有归属用户不存在",
            )));
        }
        None
    };

    let user_id = if let Some(ref user) = existing_user {
        user.id
    } else {
        // 未绑定论坛的同名用户已在上面被复用；此处命中的是绑定了别的论坛账号的同名用户，
        // 或 game_player_id 与用户名不一致、恰好等于该显示名的用户。
        ensure_name_available(&mut transaction, player_name, None).await?;
        let new_user_id = Uuid::new_v4();
        // 占位哈希只承担唯一性：纳入新用户 ID，Admin 把某论坛账号改判给别的 showuser 后，原账号
        // 仍能建立新用户，不与遗留行的占位哈希相撞。
        let placeholder = revoked_key_placeholder_hash(new_user_id, world_id, external_account_id);
        // 论坛证据只建立 revoked 占位 Key；不得自动授予 Public 登录能力。
        sqlx::query(
            "INSERT INTO public.users
                (id, username, status, public_key_hash, game_player_id, forum_account_id,
                 key_status, state_version, created_at, updated_at)
             VALUES ($1, $2, 'active', $3, $2, $4, 'revoked', 1,
                     transaction_timestamp(), transaction_timestamp())",
        )
        .bind(new_user_id)
        .bind(player_name)
        .bind(placeholder)
        .bind(external_account_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| unique_name_conflict(error, "创建论坛 forum-only 用户失败"))?;
        new_user_id
    };

    let locked_identities = sqlx::query(
        "SELECT id, world_id, provider, external_account_id, user_id, registration_state, status
         FROM public.forum_bidder_identities
         WHERE user_id = $1
            OR (provider = 'ehentai' AND external_account_id = $2)
         ORDER BY id
         FOR UPDATE",
    )
    .bind(user_id)
    .bind(external_account_id)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| sql_err(error, "锁定论坛玩家身份失败"))?;

    let mut world_identity: Option<(Uuid, String)> = None;
    for row in locked_identities {
        let row_id: Uuid =
            row.try_get("id").map_err(|error| sql_err(error, "读取论坛身份标识失败"))?;
        let row_world_id: String =
            row.try_get("world_id").map_err(|error| sql_err(error, "读取论坛身份世界失败"))?;
        let row_provider: String =
            row.try_get("provider").map_err(|error| sql_err(error, "读取论坛身份来源失败"))?;
        let row_external_account_id: String = row
            .try_get("external_account_id")
            .map_err(|error| sql_err(error, "读取论坛账号数字 ID 失败"))?;
        let row_user_id: Uuid =
            row.try_get("user_id").map_err(|error| sql_err(error, "读取论坛账号归属用户失败"))?;
        let row_registration_state: String = row
            .try_get("registration_state")
            .map_err(|error| sql_err(error, "读取论坛身份注册状态失败"))?;
        let row_status: String =
            row.try_get("status").map_err(|error| sql_err(error, "读取论坛身份状态失败"))?;
        if row_provider == "ehentai" && row_external_account_id == external_account_id {
            if row_user_id != user_id {
                return Err(ResolveError::App(ApplicationError::ForumIdentityRejected(
                    "论坛账号跨世界稳定归属不一致",
                )));
            }
            if row_status != "active"
                || !matches!(row_registration_state.as_str(), "forum_only" | "mm_bound")
            {
                return Err(ResolveError::App(ApplicationError::ForumIdentityRejected(
                    "论坛身份已被阻止或稳定账号归属不一致",
                )));
            }
        }
        if row_provider == "ehentai" && row_world_id == world_id {
            if row_external_account_id != external_account_id {
                return Err(ResolveError::App(ApplicationError::ForumIdentityRejected(
                    "论坛玩家对应用户已被阻止或账号归属无法证明",
                )));
            }
            world_identity = Some((row_id, row_registration_state));
        }
    }

    if let Some(ref user) = existing_user {
        update_user_identity(
            &mut transaction,
            user.id,
            world_id,
            external_account_id,
            player_name,
            &user.username,
            user.forum_account_id.as_deref(),
        )
        .await?;
    }

    if let Some((identity_id, registration_state)) = world_identity {
        let next_registration_state =
            if existing_user.as_ref().is_some_and(|user| user.key_status == "active") {
                "mm_bound"
            } else {
                registration_state.as_str()
            };
        sqlx::query(
            "UPDATE public.forum_bidder_identities
             SET display_name = $1,
                 registration_state = $2,
                 updated_at = transaction_timestamp()
             WHERE id = $3
               AND (display_name IS DISTINCT FROM $1
                    OR registration_state IS DISTINCT FROM $2)",
        )
        .bind(player_name)
        .bind(next_registration_state)
        .bind(identity_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| sql_err(error, "更新论坛玩家身份失败"))?;
    } else {
        let registration_state =
            if existing_user.as_ref().is_some_and(|user| user.key_status == "active") {
                "mm_bound"
            } else {
                "forum_only"
            };
        sqlx::query(
            "INSERT INTO public.forum_bidder_identities
                (id, world_id, provider, external_account_id, display_name,
                 user_id, registration_state, status, created_at, updated_at)
             VALUES ($1, $2, 'ehentai', $3, $4, $5, $6, 'active',
                     transaction_timestamp(), transaction_timestamp())",
        )
        .bind(Uuid::new_v4())
        .bind(world_id)
        .bind(external_account_id)
        .bind(player_name)
        .bind(user_id)
        .bind(registration_state)
        .execute(&mut *transaction)
        .await
        .map_err(|error| sql_err(error, "保存论坛玩家身份失败"))?;
    }

    transaction.commit().await.map_err(|error| sql_err(error, "提交论坛身份事务失败"))?;
    Ok(ForumBidderIdentity {
        user_id: UserId::from_uuid(user_id),
        external_account_id: external_account_id.to_owned(),
        player_name: player_name.to_owned(),
    })
}

async fn update_user_identity(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    user_id: Uuid,
    world_id: &str,
    forum_account_id: &str,
    player_name: &str,
    previous_username: &str,
    previous_forum_account_id: Option<&str>,
) -> Result<(), ResolveError> {
    if previous_username == player_name && previous_forum_account_id == Some(forum_account_id) {
        return Ok(());
    }
    // 在写 history 与审计之前判定，拒绝时整个事务回滚，不留痕；不改写被占名用户的行。
    ensure_name_available(transaction, player_name, Some(user_id)).await?;
    let history_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.forum_identity_history
            (id, user_id, world_id, provider, external_account_id,
             previous_username, next_username, previous_forum_account_id,
             next_forum_account_id, created_at)
         VALUES ($1, $2, $3, 'ehentai', $4, $5, $6, $7, $4,
                 transaction_timestamp())",
    )
    .bind(history_id)
    .bind(user_id)
    .bind(world_id)
    .bind(forum_account_id)
    .bind(previous_username)
    .bind(player_name)
    .bind(previous_forum_account_id)
    .execute(&mut **transaction)
    .await
    .map_err(|error| sql_err(error, "追加论坛身份变更历史失败"))?;
    sqlx::query(
        "INSERT INTO public.audit_records
            (id, occurred_at, actor_type, actor_id, action, entity_type, entity_id,
             result, source, metadata)
         VALUES ($1, transaction_timestamp(), 'worker', 'forum-sync',
                 'user.forum_identity_synced', 'user', $2, 'success', 'worker',
                 jsonb_build_object('history_id', $3, 'world_id', $4,
                                    'provider', 'ehentai', 'external_account_id', $5))",
    )
    .bind(Uuid::new_v4())
    .bind(user_id.to_string())
    .bind(history_id)
    .bind(world_id)
    .bind(forum_account_id)
    .execute(&mut **transaction)
    .await
    .record_audit_failure()
    .map_err(|error| sql_err(error, "追加论坛身份审计记录失败"))?;
    // 用户快照时间不倒退；旧 MM 记录可能带有偏快的外部时间，不能让后续论坛绑定破坏投影。
    sqlx::query(
        "UPDATE public.users
         SET username = $1,
             game_player_id = $1,
             forum_account_id = $2,
             state_version = CASE
                 WHEN username IS DISTINCT FROM $1 OR forum_account_id IS DISTINCT FROM $2
                 THEN state_version + 1
                 ELSE state_version
             END,
             updated_at = CASE
                 WHEN username IS DISTINCT FROM $1 OR forum_account_id IS DISTINCT FROM $2
                 THEN GREATEST(created_at, updated_at, transaction_timestamp())
                 ELSE updated_at
             END
         WHERE id = $3",
    )
    .bind(player_name)
    .bind(forum_account_id)
    .bind(user_id)
    .execute(&mut **transaction)
    .await
    .map_err(|error| unique_name_conflict(error, "同步论坛账号与玩家名称失败"))?;
    Ok(())
}

fn revoked_key_placeholder_hash(
    user_id: Uuid,
    world_id: &str,
    external_account_id: &str,
) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(b"auction/forum-revoked-key-placeholder/v1\0");
    hasher.update(user_id.as_bytes());
    hasher.update(world_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(external_account_id.as_bytes());
    hasher.finalize().to_vec()
}
