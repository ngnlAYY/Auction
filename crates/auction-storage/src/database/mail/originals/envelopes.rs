//! 寄件装备凭证信封写入：与引用它的观察、决定同事务。

use auction_application::consignment::SealedMailEvidence;
use auction_time::Timestamp;
use sqlx::PgConnection;

use crate::database::consignment::commands::errors::WriteError;

/// 写入本次观察引用的装备凭证信封；同一原信的同一装备引用固定，重复写入保留首次密文。
pub(crate) async fn insert_evidence_envelopes(
    connection: &mut PgConnection,
    envelopes: &[SealedMailEvidence],
    now: Timestamp,
) -> Result<(), WriteError> {
    for envelope in envelopes {
        sqlx::query(
            "INSERT INTO public.mail_evidence_envelopes
                (id, purpose, aad_owner, ciphertext, nonce, encryption_key_id, fingerprint,
                 created_at, updated_at, retired_at)
             VALUES ($1, 'equipment_credential', $2, $3, $4, $5, $6, $7, $7, NULL)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(envelope.id)
        .bind(&envelope.aad_owner)
        .bind(&envelope.ciphertext)
        .bind(envelope.nonce.as_slice())
        .bind(&envelope.encryption_key_id)
        .bind(&envelope.fingerprint)
        .bind(now)
        .execute(&mut *connection)
        .await?;
    }
    Ok(())
}
