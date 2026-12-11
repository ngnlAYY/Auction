//! runtime 配置投影的回归用例：GET、校验与更新响应都经 `map_snapshot` 生成，邮件区块必须
//! 补齐全部省略键，且补齐后的文档原样提交时仍序列化回同一指纹；告警区块的长期未领取阈值只在
//! 新页面显式 include 时输出，缺省投影保持已发布闭集。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use auction_application::admin::{
    AdminRuntimeConfigError, AdminRuntimeConfigPort, AdminRuntimeDocument, AdminRuntimeSnapshot,
    AdminRuntimeUpdateCommand, WorkerRestartState,
};
use auction_application::core::ApplicationFuture;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::{
    RuntimeProjection, get, map_error, map_snapshot, runtime_projection, update, validate,
};
use crate::admin::auctions::command_test_support::{VALID_UUID, headers, state_with_runtime};
use crate::server::contract_fixtures::{assert_http, response_json, wire_fixture};

/// 直接调用 handler 的单测绕过了路由层；生产路由原先由 `strict_json` 提供的 JSON 媒体类型在这里补齐。
fn json_headers() -> axum::http::HeaderMap {
    let mut map = headers();
    map.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    map
}

/// 缺省投影：旧页面不带 include。
const DEFAULT_PROJECTION: RuntimeProjection = RuntimeProjection {
    equipment_taxonomy: false,
    collection_overdue_threshold: false,
    worker_restart_state: false,
};

/// 新页面带 `include=fulfillment_collection_overdue_age_seconds`。
const THRESHOLD_PROJECTION: RuntimeProjection = RuntimeProjection {
    equipment_taxonomy: false,
    collection_overdue_threshold: true,
    worker_restart_state: false,
};

fn document(value: Value) -> AdminRuntimeDocument {
    serde_json::from_value(value).expect("测试 runtime 文档必须可解析")
}

/// 按文件快照投影（缺省投影）；返回投影文档与快照指纹。
fn project(document: AdminRuntimeDocument) -> (Value, String) {
    project_with(document, DEFAULT_PROJECTION)
}

fn project_with(document: AdminRuntimeDocument, projection: RuntimeProjection) -> (Value, String) {
    let fingerprint = document.fingerprint();
    let snapshot = AdminRuntimeSnapshot {
        document,
        fingerprint: fingerprint.clone(),
        restart_required: false,
    };
    let response = map_snapshot(snapshot, projection).expect("合法快照必须可投影");
    assert_eq!(response.fingerprint, fingerprint, "投影不改变物理文档指纹");
    (response.document, fingerprint)
}

/// 管理端把补齐后的完整投影原样作为候选提交：服务端解析后与补齐前的文档同一指纹，
/// 默认值不会写进物理文件，也不会让未改动的保存产生新的命令摘要。
#[test]
fn resubmitted_projection_keeps_the_canonical_fingerprint() {
    for source in [json!({}), json!({"operations": {"mail": {"managed": true}}})] {
        let mut materialized = document(source.clone());
        materialized.materialize_business_defaults();
        let (projected, _) = project(document(source));
        assert_eq!(document(projected).fingerprint(), materialized.fingerprint());
    }
}

async fn parse(query: &str) -> Result<RuntimeProjection, StatusCode> {
    let uri: Uri = format!("/api/v1/admin/config{query}").parse().expect("测试 URI");
    match runtime_projection(&uri, true) {
        Ok(projection) => Ok(projection),
        Err(response) => {
            let status = response.status();
            let body = to_bytes(response.into_body(), usize::MAX).await.expect("读取错误响应体");
            let body: Value = serde_json::from_slice(&body).expect("错误响应是 JSON");
            assert_eq!(body["code"], "invalid_query", "{query}");
            Err(status)
        }
    }
}

/// 两个扩展参数各自独立；未知取值、空值、重复出现或未登记的键都为 400 invalid_query。
#[tokio::test]
async fn runtime_projection_accepts_only_registered_includes() {
    assert_eq!(parse("").await, Ok(DEFAULT_PROJECTION));
    assert_eq!(
        parse("?include=fulfillment_collection_overdue_age_seconds").await,
        Ok(THRESHOLD_PROJECTION)
    );
    assert_eq!(
        parse(
            "?include_equipment_taxonomy=true&include=fulfillment_collection_overdue_age_seconds"
        )
        .await,
        Ok(RuntimeProjection {
            equipment_taxonomy: true,
            collection_overdue_threshold: true,
            worker_restart_state: false
        })
    );
    for query in [
        "?include=",
        "?include=collection_wait",
        "?include=FULFILLMENT_COLLECTION_OVERDUE_AGE_SECONDS",
        "?include=fulfillment_collection_overdue_age_seconds&include=fulfillment_collection_overdue_age_seconds",
        "?include_equipment_taxonomy=false",
        "?fields=summary",
    ] {
        assert_eq!(parse(query).await, Err(StatusCode::BAD_REQUEST), "{query}");
    }
}

const WORKER_FILE_HINT: &str =
    "修改告警、邮件世界、收件日程或排期世界前，须在 Admin 配置 worker_config_file 并重启";
const UNREADABLE_WORKER_FILE_HINT: &str =
    "无法加载 Worker 部署配置，请检查 Admin 的 worker_config_file 指向的文件是否可读";
const CHANGED_WORKER_FILE_HINT: &str = "Worker 部署配置已变更，请确认文件有效并重启 Admin 后再保存";

struct RuntimeWithWorkerError {
    current: AdminRuntimeDocument,
    worker_error: &'static str,
}

impl AdminRuntimeConfigPort for RuntimeWithWorkerError {
    fn current(&self) -> ApplicationFuture<'_, AdminRuntimeSnapshot> {
        Box::pin(async {
            Ok(AdminRuntimeSnapshot {
                fingerprint: self.current.fingerprint(),
                document: self.current.clone(),
                restart_required: false,
            })
        })
    }

    fn validate(
        &self,
        document: AdminRuntimeDocument,
    ) -> ApplicationFuture<'_, AdminRuntimeSnapshot> {
        Box::pin(async move {
            let document = document.resolve_update(&self.current);
            // 覆盖不变时无需部署基值；模拟文件适配器接收落成候选的检查边界。
            if document.operations.as_ref().map(|operations| &operations.alerts)
                != self.current.operations.as_ref().map(|operations| &operations.alerts)
            {
                return Err(
                    AdminRuntimeConfigError::InvalidDocument(self.worker_error.to_owned()).into()
                );
            }
            Ok(AdminRuntimeSnapshot {
                fingerprint: document.fingerprint(),
                document,
                restart_required: false,
            })
        })
    }

    fn update(
        &self,
        command: AdminRuntimeUpdateCommand,
    ) -> ApplicationFuture<'_, AdminRuntimeSnapshot> {
        Box::pin(async move {
            assert_eq!(command.expected_fingerprint, self.current.fingerprint());
            self.validate(command.document).await
        })
    }
}

async fn json_response(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let body = to_bytes(response.into_body(), 96 * 1024).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn legacy_threshold_request_has_the_same_preview_and_save_result() {
    let current = document(json!({"operations": {"alerts": {
        "managed": true,
        "fulfillment_collection_overdue_age_seconds": 86_400
    }}}));
    let fingerprint = current.fingerprint();
    let port: Arc<dyn AdminRuntimeConfigPort> =
        Arc::new(RuntimeWithWorkerError { current, worker_error: WORKER_FILE_HINT });
    let address = ConnectInfo("127.0.0.1:1234".parse().unwrap());
    let candidate =
        json!({"operations": {"alerts": {"managed": true}}, "allow_manual_early_open": true});
    let save = update(
        state_with_runtime(Some(port.clone())), address, json_headers(),
        "/api/v1/admin/config".parse().unwrap(),
        Body::from(json!({"expected_fingerprint": fingerprint, "command_id": VALID_UUID, "document": candidate}).to_string()),
    ).await.into_response();
    let (status, save) = json_response(save).await;
    assert_eq!(status, StatusCode::OK);

    for query in ["", "?include=fulfillment_collection_overdue_age_seconds"] {
        let preview = validate(
            state_with_runtime(Some(port.clone())),
            address,
            json_headers(),
            format!("/api/v1/admin/config:validate{query}").parse().unwrap(),
            Body::from(json!({"document": candidate}).to_string()),
        )
        .await
        .into_response();
        let (status, preview) = json_response(preview).await;
        assert_eq!(status, StatusCode::OK, "{query}");
        assert_eq!(preview["data"]["fingerprint"], save["data"]["fingerprint"], "{query}");
        let alerts = &preview["data"]["document"]["operations"]["alerts"];
        if query.is_empty() {
            assert!(
                !alerts
                    .as_object()
                    .unwrap()
                    .contains_key("fulfillment_collection_overdue_age_seconds")
            );
        } else {
            assert_eq!(alerts["fulfillment_collection_overdue_age_seconds"], 86_400);
        }
    }
}

#[tokio::test]
async fn invalid_runtime_response_exposes_only_fixed_worker_file_hints() {
    let address = ConnectInfo("127.0.0.1:1234".parse().unwrap());
    let candidate = json!({"operations":{"alerts":{"managed":true}}});
    for hint in [WORKER_FILE_HINT, UNREADABLE_WORKER_FILE_HINT, CHANGED_WORKER_FILE_HINT] {
        let current = AdminRuntimeDocument::default();
        let fingerprint = current.fingerprint();
        let state = state_with_runtime(Some(Arc::new(RuntimeWithWorkerError {
            current,
            worker_error: hint,
        })));
        let preview = validate(
            state.clone(),
            address,
            json_headers(),
            "/api/v1/admin/config:validate".parse().unwrap(),
            Body::from(json!({"document": candidate}).to_string()),
        )
        .await
        .into_response();
        let save = update(
            state,
            address,
            json_headers(),
            "/api/v1/admin/config".parse().unwrap(),
            Body::from(
                json!({
                    "expected_fingerprint": fingerprint,
                    "command_id": VALID_UUID,
                    "document": candidate,
                })
                .to_string(),
            ),
        )
        .await
        .into_response();
        for response in [preview, save] {
            let (status, body) = json_response(response).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["code"], "invalid_runtime_config");
            assert_eq!(body["message"], hint);
        }

        let reason = format!("{hint} /fixture/private.toml");
        let response = map_error(AdminRuntimeConfigError::InvalidDocument(reason).into());
        let (status, body) = json_response(response).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["code"], "invalid_runtime_config");
        assert_eq!(body["message"], "runtime 配置文档无效");
    }
}

/// 完整 GET 响应与浏览器解码器共用夹具。改动投影时，三份夹具和两端测试须一起更新。
#[tokio::test]
async fn runtime_config_get_matches_browser_fixtures() {
    let uri: Uri = "/api/v1/admin/config?include_equipment_taxonomy=true&include=fulfillment_collection_overdue_age_seconds"
        .parse()
        .unwrap();
    let long_prefix = format!("/{}/", "装".repeat(200));
    let long_endpoint = format!("https://example.invalid/{}/v1/traces", "a".repeat(2100));
    for (name, input, fixture) in [
        (
            "default",
            json!({}),
            include_str!(
                "../../../../auction-contracts/tests/fixtures/admin/runtime-config-default.json"
            ),
        ),
        (
            "long-values",
            json!({
                "equipment_source": {"allowed_path_prefixes": [long_prefix]},
                "tracing": {"enabled": true, "sample_ratio_ppm": 1, "endpoint": long_endpoint},
            }),
            include_str!(
                "../../../../auction-contracts/tests/fixtures/admin/runtime-config-long-values.json"
            ),
        ),
        (
            "disabled-origins",
            json!({
                "security": {
                    "allowed_origins_enabled": false,
                    "allowed_origins": ["", " https://example.invalid ", ""],
                },
            }),
            include_str!(
                "../../../../auction-contracts/tests/fixtures/admin/runtime-config-disabled-origins.json"
            ),
        ),
    ] {
        // 固定文档由端口计算真实文件指纹，比较保留指纹和全部响应字段。
        let state = state_with_runtime(Some(Arc::new(RuntimeWithWorkerError {
            current: document(input),
            worker_error: WORKER_FILE_HINT,
        })));
        let response = get(state, headers(), uri.clone()).await.into_response();
        let (status, actual) = json_response(response).await;
        assert_eq!(status, StatusCode::OK, "{name}");
        let expected: Value = serde_json::from_str(fixture).unwrap();
        assert_eq!(actual, expected, "{name}");
    }
}

/// 全量 taxonomy 只留 `admin/config-validate` 一份样本；“只请求 taxonomy”的响应等于
/// 不带扩展的样本加上该子树。
fn with_taxonomy(name: &str) -> Value {
    let mut expected = wire_fixture(name);
    expected["data"]["equipment_taxonomy"] =
        wire_fixture("admin/config-validate")["data"]["equipment_taxonomy"].clone();
    expected
}

#[tokio::test]
async fn runtime_config_read_contract_fixtures() {
    for (expected, path) in [
        (wire_fixture("admin/runtime-config-unextended"), "/api/v1/admin/config"),
        (
            with_taxonomy("admin/runtime-config-unextended"),
            "/api/v1/admin/config?include_equipment_taxonomy=true",
        ),
        (
            wire_fixture("admin/runtime-config-collection-threshold"),
            "/api/v1/admin/config?include=fulfillment_collection_overdue_age_seconds",
        ),
    ] {
        let state = state_with_runtime(Some(Arc::new(RuntimeWithWorkerError {
            current: document(json!({})),
            worker_error: WORKER_FILE_HINT,
        })));
        let response = get(state, headers(), path.parse().unwrap()).await.into_response();
        let (status, actual) = json_response(response).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(actual, expected, "{path}");
    }
}

struct RuntimeWithRestartState {
    runtime: RuntimeWithWorkerError,
    state: WorkerRestartState,
    reads: AtomicUsize,
}

impl AdminRuntimeConfigPort for RuntimeWithRestartState {
    fn current(&self) -> ApplicationFuture<'_, AdminRuntimeSnapshot> {
        self.runtime.current()
    }

    fn current_with_worker_restart_state(
        &self,
    ) -> ApplicationFuture<'_, (AdminRuntimeSnapshot, WorkerRestartState)> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Ok((self.runtime.current().await?, self.state)) })
    }

    fn validate(
        &self,
        document: AdminRuntimeDocument,
    ) -> ApplicationFuture<'_, AdminRuntimeSnapshot> {
        self.runtime.validate(document)
    }

    fn update(
        &self,
        command: AdminRuntimeUpdateCommand,
    ) -> ApplicationFuture<'_, AdminRuntimeSnapshot> {
        self.runtime.update(command)
    }
}

#[tokio::test]
async fn worker_restart_state_is_an_opt_in_no_store_get_projection() {
    let address = ConnectInfo("127.0.0.1:20123".parse().unwrap());
    let request = |query: &str| format!("/api/v1/admin/config{query}").parse().unwrap();
    let fixture: Value = wire_fixture("admin/runtime-config-worker-restart-state");

    for (restart_state, wire) in [
        (WorkerRestartState::Unknown, "unknown"),
        (WorkerRestartState::Consistent, "consistent"),
        (WorkerRestartState::RestartRequired, "restart_required"),
    ] {
        let port = Arc::new(RuntimeWithRestartState {
            runtime: RuntimeWithWorkerError {
                current: AdminRuntimeDocument::default(),
                worker_error: WORKER_FILE_HINT,
            },
            state: restart_state,
            reads: AtomicUsize::new(0),
        });
        let state = state_with_runtime(Some(port.clone()));
        let baseline = get(state.clone(), headers(), request("")).await.into_response();
        assert_eq!(baseline.headers()["cache-control"], "no-store");
        assert_eq!(port.reads.load(Ordering::Relaxed), 0, "普通 GET 不读 Worker 摘要");
        let (status, baseline) = json_response(baseline).await;
        assert_eq!(status, StatusCode::OK);

        let response = get(state, headers(), request("?include_worker_restart_state=true"))
            .await
            .into_response();
        assert_eq!(response.headers()["cache-control"], "no-store");
        let (status, mut actual) = json_response(response).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(port.reads.load(Ordering::Relaxed), 1, "扩展 GET 读取一次 Worker 状态");
        let mut expected = fixture.clone();
        if restart_state != WorkerRestartState::Unknown {
            expected["data"]["worker_restart_state"] = json!(wire);
        }
        assert_eq!(actual, expected);
        assert_eq!(
            actual["data"].as_object_mut().unwrap().remove("worker_restart_state"),
            Some(json!(wire)),
        );
        assert_eq!(actual, baseline);
    }

    let state = state_with_runtime(Some(Arc::new(RuntimeWithWorkerError {
        current: AdminRuntimeDocument::default(),
        worker_error: WORKER_FILE_HINT,
    })));
    for query in [
        "?include_worker_restart_state=false",
        "?include_worker_restart_state=true&include_worker_restart_state=true",
    ] {
        let (status, body) =
            json_response(get(state.clone(), headers(), request(query)).await.into_response())
                .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["code"], "invalid_query");
    }
    let response = validate(
        state,
        address,
        json_headers(),
        "/api/v1/admin/config:validate?include_worker_restart_state=true".parse().unwrap(),
        Body::from(r#"{"document":{}}"#),
    )
    .await
    .into_response();
    let (status, body) = json_response(response).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "invalid_query");
}

#[tokio::test]
async fn runtime_config_validate_contract_fixtures() {
    let address = ConnectInfo("127.0.0.1:1234".parse().unwrap());
    let state = state_with_runtime(Some(Arc::new(RuntimeWithWorkerError {
        current: AdminRuntimeDocument::default(),
        worker_error: WORKER_FILE_HINT,
    })));
    for (expected, query) in [
        (wire_fixture("admin/config-validate-default"), ""),
        (with_taxonomy("admin/config-validate-default"), "?include_equipment_taxonomy=true"),
        (
            wire_fixture("admin/config-validate-collection-threshold"),
            "?include=fulfillment_collection_overdue_age_seconds",
        ),
        (
            wire_fixture("admin/config-validate"),
            "?include_equipment_taxonomy=true&include=fulfillment_collection_overdue_age_seconds",
        ),
    ] {
        let response = validate(
            state.clone(),
            address,
            json_headers(),
            format!("/api/v1/admin/config:validate{query}").parse().unwrap(),
            Body::from(r#"{"document":{"allow_manual_early_open":true}}"#),
        )
        .await
        .into_response();
        assert_eq!(response_json(StatusCode::OK, response).await, expected, "{query}");
    }
    let response = validate(
        state, address, json_headers(),
        "/api/v1/admin/config:validate?include_equipment_taxonomy=true&include=fulfillment_collection_overdue_age_seconds".parse().unwrap(),
        Body::from(r#"{"document":{"operations":{"alerts":{"managed":true}}}}"#),
    ).await.into_response();
    assert_http("admin/config-validate-invalid", StatusCode::BAD_REQUEST, response).await;
}
