//! Admin 登录外壳 readiness HTTP 客户端。
//! 静态 Status 路由不发请求；登录外壳继续读取 `/health/ready`。其 503 是合法的未就绪结果，
//! 不能当成网络解析错误。

use serde::Deserialize;

use super::{invalid_response_error, send_get};

/// 固定探针契约的正文上限；超限与畸形正文一样不能读入浏览器。
const MAX_READINESS_BODY_BYTES: usize = 64 * 1024;

/// 单个健康探针在管理端的有限状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdminHealthProbeState {
    Healthy,
    NotReady,
    Unavailable,
}

/// 管理端全局 readiness 状态，对齐旧版登录壳层的可访问性提示。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdminReadinessState {
    Checking,
    Ready,
    Degraded,
}

/// 读取管理端全局 readiness；网络错误交给页面映射为 degraded，不向浏览器暴露下游细节。
pub(crate) async fn fetch_admin_readiness() -> Result<bool, String> {
    match fetch_ready().await? {
        AdminHealthProbeState::Healthy => Ok(true),
        AdminHealthProbeState::NotReady | AdminHealthProbeState::Unavailable => Ok(false),
    }
}

async fn fetch_ready() -> Result<AdminHealthProbeState, String> {
    let response = send_get("/health/ready").await?;
    let http_ok = response.ok();
    let body = match response.text_bounded(MAX_READINESS_BODY_BYTES).await {
        Ok(body) => body,
        // 非 2xx 已由状态码证明未就绪；超限正文同样不能当成解析故障。
        Err(_error) if !http_ok => return Ok(AdminHealthProbeState::NotReady),
        Err(error) => return Err(invalid_response_error(error)),
    };
    decode_readiness(&body, http_ok)
}

// readiness 是固定探针契约，两级对象都使用闭集字段。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadinessResponse {
    #[serde(rename = "code")]
    _code: String,
    #[serde(rename = "message")]
    _message: String,
    data: ReadinessData,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadinessData {
    ready: bool,
}

fn decode_readiness(body: &str, http_ok: bool) -> Result<AdminHealthProbeState, String> {
    let payload: ReadinessResponse = match serde_json::from_str(body) {
        Ok(payload) => payload,
        // 非 2xx 已由 HTTP 状态证明未就绪；代理/网关的 HTML 错误页不能当成解析故障。
        Err(_error) if !http_ok => return Ok(AdminHealthProbeState::NotReady),
        Err(error) => return Err(invalid_response_error(error)),
    };
    Ok(match (http_ok, payload.data.ready) {
        (true, true) => AdminHealthProbeState::Healthy,
        (false, false) => AdminHealthProbeState::NotReady,
        _ => AdminHealthProbeState::Unavailable,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{AdminHealthProbeState, decode_readiness};
    use crate::api::contract_fixtures::admin_fixture;

    #[test]
    fn admin_readiness_contract_fixtures() {
        for (body, http_ok, expected) in [
            (admin_fixture!("readiness"), true, AdminHealthProbeState::Healthy),
            (admin_fixture!("readiness-unavailable"), false, AdminHealthProbeState::NotReady),
        ] {
            assert_eq!(decode_readiness(body, http_ok).expect("就绪样本"), expected);

            let mut invalid: Value = serde_json::from_str(body).expect("就绪样本");
            invalid["data"].as_object_mut().unwrap().remove("ready").expect("就绪布尔值");
            // 非 2xx 时 HTTP 状态已足以判定未就绪，畸形正文（如网关 HTML）不再是解析错误。
            if http_ok {
                assert!(decode_readiness(&invalid.to_string(), http_ok).is_err());
            } else {
                assert_eq!(
                    decode_readiness(&invalid.to_string(), http_ok),
                    Ok(AdminHealthProbeState::NotReady)
                );
            }
        }
    }

    #[test]
    fn readiness_rejects_unknown_fields() {
        for (body, http_ok) in
            [(admin_fixture!("readiness"), true), (admin_fixture!("readiness-unavailable"), false)]
        {
            for path in ["", "/data"] {
                let mut invalid: Value = serde_json::from_str(body).expect("就绪样本");
                invalid
                    .pointer_mut(path)
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert("extra".to_owned(), json!(true));
                // 只有 2xx 才要求探针正文符合闭集；503 由状态码直接判定未就绪。
                if http_ok {
                    assert!(decode_readiness(&invalid.to_string(), http_ok).is_err());
                } else {
                    assert_eq!(
                        decode_readiness(&invalid.to_string(), http_ok),
                        Ok(AdminHealthProbeState::NotReady)
                    );
                }
            }
        }
    }
}
