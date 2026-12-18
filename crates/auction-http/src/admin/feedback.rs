//! Admin 反馈台 HTTP 适配器：分页读取与处置命令。
//! HTTP 只负责输入闭集、会话/CSRF 与 DTO 映射；处置是否可写、重放与审计由应用命令和存储拥有。

use std::net::SocketAddr;

use auction_application::core::diagnostics::DiagnosticError;
use auction_application::feedback::{
    DisposeFeedbackCommand, FeedbackConsoleEntry, FeedbackConsolePage, FeedbackConsoleQuery,
    FeedbackError, FeedbackStatusFilter, MAX_FEEDBACK_CONSOLE_PAGE_SIZE,
};
use auction_contracts::{
    AdminFeedbackDispositionFactResponse, AdminFeedbackDispositionRequest,
    AdminFeedbackDispositionResponse, AdminFeedbackDispositionResultResponse,
    AdminFeedbackEntryResponse, AdminFeedbackListResponse, ApiResponse,
};
use auction_domain::FeedbackDisposition;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode, Uri},
    middleware,
    response::{IntoResponse, Response},
};

use crate::diagnostics;
use crate::errors::{
    Reject, api_response, invalid_json, invalid_query, require_empty_query, storage_unavailable,
};
use crate::mapping::timestamp;
use crate::middleware::boundary::normalize_api_rejection;
use crate::middleware::boundary::request_id;
use crate::middleware::method_strict::MethodRouterExt as _;
use crate::middleware::method_strict::get;
use crate::middleware::method_strict::post;
use crate::middleware::response_cache;
use crate::middleware::strict_json;
use crate::query::{parse_canonical_uuid, parse_positive_i64, parse_query};
use crate::session::{authenticated_admin_mutation, authenticated_admin_session, internal_error};
use crate::state::AdminApiState;

const DEFAULT_PAGE_SIZE: i64 = 50;
/// 处置请求体上限。备注至多 1024 字节，最坏每字节写成 6 字节转义；连同命令 ID 与处置不到 7 KiB。
const MAX_DISPOSITION_BYTES: usize = 8 << 10;

/// 将反馈台的两条路由放入给定路由器，沿用 Admin 业务路由的无缓存与拒绝归一边界。
pub(crate) fn mount(router: Router<AdminApiState>) -> Router<AdminApiState> {
    let routes = Router::new()
        .route("/api/v1/admin/feedback", get(list))
        .route(
            "/api/v1/admin/feedback/{feedback_id}/disposition",
            post(dispose).strict_body(strict_json::post(MAX_DISPOSITION_BYTES)),
        )
        .route_layer(middleware::from_fn(response_cache::no_store))
        .route_layer(middleware::from_fn(normalize_api_rejection));
    router.merge(routes)
}

/// 读取一页反馈，按受理时间从新到旧；缺省只看尚未处置的。
async fn list(
    State(state): State<AdminApiState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, Reject> {
    authenticated_admin_session(&state, &headers).await?;
    let invalid = || invalid_query("反馈查询参数无效");
    let query = parse_query(&uri, &["status", "page", "page_size"]).map_err(|()| invalid())?;
    let status = match query.get("status") {
        None => FeedbackStatusFilter::default(),
        Some(value) => FeedbackStatusFilter::parse(value).ok_or_else(invalid)?,
    };
    let page =
        parse_positive_i64(query.get("page"), 1, Some(i64::MAX / 2)).map_err(|()| invalid())?;
    let page_size = parse_positive_i64(
        query.get("page_size"),
        DEFAULT_PAGE_SIZE,
        Some(MAX_FEEDBACK_CONSOLE_PAGE_SIZE),
    )
    .map_err(|()| invalid())?;
    let request = FeedbackConsoleQuery { status, page, page_size };
    if request.validate().is_err() {
        return Err(invalid().into());
    }
    let console =
        state.feedback_console().ok_or_else(|| storage_unavailable("反馈台需要已配置的数据库"))?;
    Ok(match console.list_feedback(request).await {
        Ok(page) => Json(ApiResponse::ok("ok", list_response(page))).into_response(),
        Err(error) => map_error("list_feedback", error),
    })
}

/// 处置一条反馈：标记已处理或不采纳并留内部备注。只追加一条事实，没有撤销；同一命令原样重放
/// 返回原结果（不变量 1、8）。
async fn dispose(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(feedback_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<Response, Reject> {
    let identity = authenticated_admin_mutation(&state, &headers, address).await?.1;
    require_empty_query(&uri, "反馈查询参数无效")?;
    let command = dispose_command(&feedback_id, &body, identity.actor, request_id(&headers))?;
    let console =
        state.feedback_console().ok_or_else(|| storage_unavailable("反馈台需要已配置的数据库"))?;
    Ok(match console.dispose_feedback(command).await {
        Ok(result) => Json(ApiResponse::ok(
            "ok",
            AdminFeedbackDispositionResponse {
                feedback: AdminFeedbackDispositionResultResponse {
                    id: result.feedback_id.to_string(),
                    disposition: result.disposition.as_str().to_owned(),
                    handled_at: timestamp(result.handled_at),
                    replayed: result.replayed,
                },
            },
        ))
        .into_response(),
        Err(error) => map_error("dispose_feedback", error),
    })
}

/// 把路径、正文与会话操作者映射为处置命令；任何字段不合规则都失败关闭，不修剪备注。
fn dispose_command(
    feedback_id: &str,
    body: &[u8],
    actor: String,
    request_id: Option<String>,
) -> Result<DisposeFeedbackCommand, Box<Response>> {
    // 不是规范 UUID 的路径不可能指向任何反馈。
    let Some(feedback_id) = parse_canonical_uuid(feedback_id) else {
        return Err(Box::new(error_response(FeedbackError::NotFound)));
    };
    let Ok(request) = serde_json::from_slice::<AdminFeedbackDispositionRequest>(body) else {
        return Err(Box::new(invalid_json()));
    };
    let Some(command_id) = parse_canonical_uuid(&request.command_id) else {
        return Err(Box::new(api_response(
            StatusCode::BAD_REQUEST,
            "invalid_command_id",
            "命令 ID 无效",
        )));
    };
    let Some(disposition) = FeedbackDisposition::from_name(&request.disposition) else {
        return Err(Box::new(error_response(FeedbackError::Invalid)));
    };
    DisposeFeedbackCommand::new(
        command_id,
        feedback_id,
        disposition,
        request.note,
        actor,
        request_id,
    )
    .map_err(|error| Box::new(error_response(error)))
}

fn list_response(page: FeedbackConsolePage) -> AdminFeedbackListResponse {
    AdminFeedbackListResponse {
        entries: page.entries.into_iter().map(map_entry).collect(),
        page: page.page,
        page_size: page.page_size,
        total: page.total,
        open_total: page.open_total,
        handled_total: page.handled_total,
    }
}

fn map_entry(entry: FeedbackConsoleEntry) -> AdminFeedbackEntryResponse {
    AdminFeedbackEntryResponse {
        id: entry.feedback_id.to_string(),
        category: entry.category.as_str().to_owned(),
        body: entry.body,
        submitter_kind: entry.submitter_kind.as_str().to_owned(),
        user_id: entry.user_id.map(|user_id| user_id.to_string()),
        username: entry.username,
        guest_name: entry.guest_name,
        created_at: timestamp(entry.created_at),
        disposition: entry.disposition.map(|fact| AdminFeedbackDispositionFactResponse {
            disposition: fact.disposition.as_str().to_owned(),
            note: fact.note,
            actor_id: fact.actor_id,
            handled_at: timestamp(fact.handled_at),
        }),
    }
}

fn map_error(operation: &'static str, error: FeedbackError) -> Response {
    // 只记录诊断种类，不输出反馈正文、备注或底层 SQL。
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    diagnostics::mapped_response(
        "admin_feedback",
        operation,
        diagnostic_kind,
        error_response(error),
    )
}

fn error_response(error: FeedbackError) -> Response {
    match error {
        FeedbackError::Invalid => {
            api_response(StatusCode::UNPROCESSABLE_ENTITY, "invalid_feedback", "反馈处置参数无效")
        }
        FeedbackError::NotFound => {
            api_response(StatusCode::NOT_FOUND, "feedback_not_found", "不存在该反馈")
        }
        FeedbackError::CommandConflict => {
            api_response(StatusCode::CONFLICT, "command_conflict", "同一命令 ID 已用于不同请求")
        }
        FeedbackError::AlreadyHandled => {
            api_response(StatusCode::CONFLICT, "feedback_conflict", "该反馈已被处置，请刷新后查看")
        }
        FeedbackError::OutcomeUnknown => api_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "outcome_unknown",
            "提交结果未知；请用原命令 ID 与原参数重试",
        ),
        FeedbackError::Corrupt => internal_error(),
        // 受理侧的两种拒绝不会出现在反馈台端口上；出现即按依赖不可用处理。
        FeedbackError::AnonymousDisabled
        | FeedbackError::RateLimited { .. }
        | FeedbackError::Unavailable => storage_unavailable("反馈台暂不可用"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use auction_application::feedback::{
        DisposeFeedbackCommand, FeedbackConsole, FeedbackConsoleEntry, FeedbackConsolePage,
        FeedbackConsoleQuery, FeedbackDispositionFact, FeedbackDispositionResult, FeedbackError,
        FeedbackFuture,
    };
    use auction_domain::{FeedbackCategory, FeedbackDisposition, FeedbackSubmitterKind};
    use auction_time::{Duration, Timestamp};
    use axum::body::Body;
    use axum::http::{Method, StatusCode};
    use serde_json::Value;
    use uuid::Uuid;

    use crate::AdminApiState;
    use crate::server::contract_fixtures::{
        admin_request, admin_state, assert_wire, response_json, wire_fixture,
    };

    const HANDLED_ID: Uuid = Uuid::from_u128(0x0190_f2b4_1c2d_4e5f_8a6b_7c8d_9e0f_2001);
    const OPEN_ID: Uuid = Uuid::from_u128(0x0190_f2b4_1c2d_4e5f_8a6b_7c8d_9e0f_2002);
    const MISSING_ID: Uuid = Uuid::from_u128(0x0190_f2b4_1c2d_4e5f_8a6b_7c8d_9e0f_2003);

    fn at(hour: u32, minute: u32) -> Timestamp {
        Timestamp::from_ymd_hms(2026, 12, 18, hour, minute, 0).expect("样本时刻")
    }

    struct FeedbackTestPorts;

    impl FeedbackConsole for FeedbackTestPorts {
        fn list_feedback(
            &self,
            query: FeedbackConsoleQuery,
        ) -> FeedbackFuture<'_, FeedbackConsolePage> {
            let page = FeedbackConsolePage {
                entries: vec![
                    FeedbackConsoleEntry {
                        feedback_id: OPEN_ID,
                        category: FeedbackCategory::Suggestion,
                        body: "希望出价记录可以按装备名筛选".to_owned(),
                        submitter_kind: FeedbackSubmitterKind::Anonymous,
                        user_id: None,
                        username: None,
                        guest_name: Some("Visitor".to_owned()),
                        created_at: at(9, 30),
                        disposition: None,
                    },
                    FeedbackConsoleEntry {
                        feedback_id: HANDLED_ID,
                        category: FeedbackCategory::Problem,
                        body: "出价按钮点了没反应\n\n浏览器：Firefox".to_owned(),
                        submitter_kind: FeedbackSubmitterKind::User,
                        user_id: Some(Uuid::from_u128(0x0190_f2b4_1c2d_4e5f_8a6b_7c8d_9e0f_1001)),
                        username: Some("FixtureUser".to_owned()),
                        guest_name: None,
                        created_at: at(8, 0) + Duration::milliseconds(110),
                        disposition: Some(FeedbackDispositionFact {
                            disposition: FeedbackDisposition::Resolved,
                            note: "0.1.15 已修复".to_owned(),
                            actor_id: "admin".to_owned(),
                            handled_at: at(10, 0),
                        }),
                    },
                ],
                page: 1,
                page_size: 50,
                total: 2,
                open_total: 1,
                handled_total: 1,
            };
            page.validate(&query).expect("列表样本匹配请求");
            Box::pin(async { Ok(page) })
        }

        fn dispose_feedback(
            &self,
            command: DisposeFeedbackCommand,
        ) -> FeedbackFuture<'_, FeedbackDispositionResult> {
            command.validate().expect("有效处置命令");
            assert_eq!(command.actor_id, "fixture-admin");
            let outcome = match command.feedback_id {
                HANDLED_ID => Err(FeedbackError::AlreadyHandled),
                MISSING_ID => Err(FeedbackError::NotFound),
                feedback_id => Ok(FeedbackDispositionResult {
                    feedback_id,
                    disposition: command.disposition,
                    handled_at: at(10, 0),
                    replayed: false,
                }),
            };
            Box::pin(async move { outcome })
        }
    }

    fn test_state() -> AdminApiState {
        admin_state().with_feedback_console(Arc::new(FeedbackTestPorts))
    }

    async fn dispose(feedback_id: &str, body: Value) -> (StatusCode, Value) {
        let uri = format!("/api/v1/admin/feedback/{feedback_id}/disposition");
        let response =
            admin_request(test_state(), Method::POST, &uri, Body::from(body.to_string())).await;
        let status = response.status();
        (status, response_json(status, response).await)
    }

    #[tokio::test]
    async fn feedback_contract_fixtures() {
        let response = admin_request(
            test_state(),
            Method::GET,
            "/api/v1/admin/feedback?status=all&page=1&page_size=50",
            Body::empty(),
        )
        .await;
        assert_wire("admin/feedback-list", response_json(StatusCode::OK, response).await);

        // 处置样本的回执回显路径里的反馈 ID。
        let mut expected = wire_fixture("admin/feedback-disposition");
        expected["data"]["feedback"]["id"] = OPEN_ID.to_string().into();
        let (status, body) =
            dispose(&OPEN_ID.to_string(), wire_fixture("admin/feedback-disposition-request")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, expected);
    }

    /// 处置的拒绝都是确定的“本次未写入”：闭集外的处置、越界备注、不存在与已被处置各有稳定代码。
    #[tokio::test]
    async fn disposition_rejections_have_stable_codes() {
        let request = || wire_fixture("admin/feedback-disposition-request");
        let mut unknown_disposition = request();
        unknown_disposition["disposition"] = "reopened".into();
        let mut multiline_note = request();
        multiline_note["note"] = "第一行\n第二行".into();
        let mut invalid_command = request();
        invalid_command["command_id"] = "not-a-uuid".into();
        let open = OPEN_ID.to_string();
        for (feedback_id, body, status, code) in [
            (
                open.as_str(),
                unknown_disposition,
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_feedback",
            ),
            (open.as_str(), multiline_note, StatusCode::UNPROCESSABLE_ENTITY, "invalid_feedback"),
            (open.as_str(), invalid_command, StatusCode::BAD_REQUEST, "invalid_command_id"),
            ("not-a-uuid", request(), StatusCode::NOT_FOUND, "feedback_not_found"),
            (&MISSING_ID.to_string(), request(), StatusCode::NOT_FOUND, "feedback_not_found"),
            (&HANDLED_ID.to_string(), request(), StatusCode::CONFLICT, "feedback_conflict"),
        ] {
            let (actual, response) = dispose(feedback_id, body).await;
            assert_eq!(actual, status, "{feedback_id}: {response}");
            assert_eq!(response["code"], code, "{feedback_id}");
        }
    }
}
