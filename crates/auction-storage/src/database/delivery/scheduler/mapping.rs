//! delivery 证明、请求摘要和错误映射。

use auction_application::core::RequestHash;

pub(super) fn request_hash(
    value: Vec<u8>,
) -> Result<RequestHash, auction_application::core::RepositoryError> {
    let bytes: [u8; 32] =
        value.try_into().map_err(|_| repository_error("delivery request digest 长度无效"))?;
    if bytes == [0; 32] {
        return Err(repository_error("delivery request digest 不能为零"));
    }
    Ok(RequestHash::new(bytes))
}

/// 按字符数截断。截断点落在空白后时一并去掉尾随空白：落库列要求文本等于其 `btrim`。
pub(super) fn bounded_text(value: String, max_chars: usize) -> String {
    match value.char_indices().nth(max_chars) {
        Some((end, _)) => value[..end].trim_end().to_owned(),
        None => value,
    }
}

pub(super) use crate::database::repository_error;

pub(super) fn map_storage_error(error: sqlx::Error) -> auction_application::core::RepositoryError {
    crate::database::storage_failure(&error, "delivery 记录不存在", "delivery 数据库操作失败")
}
