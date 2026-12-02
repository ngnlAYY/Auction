//! 投递队列的检索与人工命令。
//! 列表只提交显式筛选与分页；释放/重试/reconcile 都携带按输入复用的 `command_id` 与版本
//! fence，浏览器不推导状态机，幂等与审计归服务端所有。

use auction_contracts::{
    ADMIN_DELIVERY_RECONCILE_FAILURE_CODES, AdminDeliveryCommandRequest,
    AdminDeliveryCommandResponse, AdminDeliveryListResponse,
};
use gloo_net::http::Method;
use uuid::Uuid;

use super::super::AdminWriteFailure;
use super::super::transport::WriteRequest;
use super::DELIVERY_PROJECTION_INCLUDE;
use super::decode::{
    StrictDeliveryEnvelope, decode_delivery_command, decode_delivery_list, parse_delivery_time,
};
use crate::api::{
    Delivery, DeliveryPage, MAX_JSON_SAFE_INTEGER, invalid_response_error, pagination,
    response_error, send_get, valid_status, valid_trimmed_text, valid_uuid,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeliveryAction {
    Release,
    Retry,
    ReconcileRetry,
    ReconcileSucceeded,
    ReconcileFailed,
}

impl DeliveryAction {
    pub(crate) const fn path(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Retry => "retry",
            Self::ReconcileRetry | Self::ReconcileSucceeded | Self::ReconcileFailed => "reconcile",
        }
    }

    pub(crate) const fn request_action(self) -> Option<&'static str> {
        match self {
            Self::Release | Self::Retry => None,
            Self::ReconcileRetry => Some("retry"),
            Self::ReconcileSucceeded => Some("succeeded"),
            Self::ReconcileFailed => Some("failed"),
        }
    }
}

/// 投递检索条件；空串表示该维度未设置，由页面从地址栏恢复。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeliverySearchFilters {
    pub recipient: String,
    pub reference: String,
    pub template: String,
    pub category: String,
    pub world: String,
    pub created_from: String,
    pub created_to: String,
}

impl DeliverySearchFilters {
    /// 客户端只做格式与上限检查；服务端仍按闭集和精确匹配失败关闭。
    fn validate(&self) -> bool {
        valid_filter_text(&self.recipient, 256)
            && (self.reference.is_empty() || valid_uuid(&self.reference))
            && valid_filter_text(&self.template, 64)
            && (self.category.is_empty()
                || matches!(
                    self.category.as_str(),
                    "outbid"
                        | "account"
                        | "intake"
                        | "settlement"
                        | "equipment"
                        | "operations"
                        | "manual"
                ))
            && (self.world.is_empty() || matches!(self.world.as_str(), "main" | "isekai"))
            && valid_filter_time(&self.created_from)
            && valid_filter_time(&self.created_to)
    }
}

fn valid_filter_text(value: &str, maximum: usize) -> bool {
    value.is_empty()
        || (value.len() <= maximum && value == value.trim() && !value.chars().any(char::is_control))
}

fn valid_filter_time(value: &str) -> bool {
    value.is_empty() || parse_delivery_time(value).is_some()
}

/// 列表的唯一 URL 构造点：只提交显式筛选与分页，并总是请求扩展投影，本页面的队列才会列出
/// 结算退件 Take 投递（缺省投影不含它们）。
pub(super) fn delivery_list_url(
    status: &str,
    filters: &DeliverySearchFilters,
    page: i64,
    page_size: i64,
) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query
        .append_pair("page", &page.max(1).to_string())
        .append_pair("page_size", &page_size.to_string());
    if !status.is_empty() {
        query.append_pair("status", status.trim());
    }
    for (key, value) in [
        ("recipient", filters.recipient.as_str()),
        ("reference", filters.reference.as_str()),
        ("template", filters.template.as_str()),
        ("category", filters.category.as_str()),
        ("world", filters.world.as_str()),
        ("created_from", filters.created_from.as_str()),
        ("created_to", filters.created_to.as_str()),
    ] {
        if !value.is_empty() {
            query.append_pair(key, value);
        }
    }
    query.append_pair("include", DELIVERY_PROJECTION_INCLUDE);
    format!("/api/v1/admin/deliveries?{}", query.finish())
}

/// 读取指定状态、筛选与页码的 delivery 安全投影。
pub(crate) async fn fetch_deliveries(
    status: String,
    filters: DeliverySearchFilters,
    page: i64,
    page_size: i64,
) -> Result<DeliveryPage, String> {
    pagination::validate(page, page_size, 100, 100_000)?;
    // status 与其他筛选一样在浏览器边界失败关闭：先裁剪，再走服务端闭集。
    let status = status.trim();
    if !filters.validate() || (!status.is_empty() && !valid_status(status)) {
        return Err("invalid_delivery_filter".to_owned());
    }
    let url = delivery_list_url(status, &filters, page, page_size);
    let response = send_get(&url).await?;
    if !response.ok() {
        return Err(response_error(response).await);
    }
    let payload: StrictDeliveryEnvelope<AdminDeliveryListResponse> = response
        .json_bounded(super::MAX_DELIVERY_RESPONSE_BYTES)
        .await
        .map_err(invalid_response_error)?;
    decode_delivery_list(payload, page, page_size)
        .map_err(|_| invalid_response_error("delivery_list"))
}

pub(crate) async fn execute_delivery(
    command_id: Uuid,
    delivery_id: String,
    action: DeliveryAction,
    expected_fencing_version: i64,
    external_reference: Option<String>,
    failure_code: Option<String>,
) -> Result<Delivery, AdminWriteFailure> {
    // 与 delivery/mod.rs 的其它写命令一致：路径段、命令 ID、版本 fence 与动作附加字段都在
    // 发出前失败关闭，畸形 id 不能改写目标端点，越界 fence 也不占用 command_id。
    if !valid_uuid(&delivery_id) {
        return Err(AdminWriteFailure::not_sent("invalid_delivery_id"));
    }
    if command_id.is_nil()
        || !(1..=MAX_JSON_SAFE_INTEGER).contains(&expected_fencing_version)
        || !valid_action_fields(action, external_reference.as_deref(), failure_code.as_deref())
    {
        return Err(AdminWriteFailure::not_sent("invalid_delivery_command"));
    }
    let command = AdminDeliveryCommandRequest {
        command_id,
        expected_fencing_version,
        action: action.request_action().map(str::to_owned),
        external_reference,
        failure_code,
    };
    let url = format!("/api/v1/admin/deliveries/{delivery_id}/{}", action.path());
    let response = WriteRequest::general(&url, Method::POST).send_json(&command).await?;
    let payload: StrictDeliveryEnvelope<AdminDeliveryCommandResponse> = response
        .json_bounded(super::MAX_DELIVERY_RESPONSE_BYTES)
        .await
        .map_err(AdminWriteFailure::invalid_response)?;
    decode_delivery_command(payload, &delivery_id, action, expected_fencing_version)
        .map_err(|()| AdminWriteFailure::invalid_response("delivery_result"))
}

/// 与服务端 `normalize_action_fields` 对齐：释放/重试不带附加字段；三种 reconcile 只接受
/// 与动作配对的结果字段，其余组合在浏览器边界失败关闭。
fn valid_action_fields(
    action: DeliveryAction,
    external_reference: Option<&str>,
    failure_code: Option<&str>,
) -> bool {
    match action {
        DeliveryAction::Release | DeliveryAction::Retry | DeliveryAction::ReconcileRetry => {
            external_reference.is_none() && failure_code.is_none()
        }
        DeliveryAction::ReconcileSucceeded => {
            external_reference.is_some_and(valid_trimmed_text) && failure_code.is_none()
        }
        DeliveryAction::ReconcileFailed => {
            external_reference.is_none()
                && failure_code
                    .is_some_and(|code| ADMIN_DELIVERY_RECONCILE_FAILURE_CODES.contains(&code))
        }
    }
}
