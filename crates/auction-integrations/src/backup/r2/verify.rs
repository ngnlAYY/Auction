//! HEAD 后顺序分段回读全部字节；每段独立受请求超时约束，完成记录读取有明确上限。

use std::future::poll_fn;

use auction_application::core::lower_hex;
use object_store::{ObjectStore, ObjectStoreExt, path::Path};
use sha2::{Digest, Sha256};

use super::{BackupObject, BackupObjectStatus, BackupStoreError, R2BackupStore};

const RECORD_LIMIT: usize = 1024 * 1024;
/// 单次列举的完成记录上限；超出说明前缀配置错误或子树被灌入，
/// 继续累积只会把异常放大成无界内存。
const MAX_COMPLETION_RECORDS: usize = 4096;
const VERIFY_RANGE_BYTES: u64 = 64 * 1024 * 1024;

impl R2BackupStore {
    /// 对象不存在返回 None；以不超过 64 MiB 的区间顺序回读，长度和完整摘要任一不符都冲突。
    pub async fn verify_existing(
        &self,
        key: &str,
        bytes: u64,
        sha256: &str,
    ) -> Result<Option<BackupObject>, BackupStoreError> {
        let path = Path::parse(key)?;
        let metadata = match self.store.head(&path).await {
            Ok(metadata) => metadata,
            Err(object_store::Error::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(BackupStoreError::from_store(error)),
        };
        if metadata.size != bytes {
            return Err(BackupStoreError::Conflict);
        }
        let mut digest = Sha256::new();
        let mut length = 0_u64;
        while length < bytes {
            let end = length.saturating_add(VERIFY_RANGE_BYTES).min(bytes);
            let chunk = match self.store.get_range(&path, length..end).await {
                Ok(chunk) => chunk,
                Err(object_store::Error::NotFound { .. }) => return Ok(None),
                Err(error) => return Err(BackupStoreError::from_store(error)),
            };
            if chunk.len() as u64 != end - length {
                return Err(BackupStoreError::Conflict);
            }
            length = length.checked_add(chunk.len() as u64).ok_or(BackupStoreError::Conflict)?;
            digest.update(&chunk);
        }
        // 十六进制摘要大小写只是书写差异；否则同一对象的既有副本会让重试永久失败。
        if length != bytes || !lower_hex(&digest.finalize()).eq_ignore_ascii_case(sha256) {
            return Err(BackupStoreError::Conflict);
        }
        Ok(Some(BackupObject {
            key: key.to_owned(),
            bytes,
            sha256: sha256.to_owned(),
            status: BackupObjectStatus::AlreadyPresent,
        }))
    }

    /// 有界读取无秘密的完成记录；不向调用方返回远端错误正文。
    pub async fn read_record(&self, key: &str) -> Result<Vec<u8>, BackupStoreError> {
        let path = Path::parse(key)?;
        let result = self.store.get(&path).await.map_err(|error| match error {
            object_store::Error::NotFound { .. } => BackupStoreError::RemoteRecord,
            error => BackupStoreError::from_store(error),
        })?;
        let declared_size = result.meta.size;
        if declared_size > RECORD_LIMIT as u64 {
            return Err(BackupStoreError::RemoteRecord);
        }
        let mut stream = result.into_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = poll_fn(|context| stream.as_mut().poll_next(context)).await {
            let chunk = chunk.map_err(BackupStoreError::from_store)?;
            if bytes.len().saturating_add(chunk.len()) > RECORD_LIMIT {
                return Err(BackupStoreError::RemoteRecord);
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.len() as u64 != declared_size {
            return Err(BackupStoreError::RemoteRecord);
        }
        Ok(bytes)
    }

    /// 枚举某月全部完成记录名称；调用方施加整次预算，并校验格式和引用的全部对象。
    pub async fn completion_records(&self, prefix: &str) -> Result<Vec<String>, BackupStoreError> {
        let path = Path::parse(prefix)?;
        // 列表路径已规范化（丢弃重复/尾随分隔符）；过滤也必须用同一形式，
        // 否则 `a/b/`、`a//b` 这类输入会静默返回空集合并伪造“本月无记录”。
        let prefix_key = format!("{}/", path.as_ref());
        let mut stream = self.store.list(Some(&path));
        let mut records = Vec::new();
        while let Some(metadata) = poll_fn(|context| stream.as_mut().poll_next(context)).await {
            let metadata = metadata.map_err(BackupStoreError::from_store)?;
            let key = metadata.location.as_ref();
            if key.starts_with(&prefix_key) && key.ends_with("/completed.json") {
                // 子树异常膨胀时失败关闭，而不是无界累积后再等调用方预算。
                if records.len() >= MAX_COMPLETION_RECORDS {
                    return Err(BackupStoreError::RemoteRecord);
                }
                records.push(key.to_owned());
            }
        }
        records.sort();
        Ok(records)
    }
}
