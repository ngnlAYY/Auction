//! 会话、生命周期、竞价和恢复命令的统一 HTTP 错误映射。

use auction_application::admin::AdminLotUpdateError;
use auction_application::auction::AuctionLifecycleAction;
use auction_application::core::diagnostics::DiagnosticError;
use auction_application::core::{
    ApplicationError, CommandLedgerError, CompetitionTransactionError, SessionError,
};
use auction_application::recovery::RecoveryCommandError;
use auction_contracts::{ApiErrorResponseWithData, PublicAccountBlockedResponse};
use auction_domain::DomainError;
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::diagnostics;
use crate::errors::{CAPABILITY_NOT_PROVIDED, api_error, feature_unavailable, not_found_error};

macro_rules! map_temporarily_unavailable {
    () => {
        ApplicationError::FulfillmentEvidenceNotObserved
            | ApplicationError::FulfillmentDependencyUnavailable
            | ApplicationError::FulfillmentAccountBusy
            | ApplicationError::RemoteDependency { .. }
            | ApplicationError::FulfillmentDependencyMismatch
            | ApplicationError::FulfillmentEquipmentSecretNotFound
            | ApplicationError::Domain(_)
            | ApplicationError::Repository(_)
            | ApplicationError::DeliveryAdmin(_)
            | ApplicationError::CompetitionTransaction(_)
            | ApplicationError::TransactionPolicy(_)
            | ApplicationError::CommandLedger(_)
            | ApplicationError::Serialization(_)
            | ApplicationError::RecoveryCommand(_)
            | ApplicationError::RealtimeAdmin(_)
            | ApplicationError::SettlementTransaction(_)
            | ApplicationError::AdminRules(_)
            | ApplicationError::AdminRulesTransaction(_)
            | ApplicationError::AdminIntake(_)
            | ApplicationError::AdminForumPreview(_)
            | ApplicationError::AdminAudit(_)
            | ApplicationError::AdminCredential(_)
            | ApplicationError::AdminMail(_)
            | ApplicationError::AdminMailTransaction(_)
            | ApplicationError::AdminRuntime(_)
            | ApplicationError::AdminRuntimeFile(_)
            | ApplicationError::AdminRuntimeCommand(_)
            | ApplicationError::AdminUser(_)
            | ApplicationError::AdminWorld(_)
            | ApplicationError::MailProcessing(_)
            | ApplicationError::ForumRemote(_)
            | ApplicationError::ForumIdentityRejected(_)
            | ApplicationError::Session(_)
            | ApplicationError::OperationsAlert(_)
    };
}

pub(crate) fn map_login_error(error: ApplicationError) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let body = || match error {
        ApplicationError::Session(SessionError::InvalidLoginKey) => {
            api_error(StatusCode::BAD_REQUEST, "invalid_key", "登录凭据格式无效").into_response()
        }
        ApplicationError::Session(SessionError::InvalidCredentials)
        | ApplicationError::Session(SessionError::InvalidIdentity) => {
            api_error(StatusCode::UNAUTHORIZED, "invalid_credentials", "登录凭据无效")
                .into_response()
        }
        ApplicationError::Session(SessionError::AccountInactive { public_reason }) => {
            let Some(public_reason) = public_reason else {
                return api_error(StatusCode::UNAUTHORIZED, "invalid_credentials", "登录凭据无效")
                    .into_response();
            };
            (
                StatusCode::FORBIDDEN,
                Json(ApiErrorResponseWithData {
                    code: "account_blacklisted".to_owned(),
                    message: "账号已被封禁".to_owned(),
                    data: PublicAccountBlockedResponse { public_reason },
                    request_id: None,
                }),
            )
                .into_response()
        }
        ApplicationError::Session(SessionError::SessionLimit) => {
            api_error(StatusCode::CONFLICT, "session_limit", "并发会话数量已达上限").into_response()
        }
        _ => session_unavailable(),
    };
    let response = body();
    diagnostics::mapped_response(
        "public_session",
        "respond_login_failure",
        diagnostic_kind,
        response,
    )
}

pub(crate) fn map_admin_session_error(error: ApplicationError) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let body = || {
        match error {
            ApplicationError::Session(SessionError::InvalidCredentials)
            | ApplicationError::Session(SessionError::InvalidIdentity) => {
                api_error(StatusCode::UNAUTHORIZED, "invalid_credentials", "登录凭据无效")
                    .into_response()
            }
            ApplicationError::Session(SessionError::Unauthenticated) => authentication_error(),
            // 配置无效、令牌生成失败及其余错误统一返回会话不可用。
            _ => session_unavailable(),
        }
    };
    let response = body();
    diagnostics::mapped_response(
        "admin_session",
        "respond_authentication_failure",
        diagnostic_kind,
        response,
    )
}

pub(crate) fn map_admin_lifecycle_error(
    action: AuctionLifecycleAction,
    error: ApplicationError,
) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let body = || match error {
        ApplicationError::CapabilityUnavailable(_)
            if action == AuctionLifecycleAction::EarlySettlement =>
        {
            api_error(
                StatusCode::FORBIDDEN,
                "manual_early_settlement_disabled",
                "人工提前结算功能未启用",
            )
            .into_response()
        }
        ApplicationError::CapabilityUnavailable(_) => feature_unavailable(CAPABILITY_NOT_PROVIDED),
        ApplicationError::Domain(DomainError::InvalidTransition { .. })
        | ApplicationError::Domain(DomainError::InvalidSchedule(_))
        | ApplicationError::Domain(DomainError::InvalidCancellationMetadata)
        | ApplicationError::CompetitionTransaction(CompetitionTransactionError::Conflict)
        | ApplicationError::CompetitionTransaction(CompetitionTransactionError::InvalidState) => {
            api_error(StatusCode::CONFLICT, "invalid_auction_state", "拍卖状态不允许当前命令")
                .into_response()
        }
        ApplicationError::CompetitionTransaction(CompetitionTransactionError::NotFound) => {
            api_error(StatusCode::NOT_FOUND, "not_found", "拍卖或关联资源不存在").into_response()
        }
        ApplicationError::CompetitionTransaction(CompetitionTransactionError::StaleState) => {
            api_error(StatusCode::CONFLICT, "stale_auction_state", "拍卖版本已变化").into_response()
        }
        ApplicationError::CommandLedger(CommandLedgerError::Conflict)
        | ApplicationError::CompetitionTransaction(CompetitionTransactionError::CommandLedger(
            CommandLedgerError::Conflict,
        )) => api_error(StatusCode::CONFLICT, "command_conflict", "请求与既有命令冲突")
            .into_response(),
        _ => competition_unavailable(),
    };
    let response = body();
    diagnostics::mapped_response(
        "admin_lifecycle",
        "respond_command_failure",
        diagnostic_kind,
        response,
    )
}

pub(crate) fn is_unauthenticated(error: &ApplicationError) -> bool {
    matches!(error, ApplicationError::Session(SessionError::Unauthenticated))
}

pub(crate) fn map_competition_error(error: ApplicationError) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let body = || match error {
        ApplicationError::AdminLotUpdate(AdminLotUpdateError::InvalidCommand) => {
            api_error(StatusCode::BAD_REQUEST, "invalid_lot_command", "后台拍品修改参数无效")
                .into_response()
        }
        ApplicationError::Domain(DomainError::InvalidAmount { .. }) => {
            api_error(StatusCode::BAD_REQUEST, "invalid_amount", "出价金额无效").into_response()
        }
        ApplicationError::Domain(DomainError::BidTooLow { .. }) => {
            api_error(StatusCode::CONFLICT, "bid_too_low", "出价未达到当前最低价").into_response()
        }
        ApplicationError::Domain(DomainError::AlreadyLeading) => {
            api_error(StatusCode::CONFLICT, "already_leading", "当前账户已经领先").into_response()
        }
        ApplicationError::Domain(DomainError::ActiveProxyExists) => {
            api_error(StatusCode::CONFLICT, "active_proxy_exists", "当前账户已有生效中的代理授权")
                .into_response()
        }
        ApplicationError::Domain(DomainError::ProxyAuthorizationNotActive) => api_error(
            StatusCode::CONFLICT,
            "proxy_authorization_not_active",
            "代理授权当前不可降低",
        )
        .into_response(),
        ApplicationError::Domain(DomainError::ProxyMaximumNotLower) => {
            api_error(StatusCode::CONFLICT, "proxy_maximum_not_lower", "新的代理上限必须严格降低")
                .into_response()
        }
        ApplicationError::Domain(DomainError::ProxyMaximumBelowBinding) => api_error(
            StatusCode::CONFLICT,
            "proxy_maximum_below_binding",
            "新的代理上限低于当前绑定价格",
        )
        .into_response(),
        ApplicationError::Domain(DomainError::ProxyReentryMaximumNotHigher) => api_error(
            StatusCode::CONFLICT,
            "proxy_reentry_maximum_not_higher",
            "重新建立授权时必须提高上一次上限",
        )
        .into_response(),
        ApplicationError::Domain(DomainError::ProxyDisabled) => {
            api_error(StatusCode::CONFLICT, "proxy_disabled", "代理竞价已禁用").into_response()
        }
        ApplicationError::Domain(DomainError::ProxyOutbidLimit) => {
            api_error(StatusCode::CONFLICT, "proxy_outbid_limit", "代理出价次数已达上限")
                .into_response()
        }
        ApplicationError::Domain(DomainError::ProxySlowFinal) => {
            api_error(StatusCode::CONFLICT, "proxy_slow_final", "最终阶段不允许新建慢速代理")
                .into_response()
        }
        ApplicationError::Domain(DomainError::InvalidRules(_))
        | ApplicationError::Domain(DomainError::InvalidSchedule(_)) => {
            api_error(StatusCode::CONFLICT, "invalid_policy", "竞价策略无效").into_response()
        }
        ApplicationError::CompetitionTransaction(CompetitionTransactionError::BidderIneligible) => {
            api_error(StatusCode::FORBIDDEN, "bidder_ineligible", "当前账户没有竞价资格")
                .into_response()
        }
        ApplicationError::Domain(DomainError::AuctionClosed)
        | ApplicationError::CompetitionTransaction(CompetitionTransactionError::InvalidState) => {
            api_error(StatusCode::CONFLICT, "auction_not_open", "当前拍卖不接受竞价")
                .into_response()
        }
        ApplicationError::Domain(DomainError::InvalidBidState(_))
        | ApplicationError::CompetitionTransaction(CompetitionTransactionError::Failed(_)) => {
            api_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable", "服务暂时不可用")
                .into_response()
        }
        ApplicationError::CommandLedger(CommandLedgerError::Conflict)
        | ApplicationError::CompetitionTransaction(CompetitionTransactionError::Conflict)
        | ApplicationError::CompetitionTransaction(CompetitionTransactionError::CommandLedger(
            CommandLedgerError::Conflict,
        )) => api_error(StatusCode::CONFLICT, "command_conflict", "请求与既有命令冲突")
            .into_response(),
        ApplicationError::CompetitionTransaction(CompetitionTransactionError::NotFound) => {
            not_found_error().into_response()
        }
        ApplicationError::CapabilityUnavailable(_) => feature_unavailable(CAPABILITY_NOT_PROVIDED),
        // 玩家通知扫描只在 Worker 内运行，不会从 HTTP 命令路径到达；保守映射为暂时不可用。
        ApplicationError::PlayerNotification(_) => competition_unavailable(),
        // 人工处置事实只在 Admin 投递处置端点使用；公开竞价与恢复确认路径不可达，
        // 保守映射为暂时不可用，避免把内部错误种类扩散为公开契约。
        ApplicationError::DeliveryDisposition(_) => competition_unavailable(),
        // 结算退件错误只在 Admin 退件端点使用，这里同样不可达。
        ApplicationError::SettlementReturn(_) => competition_unavailable(),
        map_temporarily_unavailable!() => competition_unavailable(),
    };
    let response = body();
    diagnostics::mapped_response(
        "public_competition",
        "respond_command_failure",
        diagnostic_kind,
        response,
    )
}

pub(crate) fn map_recovery_command_error(error: ApplicationError) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let body = || match error {
        ApplicationError::AdminLotUpdate(AdminLotUpdateError::InvalidCommand) => {
            api_error(StatusCode::BAD_REQUEST, "invalid_lot_command", "后台拍品修改参数无效")
                .into_response()
        }
        ApplicationError::RecoveryCommand(RecoveryCommandError::InvalidCommand) => {
            api_error(StatusCode::BAD_REQUEST, "invalid_recovery_command", "恢复确认参数无效")
                .into_response()
        }
        ApplicationError::RecoveryCommand(RecoveryCommandError::NotFound) => {
            api_error(StatusCode::NOT_FOUND, "not_found", "恢复记录不存在").into_response()
        }
        ApplicationError::RecoveryCommand(RecoveryCommandError::StaleState) => {
            api_error(StatusCode::CONFLICT, "stale_recovery_state", "恢复状态版本已变化")
                .into_response()
        }
        ApplicationError::RecoveryCommand(RecoveryCommandError::NotConfirmable) => {
            api_error(StatusCode::CONFLICT, "recovery_not_confirmable", "恢复状态不允许当前确认")
                .into_response()
        }
        ApplicationError::RecoveryCommand(RecoveryCommandError::EvidenceUnresolved) => {
            api_error(StatusCode::CONFLICT, "recovery_evidence_unresolved", "恢复证据尚未解决")
                .into_response()
        }
        ApplicationError::RecoveryCommand(RecoveryCommandError::SendUnattributed) => api_error(
            StatusCode::CONFLICT,
            "recovery_send_unattributed",
            "退件无法唯一归属到原投递的一次发送，需人工核对",
        )
        .into_response(),
        ApplicationError::RecoveryCommand(RecoveryCommandError::CommandConflict) => {
            api_error(StatusCode::CONFLICT, "command_conflict", "请求与既有命令冲突")
                .into_response()
        }
        ApplicationError::CapabilityUnavailable(_) => feature_unavailable(CAPABILITY_NOT_PROVIDED),
        // 玩家通知扫描只在 Worker 内运行，不会从 HTTP 命令路径到达；保守映射为暂时不可用。
        ApplicationError::PlayerNotification(_) => competition_unavailable(),
        ApplicationError::DeliveryDisposition(_) => competition_unavailable(),
        ApplicationError::SettlementReturn(_) => competition_unavailable(),
        map_temporarily_unavailable!() => competition_unavailable(),
    };
    let response = body();
    diagnostics::mapped_response(
        "admin_recovery",
        "respond_command_failure",
        diagnostic_kind,
        response,
    )
}

pub(crate) fn authentication_error() -> Response {
    // 所有会话认证失败的 401 都经此处记账，供会话失败限流使用；只记账，不决定会话有效性。
    crate::middleware::session_probe::note_session_rejected();
    api_error(StatusCode::UNAUTHORIZED, "unauthenticated", "会话无效或已过期").into_response()
}

pub(crate) fn session_unavailable() -> Response {
    api_error(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable", "会话服务暂不可用")
        .into_response()
}

/// Public 竞价命令依赖失败沿用旧 v1 的统一 503 外壳。
pub(crate) fn competition_unavailable() -> Response {
    api_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable", "服务暂时不可用")
        .into_response()
}

pub(crate) fn internal_error() -> Response {
    api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", "服务内部错误").into_response()
}

#[cfg(test)]
mod tests {
    use auction_application::auction::AuctionLifecycleAction;
    use auction_application::core::{
        ApplicationError, CommandLedgerError, CompetitionTransactionError, SessionError,
    };
    use auction_domain::{BidAmount, DomainError};
    use axum::http::StatusCode;

    use super::{
        authentication_error, map_admin_lifecycle_error, map_competition_error, map_login_error,
    };
    use crate::server::contract_fixtures::assert_http;

    #[tokio::test]
    async fn admin_lifecycle_error_contract_fixture() {
        assert_http(
            "admin/error-stale-auction-state",
            StatusCode::CONFLICT,
            map_admin_lifecycle_error(
                AuctionLifecycleAction::Open,
                ApplicationError::CompetitionTransaction(CompetitionTransactionError::StaleState),
            ),
        )
        .await;
    }

    #[tokio::test]
    async fn public_competition_error_contract_fixtures() {
        for (name, status, error) in [
            ("invalid-amount", StatusCode::BAD_REQUEST, DomainError::InvalidAmount { value: 0 }),
            (
                "bid-too-low",
                StatusCode::CONFLICT,
                DomainError::BidTooLow { minimum: BidAmount::new(2_000).expect("最低价") },
            ),
            ("already-leading", StatusCode::CONFLICT, DomainError::AlreadyLeading),
            ("active-proxy-exists", StatusCode::CONFLICT, DomainError::ActiveProxyExists),
            ("auction-not-open", StatusCode::CONFLICT, DomainError::AuctionClosed),
            ("proxy-disabled", StatusCode::CONFLICT, DomainError::ProxyDisabled),
            ("proxy-slow-final", StatusCode::CONFLICT, DomainError::ProxySlowFinal),
            ("proxy-outbid-limit", StatusCode::CONFLICT, DomainError::ProxyOutbidLimit),
            (
                "proxy-reentry-maximum-not-higher",
                StatusCode::CONFLICT,
                DomainError::ProxyReentryMaximumNotHigher,
            ),
            ("proxy-maximum-not-lower", StatusCode::CONFLICT, DomainError::ProxyMaximumNotLower),
            (
                "proxy-maximum-below-binding",
                StatusCode::CONFLICT,
                DomainError::ProxyMaximumBelowBinding,
            ),
            (
                "proxy-authorization-not-active",
                StatusCode::CONFLICT,
                DomainError::ProxyAuthorizationNotActive,
            ),
            ("invalid-policy", StatusCode::CONFLICT, DomainError::InvalidRules("样本")),
            (
                "temporarily-unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
                DomainError::InvalidBidState("样本"),
            ),
        ] {
            assert_http(
                &format!("public/error-{name}"),
                status,
                map_competition_error(ApplicationError::Domain(error)),
            )
            .await;
        }
        assert_http(
            "public/error-bidder-ineligible",
            StatusCode::FORBIDDEN,
            map_competition_error(ApplicationError::CompetitionTransaction(
                CompetitionTransactionError::BidderIneligible,
            )),
        )
        .await;
        assert_http(
            "public/error-command-conflict",
            StatusCode::CONFLICT,
            map_competition_error(ApplicationError::CommandLedger(CommandLedgerError::Conflict)),
        )
        .await;
    }

    #[tokio::test]
    async fn public_session_error_contract_fixtures() {
        for (name, status, error) in [
            ("public/error-invalid-key", StatusCode::BAD_REQUEST, SessionError::InvalidLoginKey),
            (
                "public/error-invalid-credentials",
                StatusCode::UNAUTHORIZED,
                SessionError::InvalidCredentials,
            ),
            (
                "public/error-account-blacklisted",
                StatusCode::FORBIDDEN,
                SessionError::AccountInactive {
                    public_reason: Some("示例封禁原因".to_owned())
                },
            ),
        ] {
            assert_http(name, status, map_login_error(ApplicationError::Session(error))).await;
        }
        assert_http(
            "public/error-unauthenticated",
            StatusCode::UNAUTHORIZED,
            authentication_error(),
        )
        .await;
    }
}
