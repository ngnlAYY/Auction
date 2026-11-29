//! Admin 凭据写入命令与安全结果重放。

use uuid::Uuid;

use super::AdminCredentialService;
use super::digest::{delete_hash, import_hash, rename_hash, status_hash};
use super::validation::{
    next_version, validate_delete, validate_import, validate_rename, validate_status,
};
use crate::errors::ApplicationError;
use crate::ports::admin::{
    AdminCredential, AdminCredentialCommandKind, AdminCredentialCommandResult,
    AdminCredentialDeleteCommand, AdminCredentialDeleteResult, AdminCredentialDeleteWrite,
    AdminCredentialError, AdminCredentialImportCommand, AdminCredentialImportWrite,
    AdminCredentialKind, AdminCredentialMutationWrite, AdminCredentialRenameCommand,
    AdminCredentialSealer, AdminCredentialStatus, AdminCredentialStatusCommand,
    AdminCredentialStore, AdminCredentialWorld, credential_scope,
};

impl<S, E> AdminCredentialService<S, E>
where
    S: AdminCredentialStore,
    E: AdminCredentialSealer,
{
    /// 导入并密封一条新的 mail/forum 凭据。
    pub async fn import(
        &self,
        command: AdminCredentialImportCommand,
    ) -> Result<AdminCredential, ApplicationError> {
        validate_import(&command)?;
        let request_hash = import_hash(&command, self.acquirer.as_ref())?;
        if let Some(result) = self
            .store
            .find_command(command.command_id, AdminCredentialCommandKind::Import, request_hash)
            .await?
        {
            return verify_import(
                replay_credential(result)?,
                &command.label,
                command.player_name.as_deref(),
                command.kind,
                command.world,
            );
        }

        // 先按原输入重放，再执行远端登录；响应丢失后的重试不再次登录或更换 Cookie。
        // 网络期间不持有数据库事务，Cookie 与安全命令结果仍由原存储事务原子提交。
        let secret = self.acquirer.acquire(command.kind, command.source).await?;
        let credential_id = Uuid::new_v4();
        let scope = credential_scope(command.kind, command.world);
        let envelope = self.sealer.seal(command.kind, credential_id, &scope, secret.as_bytes())?;
        drop(secret);
        let expected_label = command.label.clone();
        let expected_player_name = command.player_name.clone();
        let result = self
            .store
            .import(AdminCredentialImportWrite {
                command_id: command.command_id,
                request_hash,
                credential_id,
                kind: command.kind,
                world: command.world,
                label: command.label,
                player_name: command.player_name,
                envelope,
                actor_id: command.actor_id,
                operator_identity: command.operator_identity,
                request_id: command.request_id,
                now: command.now,
            })
            .await?;
        let credential = verify_import(
            replay_credential(result)?,
            &expected_label,
            expected_player_name.as_deref(),
            command.kind,
            command.world,
        )?;
        Ok(credential)
    }

    /// 修改凭据标签并使用 state_version fence 防止覆盖并发变更。
    pub async fn rename(
        &self,
        command: AdminCredentialRenameCommand,
    ) -> Result<AdminCredential, ApplicationError> {
        validate_rename(&command)?;
        let request_hash = rename_hash(&command)?;
        let next_version = next_version(command.expected_state_version)?;
        if let Some(result) = self
            .store
            .find_command(command.command_id, AdminCredentialCommandKind::Rename, request_hash)
            .await?
        {
            return verify_rename(
                replay_credential(result)?,
                command.credential_id,
                next_version,
                &command.label,
            );
        }
        let expected_label = command.label.clone();
        let result = self
            .store
            .mutate(AdminCredentialMutationWrite {
                command_id: command.command_id,
                request_hash,
                credential_id: command.credential_id,
                expected_state_version: command.expected_state_version,
                action: AdminCredentialCommandKind::Rename,
                label: Some(command.label),
                status: None,
                actor_id: command.actor_id,
                request_id: command.request_id,
                now: command.now,
            })
            .await?;
        let credential = verify_rename(
            replay_credential(result)?,
            command.credential_id,
            next_version,
            &expected_label,
        )?;
        Ok(credential)
    }

    /// 修改凭据 active/disabled 状态；invalid 保留给 Worker 失败处理。
    pub async fn set_status(
        &self,
        command: AdminCredentialStatusCommand,
    ) -> Result<AdminCredential, ApplicationError> {
        validate_status(&command)?;
        let request_hash = status_hash(&command)?;
        let next_version = next_version(command.expected_state_version)?;
        if let Some(result) = self
            .store
            .find_command(command.command_id, AdminCredentialCommandKind::SetStatus, request_hash)
            .await?
        {
            return verify_status(
                replay_credential(result)?,
                command.credential_id,
                next_version,
                command.status,
            );
        }
        let result = self
            .store
            .mutate(AdminCredentialMutationWrite {
                command_id: command.command_id,
                request_hash,
                credential_id: command.credential_id,
                expected_state_version: command.expected_state_version,
                action: AdminCredentialCommandKind::SetStatus,
                label: None,
                status: Some(command.status),
                actor_id: command.actor_id,
                request_id: command.request_id,
                now: command.now,
            })
            .await?;
        let credential = verify_status(
            replay_credential(result)?,
            command.credential_id,
            next_version,
            command.status,
        )?;
        Ok(credential)
    }

    /// 删除凭据并返回可安全重放的删除结果。
    pub async fn delete(
        &self,
        command: AdminCredentialDeleteCommand,
    ) -> Result<AdminCredentialDeleteResult, ApplicationError> {
        validate_delete(&command)?;
        let request_hash = delete_hash(&command)?;
        let next_version = next_version(command.expected_state_version)?;
        if let Some(result) = self
            .store
            .find_command(command.command_id, AdminCredentialCommandKind::Delete, request_hash)
            .await?
        {
            return verify_delete(replay_delete(result)?, command.credential_id, next_version);
        }
        let result = self
            .store
            .delete(AdminCredentialDeleteWrite {
                command_id: command.command_id,
                request_hash,
                credential_id: command.credential_id,
                expected_state_version: command.expected_state_version,
                actor_id: command.actor_id,
                request_id: command.request_id,
                now: command.now,
            })
            .await?;
        verify_delete(replay_delete(result)?, command.credential_id, next_version)
    }
}

fn replay_credential(
    result: AdminCredentialCommandResult,
) -> Result<AdminCredential, ApplicationError> {
    if !result.validate() {
        return Err(AdminCredentialError::StoredResultCorrupt.into());
    }
    result.credential.ok_or_else(|| AdminCredentialError::StoredResultCorrupt.into())
}

fn replay_delete(
    result: AdminCredentialCommandResult,
) -> Result<AdminCredentialDeleteResult, ApplicationError> {
    if !result.validate() {
        return Err(AdminCredentialError::StoredResultCorrupt.into());
    }
    result.deleted.ok_or_else(|| AdminCredentialError::StoredResultCorrupt.into())
}

fn verify_import(
    credential: AdminCredential,
    label: &str,
    player_name: Option<&str>,
    kind: AdminCredentialKind,
    world: AdminCredentialWorld,
) -> Result<AdminCredential, ApplicationError> {
    // 重放与首写共用同一份命令结果核验，损坏行不能借重放路径穿过。
    if credential.label != label
        || credential.player_name.as_deref() != player_name
        || credential.kind != kind
        || credential.world != world
        || credential.state_version != 1
        || credential.status != AdminCredentialStatus::Active
    {
        return Err(AdminCredentialError::StoredResultCorrupt.into());
    }
    Ok(credential)
}

fn verify_rename(
    credential: AdminCredential,
    credential_id: Uuid,
    state_version: i64,
    label: &str,
) -> Result<AdminCredential, ApplicationError> {
    if credential.id != credential_id
        || credential.state_version != state_version
        || credential.label != label
    {
        return Err(AdminCredentialError::StoredResultCorrupt.into());
    }
    Ok(credential)
}

fn verify_status(
    credential: AdminCredential,
    credential_id: Uuid,
    state_version: i64,
    status: AdminCredentialStatus,
) -> Result<AdminCredential, ApplicationError> {
    if credential.id != credential_id
        || credential.state_version != state_version
        || credential.status != status
    {
        return Err(AdminCredentialError::StoredResultCorrupt.into());
    }
    Ok(credential)
}

fn verify_delete(
    deleted: AdminCredentialDeleteResult,
    credential_id: Uuid,
    state_version: i64,
) -> Result<AdminCredentialDeleteResult, ApplicationError> {
    if deleted.credential_id != credential_id || deleted.state_version != state_version {
        return Err(AdminCredentialError::StoredResultCorrupt.into());
    }
    Ok(deleted)
}
