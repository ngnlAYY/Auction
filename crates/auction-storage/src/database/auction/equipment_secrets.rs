//! PostgreSQL 装备 key 密文信封的统一只读 owner；写入仍在 Admin/MoogleMail intake 权威事务内。
//! 运行时读取共享同一列集合、结构校验和缺行语义，避免 Public 与 Worker 各自复制 secret SQL。

use auction_domain::{EquipmentId, EquipmentKeyEnvelope, World};
use sqlx::postgres::PgRow;
use sqlx::{Decode, Postgres, Row, Type};

use crate::database::TrackedPool;

/// 存储读取失败分类；外层按自己的应用端口映射为安全错误。
pub(in crate::database) enum EquipmentSecretReadError {
    Unavailable,
    Mismatch,
}

/// 不含明文 key 的数据库密文投影。
pub(in crate::database) struct StoredEquipmentSecret {
    pub equipment_id: EquipmentId,
    pub world_id: String,
    pub external_equipment_id: String,
    pub envelope: EquipmentKeyEnvelope,
}

/// 按装备 owner UUID 读取并校验密文信封；缺行保持为 `None`。
pub(in crate::database) async fn read_stored_equipment_secret_postgres(
    pool: &TrackedPool<sqlx::Postgres>,
    equipment_id: EquipmentId,
) -> Result<Option<StoredEquipmentSecret>, EquipmentSecretReadError> {
    let mut secrets = read_stored_equipment_secrets_postgres(pool, &[equipment_id]).await?;
    Ok(secrets.pop())
}

/// 按装备 owner UUID 批量读取密文信封；返回顺序不承诺与输入一致，调用方必须按 owner 重新绑定。
pub(in crate::database) async fn read_stored_equipment_secrets_postgres(
    pool: &TrackedPool<sqlx::Postgres>,
    equipment_ids: &[EquipmentId],
) -> Result<Vec<StoredEquipmentSecret>, EquipmentSecretReadError> {
    if equipment_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut owner_ids = equipment_ids.iter().map(|id| id.as_uuid()).collect::<Vec<_>>();
    if owner_ids.iter().any(uuid::Uuid::is_nil) {
        return Err(EquipmentSecretReadError::Mismatch);
    }
    owner_ids.sort_unstable();
    owner_ids.dedup();

    let rows = sqlx::query(
        "SELECT equipment.id AS equipment_id,
                equipment.world_id,
                equipment.external_equipment_id,
                equipment_secrets.ciphertext,
                equipment_secrets.nonce,
                equipment_secrets.encryption_key_id,
                equipment_secrets.fingerprint
         FROM public.equipment AS equipment
         INNER JOIN public.equipment_secrets
             ON equipment_secrets.equipment_id = equipment.id
         WHERE equipment.id = ANY($1::uuid[])
         ORDER BY equipment.id",
    )
    .bind(owner_ids)
    .fetch_all(pool)
    .await
    .map_err(|error| {
        crate::database::log_discarded_sql_error(
            &error,
            "equipment_secret_read_failed",
            "读取装备密文信封失败",
        );
        EquipmentSecretReadError::Unavailable
    })?;
    rows.into_iter().map(map_stored_equipment_secret).collect()
}

fn map_stored_equipment_secret(
    row: PgRow,
) -> Result<StoredEquipmentSecret, EquipmentSecretReadError> {
    let stored_equipment_id: uuid::Uuid =
        secret_column(&row, "equipment_id", "读取装备密文信封标识失败")?;
    let world_id: String = secret_column(&row, "world_id", "读取装备密文信封世界失败")?;
    let external_equipment_id: String =
        secret_column(&row, "external_equipment_id", "读取装备密文信封外部标识失败")?;
    let ciphertext: Vec<u8> = secret_column(&row, "ciphertext", "读取装备密文信封密文失败")?;
    let nonce: Vec<u8> = secret_column(&row, "nonce", "读取装备密文信封随机数失败")?;
    let encryption_key_id: String =
        secret_column(&row, "encryption_key_id", "读取装备密文信封密钥标识失败")?;
    let fingerprint: String = secret_column(&row, "fingerprint", "读取装备密文信封指纹失败")?;

    if stored_equipment_id.is_nil()
        || !World::is_code(world_id.as_str())
        || external_equipment_id.is_empty()
        || external_equipment_id != external_equipment_id.trim()
        || external_equipment_id.chars().any(char::is_control)
    {
        return Err(EquipmentSecretReadError::Mismatch);
    }
    let envelope = EquipmentKeyEnvelope::new(ciphertext, nonce, encryption_key_id, fingerprint)
        .map_err(|_| EquipmentSecretReadError::Mismatch)?;
    Ok(StoredEquipmentSecret {
        equipment_id: EquipmentId::from_uuid(stored_equipment_id),
        world_id,
        external_equipment_id,
        envelope,
    })
}

/// 读取信封投影的一列；解码失败记固定日志并按投影损坏失败关闭。
fn secret_column<'r, T>(
    row: &'r PgRow,
    name: &str,
    message: &'static str,
) -> Result<T, EquipmentSecretReadError>
where
    T: Decode<'r, Postgres> + Type<Postgres>,
{
    row.try_get(name).map_err(|error| {
        crate::database::log_discarded_sql_error(
            &error,
            "equipment_secret_projection_mismatch",
            message,
        );
        EquipmentSecretReadError::Mismatch
    })
}
