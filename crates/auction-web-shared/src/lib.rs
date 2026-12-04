//! Public 与 Admin 共用的浏览器端基础能力。
//! 只放真正通用、无业务偏向的内容：设计变量与基础排版、语言与主题选择、无领域语义的展示组件、
//! 通用交互原语（弹窗外壳、两阶段确认命令状态机）、页面可见性感知等待、同源请求传输边界、
//! URL query 同步、wire 格式谓词与稳定错误码分类、浏览器本地存储的容错读写边界。
//! 面向公开竞价或管理命令的组件必须留在各自 surface crate，避免 Admin 专属代码进入
//! 公开端 WASM 产物。本 crate 不得依赖 `auction-storage`、`auction-config` 或任何凭据访问路径。

// 测试里的断言直接解包；该豁免只在测试构建生效，生产构建仍按 workspace lint 拒绝 unwrap/expect。
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod net;
mod platform;
mod ui;

// 三个分组模块在 crate 根仍以原名字导出，外部路径（`auction_web_shared::storage` 等）不变。
pub use net::{commands, errors, query, transport, wire};
pub use platform::{a11y, clipboard, clock, media, sidebar, storage, theme, timer, visibility};
pub use ui::{bootstrap, build_notice, components, format, i18n, validation};

pub use i18n::{
    LanguagePicker, LocaleCatalog, LocaleSession, LocaleSource, SUPPORTED_LOCALES, build_bundle,
    current_language, format_localized_time, use_locale_effects,
};
pub use sidebar::{load_sidebar_collapsed, save_sidebar_collapsed};
pub use theme::{ThemePicker, use_theme_effects};

pub use a11y::{use_dialog_focus_trap, use_route_focus};
pub use bootstrap::{
    BrowserErrorClass, build_id_is_valid, install_panic_hook, report_browser_error,
    use_app_boot_ready,
};
pub use build_notice::{StaleBuildBanner, observe_server_build_id, response_reports_current_build};
pub use clock::{use_conditional_second_tick, use_second_tick, use_second_ticker};
pub use commands::{ConfirmCommand, use_confirm_command};
pub use errors::{BaseErrorKind, base_api_error_message};
pub use query::{
    QueryState, QueryWriteMode, read_query_pairs, use_popstate_revision, use_query_state,
    write_query_pairs,
};
pub use transport::{
    BrowserLock, BrowserLockError, DEFAULT_REQUEST_TIMEOUT_MILLIS, TransportError, send_get,
    send_get_observed, send_request_observed, send_request_with_timeout,
};

pub use components::{
    AsyncState, AsyncStateKind, BaseStylesheet, Dialog, MarkdownBlocks, Pager, TableColumns, Time,
    TruncatedText, without_leading_title,
};
pub use format::{
    format_credit_amount, format_credit_amount_full, format_held_duration, format_ppm,
};
pub use validation::valid_uuid;
pub use visibility::{PageVisibility, sleep_while_visible};
