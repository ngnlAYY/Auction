//! Admin 凭据值对象的稳定出口。

mod error;
mod health;
mod limits;
mod model;
mod runtime;
mod secret;

// 稳定出口逐项列出：子模块新增内部 helper 时不会自动成为公开 API。
pub use error::AdminCredentialError;
pub use health::{AdminCredentialHealthScope, AdminCredentialHealthSnapshot};
pub use limits::{
    MAX_ADMIN_CREDENTIAL_OFFSET, MAX_ADMIN_CREDENTIAL_PAGE_SIZE, MAX_ADMIN_CREDENTIAL_SECRET_BYTES,
};
pub use model::{
    AdminCredential, AdminCredentialKind, AdminCredentialListRequest, AdminCredentialPage,
    AdminCredentialStatus, AdminCredentialWorld,
};
pub use runtime::AdminCredentialRuntimeRecord;
pub use secret::{AdminCredentialEnvelope, AdminCredentialSecret};
