//! Admin 运行时开关接口：读取数据库意图与本进程实际快照；写入只开放外部访问暂停，
//! 其余开关仍只能经 CLI 修改。

use std::{net::SocketAddr, time::Duration};

use auction_application::core::diagnostics::{DiagnosticError, SafeErrorKind};
use auction_application::runtime_switches::{
    RuntimeSwitchCommand, RuntimeSwitchError, RuntimeSwitchEvent, RuntimeSwitchName,
    RuntimeSwitchOperation,
};
use auction_contracts::{
    AdminConsignmentMmNotificationsRequest, AdminConsignmentMmNotificationsResponse,
    AdminExternalAccessPauseRequest, AdminExternalAccessPauseResponse, RuntimeSwitchAppliedDto,
    RuntimeSwitchIntentDto, RuntimeSwitchListResponse,
};
use auction_time::Timestamp;
use axum::{
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use uuid::Uuid;

use crate::admin::response;
use crate::diagnostics;
use crate::errors::{Reject, api_error};
use crate::session::{authenticated_admin_mutation, authenticated_admin_session, no_store_headers};
use crate::state::AdminApiState;

/// Admin 暂停的最长期限；忘记恢复时外部访问最迟在此之后自动回落。
const MAX_ADMIN_PAUSE: auction_time::TimeDelta = auction_time::TimeDelta::days(7);
/// 浏览器在用户点选时就按本地时钟冻结绝对期限；容忍它比服务端略快，恰为 7 天的预设才不会
/// 被拒绝。上界只放宽，请求值原样写入账本（不夹紧），同 ID 重试的请求摘要保持不变。
const CLOCK_SKEW_TOLERANCE: auction_time::TimeDelta = auction_time::TimeDelta::minutes(5);
/// 数据库写入等待上限；超时后提交结果未知，只允许原样重试。
const PAUSE_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) async fn get(
    State(state): State<AdminApiState>,
    headers: HeaderMap,
) -> Result<Response, Reject> {
    authenticated_admin_session(&state, &headers).await?;
    let (store, switches) = state.runtime_switches().ok_or_else(|| {
        (
            no_store_headers(),
            api_error(StatusCode::SERVICE_UNAVAILABLE, "feature_unavailable", "运行时开关不可用"),
        )
            .into_response()
    })?;
    let read = match tokio::time::timeout(Duration::from_secs(1), store.read()).await {
        Ok(Ok(read)) => read,
        other => {
            let (phase, safe_kind) = match &other {
                Ok(Err(cause)) => ("read_switches", cause.diagnostic_kind()),
                Err(cause) => ("read_switches_timeout", diagnostics::timeout_kind(cause)),
                Ok(Ok(_)) => ("validate_switch_read", SafeErrorKind::DEPENDENCY_MISMATCH),
            };
            diagnostics::warn_plain("admin_runtime_switches", phase, safe_kind);
            // 损坏记录需人工介入，与写入路径一样报 500；其余失败才是可重试的 503。
            let failed = if matches!(other, Ok(Err(RuntimeSwitchError::Corrupt))) {
                pause_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "运行时开关存储记录损坏",
                )
            } else {
                pause_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "storage_unavailable",
                    "运行时开关读取失败",
                )
            };
            return Err(failed.into());
        }
    };
    let status = switches.status();
    let database_intent = RuntimeSwitchName::ALL
        .into_iter()
        .map(|name| {
            let event = read.events.iter().find(|event| event.name == name);
            RuntimeSwitchIntentDto {
                name: name.label().to_owned(),
                revision: event.map_or(0, |event| event.revision),
                operation: event.map(|event| event.operation.label().to_owned()),
                value: event.and_then(|event| event.value.clone()),
                expires_at: event.and_then(|event| event.expires_at),
                actor_id: event.map(|event| event.actor_id.clone()),
                entrypoint: event.map(|event| event.entrypoint.clone()),
                reason: event.map(|event| event.reason.clone()),
            }
        })
        .collect();
    let admin_applied = status
        .switches
        .into_iter()
        .filter(|view| view.applies)
        .map(|view| RuntimeSwitchAppliedDto {
            name: view.name.label().to_owned(),
            revision: view.applied_revision,
            toml_baseline: view.toml_baseline,
            effective_value: view.effective_value,
            overridden: view.overridden,
        })
        .collect();
    Ok(response::ok(
        "运行时开关已读取",
        RuntimeSwitchListResponse {
            database_time: read.database_time,
            database_intent,
            admin_last_success_age_seconds: status.last_success_age_seconds,
            admin_applied,
        },
    ))
}

/// Admin 暂停或恢复全部外部访问。只接受 `external_access_paused`，暂停必须带期限
/// （不晚于服务端当前时间 7 天，另容忍 5 分钟时钟偏差）；命令经同一开关账本写入，同 ID 同参
/// 重放返回原事实，结果未知只能原样重试。
pub(crate) async fn pause_external_access(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<Response, Reject> {
    let identity = authenticated_admin_mutation(&state, &headers, address).await?.1;
    if uri.query().is_some_and(|query| !query.is_empty()) {
        return Err(invalid_pause("查询参数无效").into());
    }
    let Ok(request) = serde_json::from_slice::<AdminExternalAccessPauseRequest>(&body) else {
        return Err(invalid_pause("请求 JSON 无效").into());
    };
    let command =
        pause_command(request, identity.actor, Timestamp::now()).map_err(invalid_pause)?;
    let event = submit_switch_command(
        &state,
        command,
        "write_external_access_pause",
        "write_external_access_pause_timeout",
    )
    .await?;
    Ok(response::ok(
        "数据库已接受；各角色约 5 秒内刷新",
        AdminExternalAccessPauseResponse { accepted: intent_dto(&event) },
    ))
}

/// Admin 开启或关闭“寄售互动（砍价/留言/成交）MM 邮件通知”第一层全局开关。
pub(crate) async fn set_consignment_mm_notifications(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<Response, Reject> {
    let identity = authenticated_admin_mutation(&state, &headers, address).await?.1;
    if uri.query().is_some_and(|query| !query.is_empty()) {
        return Err(invalid_pause("查询参数无效").into());
    }
    let Ok(request) = serde_json::from_slice::<AdminConsignmentMmNotificationsRequest>(&body)
    else {
        return Err(invalid_pause("请求 JSON 无效").into());
    };
    let command =
        consignment_mm_notifications_command(request, identity.actor).map_err(invalid_pause)?;
    let event = submit_switch_command(
        &state,
        command,
        "write_consignment_mm_notifications",
        "write_consignment_mm_notifications_timeout",
    )
    .await?;
    Ok(response::ok(
        "数据库已接受；各角色约 5 秒内刷新",
        AdminConsignmentMmNotificationsResponse { accepted: intent_dto(&event) },
    ))
}

async fn submit_switch_command(
    state: &AdminApiState,
    command: RuntimeSwitchCommand,
    error_phase: &'static str,
    timeout_phase: &'static str,
) -> Result<RuntimeSwitchEvent, Box<Response>> {
    let Some((store, _)) = state.runtime_switches() else {
        return Err(Box::new(pause_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "feature_unavailable",
            "运行时开关不可用",
        )));
    };
    match tokio::time::timeout(PAUSE_WRITE_TIMEOUT, store.write(command)).await {
        Ok(Ok(event)) => Ok(event),
        Ok(Err(error)) => {
            diagnostics::warn_plain("admin_runtime_switches", error_phase, error.diagnostic_kind());
            Err(Box::new(write_error(error)))
        }
        Err(cause) => {
            diagnostics::warn_plain(
                "admin_runtime_switches",
                timeout_phase,
                diagnostics::timeout_kind(&cause),
            );
            Err(Box::new(outcome_unknown()))
        }
    }
}

/// 把请求映射为开关命令；期限只校验上界，过去的期限由数据库锁内按新命令拒绝，
/// 已接受命令的原样重放不受当前时刻影响。
fn pause_command(
    request: AdminExternalAccessPauseRequest,
    actor_id: String,
    now: Timestamp,
) -> Result<RuntimeSwitchCommand, &'static str> {
    let command_id = Uuid::parse_str(&request.command_id)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or("命令 ID 无效")?;
    if request.expected_revision < 0 {
        return Err("期望版本无效");
    }
    let (operation, value, expires_at) = if request.paused {
        let until = request.expires_at.ok_or("暂停必须带到期时间")?;
        if until > now + MAX_ADMIN_PAUSE + CLOCK_SKEW_TOLERANCE {
            return Err("暂停期限不能超过 7 天");
        }
        (RuntimeSwitchOperation::Set, Some(serde_json::json!(true)), Some(until))
    } else {
        if request.expires_at.is_some() {
            return Err("恢复不接受到期时间");
        }
        (RuntimeSwitchOperation::Clear, None, None)
    };
    let command = RuntimeSwitchCommand {
        command_id,
        name: RuntimeSwitchName::ExternalAccessPaused,
        expected_revision: request.expected_revision,
        operation,
        value,
        expires_at,
        expired_command_id: None,
        actor_id,
        operator_identity: None,
        entrypoint: "admin".to_owned(),
        reason: request.reason,
    };
    if command.validate().is_err() {
        return Err("暂停命令无效");
    }
    Ok(command)
}

fn consignment_mm_notifications_command(
    request: AdminConsignmentMmNotificationsRequest,
    actor_id: String,
) -> Result<RuntimeSwitchCommand, &'static str> {
    let command_id = Uuid::parse_str(&request.command_id)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or("命令 ID 无效")?;
    if request.expected_revision < 0 {
        return Err("期望版本无效");
    }
    let command = RuntimeSwitchCommand {
        command_id,
        name: RuntimeSwitchName::ConsignmentMmNotificationsEnabled,
        expected_revision: request.expected_revision,
        operation: RuntimeSwitchOperation::Set,
        value: Some(serde_json::json!(request.enabled)),
        expires_at: None,
        expired_command_id: None,
        actor_id,
        operator_identity: None,
        entrypoint: "admin".to_owned(),
        reason: request.reason,
    };
    if command.validate().is_err() {
        return Err("开关命令无效");
    }
    Ok(command)
}

fn intent_dto(event: &RuntimeSwitchEvent) -> RuntimeSwitchIntentDto {
    RuntimeSwitchIntentDto {
        name: event.name.label().to_owned(),
        revision: event.revision,
        operation: Some(event.operation.label().to_owned()),
        value: event.value.clone(),
        expires_at: event.expires_at,
        actor_id: Some(event.actor_id.clone()),
        entrypoint: Some(event.entrypoint.clone()),
        reason: Some(event.reason.clone()),
    }
}

fn write_error(error: RuntimeSwitchError) -> Response {
    match error {
        RuntimeSwitchError::Invalid | RuntimeSwitchError::UnsafeRelaxation => {
            invalid_pause("暂停命令无效或期限已过")
        }
        RuntimeSwitchError::Conflict => pause_error(
            StatusCode::CONFLICT,
            "runtime_switch_conflict",
            "版本已变化或命令 ID 参数不一致；刷新后用新命令重试",
        ),
        RuntimeSwitchError::OutcomeUnknown => outcome_unknown(),
        RuntimeSwitchError::Corrupt => pause_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "运行时开关存储记录损坏",
        ),
        RuntimeSwitchError::Unavailable => pause_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "storage_unavailable",
            "运行时开关存储不可用",
        ),
    }
}

fn invalid_pause(message: &'static str) -> Response {
    pause_error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_runtime_switch", message)
}

fn outcome_unknown() -> Response {
    pause_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "outcome_unknown",
        "提交结果未知；请用原命令 ID 与原参数重试",
    )
}

fn pause_error(status: StatusCode, code: &'static str, message: &'static str) -> Response {
    (status, no_store_headers(), api_error(status, code, message)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(paused: bool, expires_at: Option<Timestamp>) -> AdminExternalAccessPauseRequest {
        AdminExternalAccessPauseRequest {
            command_id: Uuid::new_v4().to_string(),
            expected_revision: 0,
            paused,
            expires_at,
            reason: "manual account use".to_owned(),
        }
    }

    #[tokio::test]
    async fn runtime_switch_read_and_command_contract_fixtures() {
        use std::sync::Arc;

        use auction_application::runtime_switches::{
            RuntimeSwitchFuture, RuntimeSwitchRead, RuntimeSwitchStore, RuntimeSwitches,
        };
        use axum::http::Method;

        use crate::server::contract_fixtures::{
            admin_get, admin_request, admin_state, assert_http, time,
        };

        struct Switches;

        impl RuntimeSwitchStore for Switches {
            fn read(&self) -> RuntimeSwitchFuture<'_, RuntimeSwitchRead> {
                Box::pin(async {
                    Ok(RuntimeSwitchRead {
                        database_time: time(),
                        events: vec![RuntimeSwitchEvent {
                            command_id: Uuid::from_u128(7),
                            name: RuntimeSwitchName::ExternalAccessPaused,
                            revision: 1,
                            operation: RuntimeSwitchOperation::Set,
                            value: Some(serde_json::json!(true)),
                            expires_at: Some(time() + auction_time::Duration::hours(1)),
                            expired_command_id: None,
                            actor_id: "fixture-admin".to_owned(),
                            entrypoint: "admin".to_owned(),
                            reason: "manual account use".to_owned(),
                            recorded_at: time(),
                        }],
                    })
                })
            }

            fn write(
                &self,
                command: RuntimeSwitchCommand,
            ) -> RuntimeSwitchFuture<'_, RuntimeSwitchEvent> {
                Box::pin(async move {
                    assert_eq!(command.expected_revision, 1);
                    assert_eq!(command.operation, RuntimeSwitchOperation::Clear);
                    Ok(RuntimeSwitchEvent {
                        command_id: command.command_id,
                        name: command.name,
                        revision: 2,
                        operation: command.operation,
                        value: command.value,
                        expires_at: command.expires_at,
                        expired_command_id: None,
                        actor_id: command.actor_id,
                        entrypoint: command.entrypoint,
                        reason: command.reason,
                        recorded_at: time() + auction_time::Duration::minutes(1),
                    })
                })
            }
        }

        let state =
            admin_state().with_runtime_switches(Arc::new(Switches), RuntimeSwitches::default());
        assert_http(
            "admin/runtime-switches",
            StatusCode::OK,
            admin_get(state.clone(), "/api/v1/admin/runtime-switches").await,
        )
        .await;
        let body = serde_json::json!({"command_id": Uuid::from_u128(8), "expected_revision": 1, "paused": false, "expires_at": null, "reason": "resume regular polling"});
        let response = admin_request(
            state,
            Method::POST,
            "/api/v1/admin/runtime-switches/external-access-paused",
            body.to_string().into(),
        )
        .await;
        assert_http("admin/runtime-switch-command", StatusCode::OK, response).await;
    }

    fn at_micros(value: Timestamp) -> Timestamp {
        Timestamp::from_timestamp_micros(value.timestamp_micros()).expect("微秒精度时间")
    }

    #[test]
    fn invalid_pause_requests_fail_closed() {
        let now = Timestamp::now();
        assert!(pause_command(request(true, None), "admin".to_owned(), now).is_err());
        let too_long = at_micros(now + auction_time::TimeDelta::days(8));
        assert!(pause_command(request(true, Some(too_long)), "admin".to_owned(), now).is_err());
        let soon = at_micros(now + auction_time::TimeDelta::hours(1));
        assert!(pause_command(request(false, Some(soon)), "admin".to_owned(), now).is_err());
        let mut nil = request(true, Some(soon));
        nil.command_id = Uuid::nil().to_string();
        assert!(pause_command(nil, "admin".to_owned(), now).is_err());
        let mut negative = request(true, Some(soon));
        negative.expected_revision = -1;
        assert!(pause_command(negative, "admin".to_owned(), now).is_err());
        let mut blank = request(true, Some(soon));
        blank.reason = String::new();
        assert!(pause_command(blank, "admin".to_owned(), now).is_err());
    }

    #[test]
    fn seven_day_pause_tolerates_bounded_browser_clock_skew() {
        let now = at_micros(Timestamp::now());
        // 浏览器比服务端快 30 秒时，恰为 7 天的预设仍被接受，且期限原样写入、不夹紧。
        let skewed = now + MAX_ADMIN_PAUSE + auction_time::TimeDelta::seconds(30);
        let command = pause_command(request(true, Some(skewed)), "admin".to_owned(), now)
            .expect("容忍范围内的 7 天暂停");
        assert_eq!(command.expires_at, Some(skewed));
        let boundary = now + MAX_ADMIN_PAUSE + CLOCK_SKEW_TOLERANCE;
        assert!(pause_command(request(true, Some(boundary)), "admin".to_owned(), now).is_ok());
        // 容忍只覆盖时钟偏差：超出上界哪怕一微秒、或偏差达到 6 分钟都失败关闭。
        let beyond = boundary + auction_time::TimeDelta::microseconds(1);
        assert!(pause_command(request(true, Some(beyond)), "admin".to_owned(), now).is_err());
        let too_skewed = now + MAX_ADMIN_PAUSE + auction_time::TimeDelta::minutes(6);
        assert!(pause_command(request(true, Some(too_skewed)), "admin".to_owned(), now).is_err());
    }

    #[tokio::test]
    async fn runtime_switch_conflict_contract_fixture() {
        use std::sync::Arc;

        use auction_application::runtime_switches::{
            RuntimeSwitchEvent, RuntimeSwitchFuture, RuntimeSwitchRead, RuntimeSwitchStore,
            RuntimeSwitches,
        };

        use crate::server::contract_fixtures::{
            admin_address, admin_headers, admin_state, assert_http,
        };

        struct ConflictingStore;

        impl RuntimeSwitchStore for ConflictingStore {
            fn read(&self) -> RuntimeSwitchFuture<'_, RuntimeSwitchRead> {
                Box::pin(async { Err(RuntimeSwitchError::Unavailable) })
            }

            fn write(
                &self,
                _command: RuntimeSwitchCommand,
            ) -> RuntimeSwitchFuture<'_, RuntimeSwitchEvent> {
                Box::pin(async { Err(RuntimeSwitchError::Conflict) })
            }
        }

        let state = admin_state()
            .with_runtime_switches(Arc::new(ConflictingStore), RuntimeSwitches::default());
        let body = serde_json::to_vec(&request(false, None)).expect("开关命令");
        let response = pause_external_access(
            State(state),
            admin_address(),
            admin_headers(),
            "/api/v1/admin/runtime-switches/external-access-paused".parse().expect("开关 URI"),
            Bytes::from(body),
        )
        .await
        .into_response();
        assert_http("admin/error-runtime-switch-conflict", StatusCode::CONFLICT, response).await;
    }

    #[test]
    fn corrupt_switch_error_maps_to_500_while_unavailable_stays_503() {
        assert_eq!(
            write_error(RuntimeSwitchError::Corrupt).status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            write_error(RuntimeSwitchError::Unavailable).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn corrupt_switch_record_on_read_is_an_internal_error() {
        use std::sync::Arc;

        use auction_application::runtime_switches::{
            RuntimeSwitchFuture, RuntimeSwitchRead, RuntimeSwitchStore, RuntimeSwitches,
        };

        use crate::server::contract_fixtures::{admin_get, admin_state};

        struct CorruptSwitches;

        impl RuntimeSwitchStore for CorruptSwitches {
            fn read(&self) -> RuntimeSwitchFuture<'_, RuntimeSwitchRead> {
                Box::pin(async { Err(RuntimeSwitchError::Corrupt) })
            }

            fn write(
                &self,
                _command: RuntimeSwitchCommand,
            ) -> RuntimeSwitchFuture<'_, RuntimeSwitchEvent> {
                Box::pin(async { Err(RuntimeSwitchError::Unavailable) })
            }
        }

        let state = admin_state()
            .with_runtime_switches(Arc::new(CorruptSwitches), RuntimeSwitches::default());
        let response = admin_get(state, "/api/v1/admin/runtime-switches").await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn consignment_mm_notifications_switch_accepts_toggle_and_rejects_bad_input() {
        use std::sync::Arc;

        use auction_application::runtime_switches::{
            RuntimeSwitchEvent, RuntimeSwitchFuture, RuntimeSwitchRead, RuntimeSwitchStore,
            RuntimeSwitches,
        };
        use axum::http::Method;

        use crate::server::contract_fixtures::{admin_request, admin_state};

        struct MmSwitches;

        impl RuntimeSwitchStore for MmSwitches {
            fn read(&self) -> RuntimeSwitchFuture<'_, RuntimeSwitchRead> {
                Box::pin(async { Err(RuntimeSwitchError::Unavailable) })
            }

            fn write(
                &self,
                command: RuntimeSwitchCommand,
            ) -> RuntimeSwitchFuture<'_, RuntimeSwitchEvent> {
                Box::pin(async move {
                    assert_eq!(command.name, RuntimeSwitchName::ConsignmentMmNotificationsEnabled);
                    assert_eq!(command.operation, RuntimeSwitchOperation::Set);
                    assert_eq!(command.value, Some(serde_json::json!(true)));
                    assert_eq!(command.expected_revision, 0);
                    Ok(RuntimeSwitchEvent {
                        command_id: command.command_id,
                        name: command.name,
                        revision: 1,
                        operation: command.operation,
                        value: command.value,
                        expires_at: None,
                        expired_command_id: None,
                        actor_id: command.actor_id,
                        entrypoint: command.entrypoint,
                        reason: command.reason,
                        recorded_at: Timestamp::now(),
                    })
                })
            }
        }

        let state =
            admin_state().with_runtime_switches(Arc::new(MmSwitches), RuntimeSwitches::default());
        let body = serde_json::json!({
            "command_id": Uuid::new_v4().to_string(),
            "expected_revision": 0,
            "enabled": true,
            "reason": "按运维要求开启寄售互动邮件通知"
        });
        let response = admin_request(
            state.clone(),
            Method::POST,
            "/api/v1/admin/runtime-switches/consignment-mm-notifications",
            body.to_string().into(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);

        let bad_body = serde_json::json!({
            "command_id": Uuid::new_v4().to_string(),
            "expected_revision": -1,
            "enabled": true,
            "reason": "invalid"
        });
        let bad_response = admin_request(
            state,
            Method::POST,
            "/api/v1/admin/runtime-switches/consignment-mm-notifications",
            bad_body.to_string().into(),
        )
        .await;
        assert_eq!(bad_response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}
