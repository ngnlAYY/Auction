//! 装备页抓取编排：节流、单次请求超时、凭据会话交接；保留状态码、耗时和失败正文，
//! 供脱敏证据归档使用，普通读取复用同一路径。

use std::sync::{Arc, atomic::AtomicU16};

use auction_application::mail::MailEquipmentDiagnosticCategory;
use tokio::time::timeout;
use url::Url;

use super::EquipmentSourceAdapter;
use super::http::{
    EquipmentFetchFailure, EquipmentFetchSuccess, document_once, elapsed_millis, nonzero_status,
};
use crate::{
    mooglemail::{MoogleMailOperation, MoogleMailWorld},
    safe_diagnostics,
};

impl EquipmentSourceAdapter {
    pub(super) async fn fetch_document_for_world_observed(
        &self,
        world: MoogleMailWorld,
        target: Url,
    ) -> Result<EquipmentFetchSuccess, EquipmentFetchFailure> {
        let Some(credentials) = self.credentials.as_ref() else {
            self.await_request_slot().await;
            let status_slot = Arc::new(AtomicU16::new(0));
            let started = std::time::Instant::now();
            return timeout(
                self.policy.request_timeout,
                document_once(self, world, target, None, Some(Arc::clone(&status_slot))),
            )
            .await
            .map_err(safe_diagnostics::warn_map(
                "equipment_fetch",
                "fetch_observed_timeout",
                || EquipmentFetchFailure {
                    category: MailEquipmentDiagnosticCategory::Timeout,
                    status: nonzero_status(&status_slot),
                    elapsed_millis: elapsed_millis(started),
                    body: None,
                },
            ))?;
        };
        let session = credentials.begin_read(world, MoogleMailOperation::Equipment).await.map_err(
            safe_diagnostics::warn_map_world(
                "equipment_fetch",
                "acquire_observed_session",
                world.as_str(),
                || EquipmentFetchFailure {
                    category: MailEquipmentDiagnosticCategory::CredentialUnavailable,
                    status: None,
                    elapsed_millis: None,
                    body: None,
                },
            ),
        )?;
        self.await_request_slot().await;
        let status_slot = Arc::new(AtomicU16::new(0));
        let started = std::time::Instant::now();
        let result = timeout(
            self.policy.request_timeout,
            document_once(
                self,
                world,
                target,
                Some(session.cookie()),
                Some(Arc::clone(&status_slot)),
            ),
        )
        .await
        .map_err(safe_diagnostics::warn_map_world(
            "equipment_fetch",
            "fetch_authenticated_timeout",
            world.as_str(),
            || EquipmentFetchFailure {
                category: MailEquipmentDiagnosticCategory::Timeout,
                status: nonzero_status(&status_slot),
                elapsed_millis: elapsed_millis(started),
                body: None,
            },
        ))?;
        match result {
            Ok(body) => {
                session.check_current().await.map_err(safe_diagnostics::warn_map_world(
                    "equipment_fetch",
                    "check_observed_owner",
                    world.as_str(),
                    || EquipmentFetchFailure {
                        category: MailEquipmentDiagnosticCategory::CredentialUnavailable,
                        status: nonzero_status(&status_slot),
                        elapsed_millis: elapsed_millis(started),
                        body: None,
                    },
                ))?;
                Ok(body)
            }
            Err(failure) => {
                if failure.category == MailEquipmentDiagnosticCategory::SessionExpired {
                    // 单 Cookie 失效后停止；即使回写失败，也保留本次登录页和状态码证据。
                    let _ = session.invalidate_current().await;
                }
                Err(failure)
            }
        }
    }
}
