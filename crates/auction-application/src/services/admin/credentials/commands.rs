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

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::AdminCredentialService;
    use crate::errors::ApplicationError;
    use crate::ports::admin::{
        AdminCredential, AdminCredentialAcquirer, AdminCredentialCommandKind,
        AdminCredentialCommandResult, AdminCredentialDeleteCommand, AdminCredentialDeleteResult,
        AdminCredentialDeleteWrite, AdminCredentialEnvelope, AdminCredentialError,
        AdminCredentialImportCommand, AdminCredentialImportSource, AdminCredentialImportWrite,
        AdminCredentialKind, AdminCredentialListRequest, AdminCredentialLogin,
        AdminCredentialMutationWrite, AdminCredentialPage, AdminCredentialRenameCommand,
        AdminCredentialSealer, AdminCredentialSecret, AdminCredentialStatus,
        AdminCredentialStatusCommand, AdminCredentialStore, AdminCredentialWorld,
    };
    use crate::ports::core::{ApplicationFuture, RequestHash};

    const ID: Uuid = Uuid::from_u128(0x77);

    fn at() -> Timestamp {
        Timestamp::from_ymd_hms(2026, 11, 16, 8, 0, 0).expect("fixed time")
    }

    fn credential(version: i64, label: &str, status: AdminCredentialStatus) -> AdminCredential {
        AdminCredential {
            id: ID,
            kind: AdminCredentialKind::MailCookie,
            world: AdminCredentialWorld::Main,
            label: label.to_owned(),
            player_name: None,
            status,
            state_version: version,
            created_at: at(),
            rotated_at: None,
            updated_at: at(),
        }
    }

    fn found(credential: AdminCredential) -> AdminCredentialCommandResult {
        AdminCredentialCommandResult { credential: Some(credential), deleted: None }
    }

    /// 脚本化存储：`replay` 为账本命中，`write` 为首写结果；统计写入次数。
    struct FakeStore {
        replay: Option<AdminCredentialCommandResult>,
        write: AdminCredentialCommandResult,
        writes: AtomicUsize,
    }

    impl AdminCredentialStore for FakeStore {
        fn list(
            &self,
            _request: AdminCredentialListRequest,
        ) -> ApplicationFuture<'_, AdminCredentialPage> {
            Box::pin(async { Err(AdminCredentialError::StoredResultCorrupt.into()) })
        }

        fn find_command(
            &self,
            _command_id: Uuid,
            _kind: AdminCredentialCommandKind,
            _request_hash: RequestHash,
        ) -> ApplicationFuture<'_, Option<AdminCredentialCommandResult>> {
            let replay = self.replay.clone();
            Box::pin(async move { Ok(replay) })
        }

        fn import(
            &self,
            _write: AdminCredentialImportWrite,
        ) -> ApplicationFuture<'_, AdminCredentialCommandResult> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            let write = self.write.clone();
            Box::pin(async move { Ok(write) })
        }

        fn mutate(
            &self,
            _write: AdminCredentialMutationWrite,
        ) -> ApplicationFuture<'_, AdminCredentialCommandResult> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            let write = self.write.clone();
            Box::pin(async move { Ok(write) })
        }

        fn delete(
            &self,
            _write: AdminCredentialDeleteWrite,
        ) -> ApplicationFuture<'_, AdminCredentialCommandResult> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            let write = self.write.clone();
            Box::pin(async move { Ok(write) })
        }
    }

    struct FakeSealer;

    impl AdminCredentialSealer for FakeSealer {
        fn seal(
            &self,
            _kind: AdminCredentialKind,
            _credential_id: Uuid,
            _scope: &str,
            _secret: &[u8],
        ) -> Result<AdminCredentialEnvelope, ApplicationError> {
            Ok(AdminCredentialEnvelope::new(
                vec![1; 32],
                vec![2; 12],
                "fixture-key".to_owned(),
                "fixture-fingerprint".to_owned(),
            )?)
        }
    }

    struct FakeAcquirer {
        acquired: AtomicUsize,
    }

    impl AdminCredentialAcquirer for FakeAcquirer {
        fn login_digest(
            &self,
            _login: &AdminCredentialLogin,
        ) -> Result<[u8; 32], ApplicationError> {
            Ok([7; 32])
        }

        fn acquire(
            &self,
            _kind: AdminCredentialKind,
            _source: AdminCredentialImportSource,
        ) -> ApplicationFuture<'_, AdminCredentialSecret> {
            self.acquired.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(AdminCredentialSecret::new("cookie=1".to_owned())?) })
        }
    }

    fn service(
        replay: Option<AdminCredentialCommandResult>,
        write: AdminCredentialCommandResult,
    ) -> (AdminCredentialService<FakeStore, FakeSealer>, Arc<FakeStore>, Arc<FakeAcquirer>) {
        let store = Arc::new(FakeStore { replay, write, writes: AtomicUsize::new(0) });
        let acquirer = Arc::new(FakeAcquirer { acquired: AtomicUsize::new(0) });
        let service = AdminCredentialService::new(
            Arc::clone(&store),
            Arc::new(FakeSealer),
            Arc::clone(&acquirer) as Arc<dyn AdminCredentialAcquirer>,
        );
        (service, store, acquirer)
    }

    /// 只轮询立即就绪的假端口，不引入额外异步运行时依赖。
    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let mut future = Box::pin(future);
        loop {
            if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
                return value;
            }
        }
    }

    fn is_error<T: std::fmt::Debug>(
        result: Result<T, ApplicationError>,
        expected: AdminCredentialError,
    ) -> bool {
        matches!(result, Err(ApplicationError::AdminCredential(error)) if error == expected)
    }

    fn import_command(label: &str) -> AdminCredentialImportCommand {
        AdminCredentialImportCommand {
            command_id: Uuid::from_u128(1),
            kind: AdminCredentialKind::MailCookie,
            world: AdminCredentialWorld::Main,
            label: label.to_owned(),
            player_name: None,
            source: AdminCredentialImportSource::Cookie(
                AdminCredentialSecret::new("cookie=1".to_owned()).expect("secret"),
            ),
            actor_id: "admin".to_owned(),
            operator_identity: None,
            request_id: None,
            now: at(),
        }
    }

    fn rename_command(version: i64, label: &str) -> AdminCredentialRenameCommand {
        AdminCredentialRenameCommand {
            command_id: Uuid::from_u128(2),
            credential_id: ID,
            expected_state_version: version,
            label: label.to_owned(),
            actor_id: "admin".to_owned(),
            request_id: None,
            now: at(),
        }
    }

    fn status_command(version: i64, status: AdminCredentialStatus) -> AdminCredentialStatusCommand {
        AdminCredentialStatusCommand {
            command_id: Uuid::from_u128(3),
            credential_id: ID,
            expected_state_version: version,
            status,
            actor_id: "admin".to_owned(),
            request_id: None,
            now: at(),
        }
    }

    fn delete_command(version: i64) -> AdminCredentialDeleteCommand {
        AdminCredentialDeleteCommand {
            command_id: Uuid::from_u128(4),
            credential_id: ID,
            expected_state_version: version,
            actor_id: "admin".to_owned(),
            request_id: None,
            now: at(),
        }
    }

    #[test]
    fn import_seals_once_and_replay_skips_remote_login() {
        let active = credential(1, "main", AdminCredentialStatus::Active);
        let (svc, store, acquirer) = service(None, found(active.clone()));
        assert_eq!(block_on(svc.import(import_command("main"))).expect("导入"), active);
        assert_eq!(acquirer.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(store.writes.load(Ordering::SeqCst), 1);

        let (svc, store, acquirer) = service(Some(found(active.clone())), found(active.clone()));
        assert_eq!(block_on(svc.import(import_command("main"))).expect("重放"), active);
        assert_eq!(acquirer.acquired.load(Ordering::SeqCst), 0, "重放不得再次登录");
        assert_eq!(store.writes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn import_rejects_invalid_input_and_corrupt_stored_results() {
        let active = credential(1, "main", AdminCredentialStatus::Active);
        let (svc, store, acquirer) = service(None, found(active.clone()));
        assert!(is_error(
            block_on(svc.import(import_command(""))),
            AdminCredentialError::InvalidRequest
        ));
        assert_eq!(
            acquirer.acquired.load(Ordering::SeqCst) + store.writes.load(Ordering::SeqCst),
            0
        );

        let mut wrong_label = active.clone();
        wrong_label.label = "other".to_owned();
        let mut wrong_version = active.clone();
        wrong_version.state_version = 2;
        let disabled = credential(1, "main", AdminCredentialStatus::Disabled);
        let mut wrong_world = active.clone();
        wrong_world.world = AdminCredentialWorld::Isekai;
        let mut player = active.clone();
        player.player_name = Some("Tenboro".to_owned());
        let shapeless = AdminCredentialCommandResult { credential: None, deleted: None };
        for bad in [wrong_label, wrong_version, disabled, wrong_world, player]
            .into_iter()
            .map(found)
            .chain([shapeless])
        {
            let (svc, _, _) = service(None, bad.clone());
            assert!(is_error(
                block_on(svc.import(import_command("main"))),
                AdminCredentialError::StoredResultCorrupt
            ));
            let (svc, _, _) = service(Some(bad), found(active.clone()));
            assert!(is_error(
                block_on(svc.import(import_command("main"))),
                AdminCredentialError::StoredResultCorrupt
            ));
        }
    }

    #[test]
    fn rename_and_status_verify_next_version_and_replay() {
        let renamed = credential(4, "new", AdminCredentialStatus::Active);
        let (svc, store, _) = service(None, found(renamed.clone()));
        assert_eq!(block_on(svc.rename(rename_command(3, "new"))).expect("改名"), renamed);
        assert_eq!(store.writes.load(Ordering::SeqCst), 1);
        let (svc, store, _) = service(Some(found(renamed.clone())), found(renamed.clone()));
        assert_eq!(block_on(svc.rename(rename_command(3, "new"))).expect("重放"), renamed);
        assert_eq!(store.writes.load(Ordering::SeqCst), 0);
        // 版本未推进或标签不符都按存储结果损坏失败关闭。
        for stale in [
            credential(3, "new", AdminCredentialStatus::Active),
            credential(4, "old", AdminCredentialStatus::Active),
        ] {
            let (svc, _, _) = service(None, found(stale));
            assert!(is_error(
                block_on(svc.rename(rename_command(3, "new"))),
                AdminCredentialError::StoredResultCorrupt
            ));
        }

        let disabled = credential(4, "main", AdminCredentialStatus::Disabled);
        let (svc, _, _) = service(None, found(disabled.clone()));
        let status = AdminCredentialStatus::Disabled;
        assert_eq!(block_on(svc.set_status(status_command(3, status))).expect("停用"), disabled);
        let (svc, _, _) = service(Some(found(disabled)), found(credential(9, "x", status)));
        assert!(block_on(svc.set_status(status_command(3, status))).is_ok());
        let (svc, _, _) =
            service(None, found(credential(4, "main", AdminCredentialStatus::Active)));
        assert!(is_error(
            block_on(svc.set_status(status_command(3, status))),
            AdminCredentialError::StoredResultCorrupt
        ));
    }

    #[test]
    fn mutations_reject_bad_envelopes_versions_and_statuses_before_any_io() {
        let (svc, store, _) =
            service(None, found(credential(2, "a", AdminCredentialStatus::Active)));
        let invalid = AdminCredentialError::InvalidRequest;
        assert!(is_error(block_on(svc.rename(rename_command(0, "a"))), invalid.clone()));
        assert!(is_error(block_on(svc.rename(rename_command(1, " "))), invalid.clone()));
        assert!(is_error(block_on(svc.rename(rename_command(i64::MAX, "a"))), invalid.clone()));
        assert!(is_error(
            block_on(svc.set_status(status_command(1, AdminCredentialStatus::Invalid))),
            invalid.clone()
        ));
        assert!(is_error(block_on(svc.delete(delete_command(0))), invalid.clone()));
        assert!(is_error(block_on(svc.delete(delete_command(i64::MAX))), invalid));
        assert_eq!(store.writes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn delete_requires_a_deleted_result_for_the_next_version() {
        let deleted = AdminCredentialDeleteResult { credential_id: ID, state_version: 4 };
        let result = |deleted| AdminCredentialCommandResult { credential: None, deleted };
        let (svc, _, _) = service(None, result(Some(deleted.clone())));
        assert_eq!(block_on(svc.delete(delete_command(3))).expect("删除"), deleted);
        let (svc, store, _) = service(Some(result(Some(deleted.clone()))), result(None));
        assert_eq!(block_on(svc.delete(delete_command(3))).expect("重放"), deleted);
        assert_eq!(store.writes.load(Ordering::SeqCst), 0);

        let wrong_version = AdminCredentialDeleteResult { credential_id: ID, state_version: 5 };
        let wrong_id =
            AdminCredentialDeleteResult { credential_id: Uuid::from_u128(9), state_version: 4 };
        // 写入返回凭据而非删除结果同样视为损坏。
        let credential_shape = found(credential(4, "a", AdminCredentialStatus::Active));
        for bad in
            [result(Some(wrong_version)), result(Some(wrong_id)), result(None), credential_shape]
        {
            let (svc, _, _) = service(None, bad);
            assert!(is_error(
                block_on(svc.delete(delete_command(3))),
                AdminCredentialError::StoredResultCorrupt
            ));
        }
    }
}
