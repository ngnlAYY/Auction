//! Public/Admin HTTP state 的表面级装配。
//! 两个 state 容器分别由 Public 与 Admin 子模块拥有，本模块统一导出。

use auction_application::runtime_switches::RuntimeSwitches;
use auction_observability::ProcessMetrics;

use crate::middleware::HttpBoundary;

#[macro_use]
mod port_macros;

mod admin;
mod public;

pub use admin::{AdminApiState, AdminPorts};
pub use public::{PublicApiState, PublicPorts};

pub(super) fn http_boundary(
    boundary: HttpBoundary,
    metrics: Option<&ProcessMetrics>,
    runtime_switch_snapshot: Option<&RuntimeSwitches>,
) -> HttpBoundary {
    let boundary = match metrics {
        Some(metrics) => boundary.with_metrics(metrics.http()),
        None => boundary,
    };
    match runtime_switch_snapshot {
        Some(switches) => boundary.with_runtime_switches(switches.clone()),
        None => boundary,
    }
}
