//! 个人寄售 MoogleMail 互动通知偏好的读取与 CAS 保存处理器。

use std::net::SocketAddr;

use auction_application::consignment::ConsignmentError;
use auction_application::consignment::ConsignmentNotificationPreferenceError;
use auction_application::runtime_switches::RuntimeSwitches;
use auction_contracts::ConsignmentNotificationPreferenceResponse;
use auction_contracts::UpdateConsignmentNotificationPreferenceRequest;
use auction_domain::CommandId;
use auction_domain::UserId;
use auction_domain::consignment::ConsignmentMmNotificationPreference;
use axum::extract::ConnectInfo;
use axum::extract::Request;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::Uri;
use axum::response::IntoResponse;

use super::InteractionState;
use crate::errors::api_error;
use crate::errors::consignment::unavailable;
use crate::public::consignment::input;
use crate::public::consignment::response;
use crate::public::consignment::response::RouteResult;

/// 读取当前登录账号的三类寄售 MM 互动通知偏好与管理员全局开关快照。
pub(super) async fn get_preference<S: InteractionState>(
    State(state): State<S>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult {
    let identity = input::private_identity(state.public_state(), &headers).await?;
    input::no_query(&uri)?;
    let service = state.interaction().service.as_ref().ok_or(ConsignmentError::Unavailable)?;
    let record = service
        .get_notification_preference(UserId::from_uuid(identity.user_id))
        .await
        .map_err(unavailable)?
        .ok_or(ConsignmentError::Unavailable)?;
    let global_enabled = state
        .public_state()
        .runtime_switch_snapshot()
        .is_some_and(RuntimeSwitches::consignment_mm_notifications_enabled);
    response::loaded(ConsignmentNotificationPreferenceResponse {
        global_enabled,
        offers: record.preference.offers,
        comments: record.preference.comments,
        sales: record.preference.sales,
        version: record.version,
    })
}

/// 更新当前登录账号的寄售 MM 互动通知偏好（带乐观锁版本与幂等命令 ID）。
pub(super) async fn set_preference<S: InteractionState>(
    State(state): State<S>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    request: Request,
) -> RouteResult {
    let (parts, body) = request.into_parts();
    let identity =
        input::mutation_identity(state.public_state(), &parts.headers, address, &parts.uri).await?;
    let wire: UpdateConsignmentNotificationPreferenceRequest =
        input::decode_write(&parts.headers, body).await?;
    let service = state.interaction().service.as_ref().ok_or(ConsignmentError::Unavailable)?;
    let command_id = CommandId::from_uuid(wire.command_id);

    let result = service
        .set_notification_preference(
            UserId::from_uuid(identity.user_id),
            command_id,
            ConsignmentMmNotificationPreference {
                offers: wire.offers,
                comments: wire.comments,
                sales: wire.sales,
            },
            wire.expected_version,
        )
        .await;

    match result {
        Ok(record) => {
            let global_enabled = state
                .public_state()
                .runtime_switch_snapshot()
                .is_some_and(RuntimeSwitches::consignment_mm_notifications_enabled);
            response::applied(
                "寄售邮件通知偏好已保存",
                ConsignmentNotificationPreferenceResponse {
                    global_enabled,
                    offers: record.preference.offers,
                    comments: record.preference.comments,
                    sales: record.preference.sales,
                    version: record.version,
                },
            )
        }
        Err(ConsignmentNotificationPreferenceError::VersionConflict) => Ok(api_error(
            StatusCode::CONFLICT,
            "version_conflict",
            "通知偏好版本已变化，请刷新后重试",
        )
        .into_response()),
        Err(ConsignmentNotificationPreferenceError::CommandConflict) => {
            Err(ConsignmentError::CommandIdConflict.into())
        }
        Err(ConsignmentNotificationPreferenceError::Unavailable) => {
            Err(ConsignmentError::Unavailable.into())
        }
    }
}
