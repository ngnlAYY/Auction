//! 登记状态与原命令回执的只读处理器。

use std::time::Duration;

use auction_application::consignment::{
    ConsignmentError, ListingRegistrationAvailability, ListingWorlds,
};
use auction_contracts::{ConsignmentStatus, ListingFeeBps, ListingMode, ListingWorld};
use auction_domain::consignment::ListingPrice;
use auction_domain::{CommandId, UserId};
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Uri};
use tokio::time::timeout;

use crate::errors::consignment::unavailable;
use crate::public::consignment::input;
use crate::public::consignment::mapping;
use crate::public::consignment::response::{RouteResult, loaded};
use crate::public::consignment::{ConsignmentCapabilities, ConsignmentState};

const REGISTRATION_AVAILABILITY_BUDGET: Duration = Duration::from_secs(1);

/// 加载有效开关与当前登记就绪的两世界能力。
pub(super) async fn status<S: ConsignmentState>(State(state): State<S>, uri: Uri) -> RouteResult {
    input::no_query(&uri)?;
    let capabilities = state.consignment();
    let worlds = registration_worlds(capabilities).await;
    let registration_worlds: Vec<_> =
        [worlds.main.then_some(ListingWorld::Main), worlds.isekai.then_some(ListingWorld::Isekai)]
            .into_iter()
            .flatten()
            .collect();
    let registration_ready = !registration_worlds.is_empty();
    let registration_modes = if registration_ready {
        vec![ListingMode::Direct, ListingMode::Consigned]
    } else {
        Vec::new()
    };
    loaded(ConsignmentStatus {
        enabled: capabilities.enabled,
        registration_ready,
        registration_modes,
        registration_worlds,
        accepts_mail: false,
        purchasable: false,
        fee_bps: ListingFeeBps::new(i64::from(capabilities.fee_bps.value()))
            .ok_or(ConsignmentError::Unavailable)?,
        min_price: ListingPrice::MIN,
        max_price: ListingPrice::MAX,
    })
}

async fn registration_worlds(capabilities: &ConsignmentCapabilities) -> ListingWorlds {
    if capabilities.enabled
        && let (Some(reader), Some(crypto)) =
            (&capabilities.public_read, &capabilities.replay_crypto)
        && let Ok(Ok(ListingRegistrationAvailability::Ready(worlds))) = timeout(
            REGISTRATION_AVAILABILITY_BUDGET,
            reader.registration_availability(crypto.as_ref()),
        )
        .await
        && capabilities.registration_sealer_available
        && capabilities.register.is_some()
    {
        return worlds;
    }
    // 就绪查询超时或无可用依赖时只公告配置，外层请求期限仍由 HTTP 边界负责。
    ListingWorlds::default()
}

/// 按当前会话查已提交命令，保留首次业务状态和回执。
pub(super) async fn owned_command<S: ConsignmentState>(
    State(state): State<S>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
) -> RouteResult {
    let identity = input::private_identity(state.public_state(), &headers).await?;
    input::no_query(&uri)?;
    let command_id = CommandId::from_uuid(input::command_id(path)?);
    let reader = state.consignment().owned_read.as_ref().ok_or(ConsignmentError::Unavailable)?;
    let entry = reader
        .owned_command(UserId::from_uuid(identity.user_id), command_id)
        .await
        .map_err(unavailable)?
        .ok_or(ConsignmentError::CommandNotFound)?;
    if entry.command_id != command_id {
        return Err(ConsignmentError::Unavailable.into());
    }
    loaded(mapping::stored_command(entry)?)
}

/// 凭原命令 ID 读取免登录登记的首次决定与挂单进度；不读会话，不回显自填名。
pub(super) async fn direct_command<S: ConsignmentState>(
    State(state): State<S>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
) -> RouteResult {
    input::no_query(&uri)?;
    let command_id = CommandId::from_uuid(input::command_id(path)?);
    let capabilities = state.consignment();
    if !capabilities.enabled {
        return Err(ConsignmentError::Disabled.into());
    }
    let reader = capabilities.public_read.as_ref().ok_or(ConsignmentError::Unavailable)?;
    // 不变量 1：命令 ID 是客户端生成的 UUIDv4，只能查到匿名登记账本中的原决定。
    let receipt = reader
        .anonymous_command(command_id)
        .await
        .map_err(unavailable)?
        .ok_or(ConsignmentError::CommandNotFound)?;
    if receipt.command.command_id != command_id {
        return Err(ConsignmentError::Unavailable.into());
    }
    loaded(mapping::direct_command(receipt)?)
}
