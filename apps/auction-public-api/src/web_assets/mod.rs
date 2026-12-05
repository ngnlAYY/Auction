//! Public 部署制品独占的浏览器静态资源类型；显式 `web-embed` 的构建内嵌 Solid 产物，
//! 缺失产物由 HTTP 路由返回 503。
//! API-only 构建使用固定缺失目录，避免机器残留的 Web 产物被烘入二进制。
//! 配置了 `[web].mount_root` 时，页面改由启动时加载并核对过的静态挂载提供。

use auction_config::AppConfig;
use auction_http::{SurfacePages, WebMountError, WebScriptPolicy};
use rust_embed::Embed;

/// `mise run web-build` 生成并复制到稳定目录的 Public 产物。
#[cfg(feature = "web-embed")]
#[derive(Embed)]
#[folder = "../../target/web/public/public"]
#[allow_missing = true]
pub(crate) struct PublicWebAssets;

/// API-only 制品使用的确定性空资源集合。
#[cfg(not(feature = "web-embed"))]
#[derive(Embed)]
#[folder = "../../target/dist/api-only-assets/public"]
#[allow_missing = true]
pub(crate) struct PublicWebAssets;

/// 按 `[web].mount_root` 构造 Public 页面：未配置时纯内嵌，响应与未支持挂载的程序逐字节一致；
/// 配置时读取并完整核对 `<mount_root>/public`，任何不一致返回错误，调用方据此终止启动。
/// 页面只有 Solid 产物，内嵌与 API-only 构建都取 Solid 策略，不放开 eval。
pub(crate) fn surface_pages(config: &AppConfig) -> Result<SurfacePages, WebMountError> {
    match config.web.mount_root() {
        None => Ok(SurfacePages::embedded::<PublicWebAssets>(WebScriptPolicy::Solid)),
        Some(root) => {
            SurfacePages::with_public_mount::<PublicWebAssets>(WebScriptPolicy::Solid, root)
        }
    }
}

#[cfg(test)]
mod tests {
    /// 只提供 API 的构建只能看到固定的空目录。
    #[cfg(not(feature = "web-embed"))]
    #[test]
    fn api_only_build_embeds_no_surface_assets() {
        assert_eq!(super::PublicWebAssets::iter().count(), 0);
    }
}
