//! SHA-256 摘要与十六进制判定：备份、部署、回执与运维证据共用的唯一实现。

use std::fs::File;
use std::io::{Read, SeekFrom};
use std::path::Path;

use anyhow::Context;
use auction_application::core::lower_hex;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::support::files;

/// 流式读取的缓冲区大小。
const BUFFER_BYTES: usize = 256 * 1024;

/// 字节串的小写十六进制 SHA-256。
pub(crate) fn sha256_bytes(bytes: &[u8]) -> String {
    lower_hex(&Sha256::digest(bytes))
}

/// 读到 EOF 为止，返回摘要与实际读取的字节数；字节数与摘要来自同一次读取。
pub(crate) fn sha256_reader(mut reader: impl Read) -> std::io::Result<(String, u64)> {
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; BUFFER_BYTES];
    let mut total = 0_u64;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
        total += read as u64;
    }
    Ok((lower_hex(&digest.finalize()), total))
}

/// 打开路径并计算摘要与字节数；跟随符号链接（`/proc/<pid>/exe` 依赖这一点），文件类型由
/// 调用方先行核对。
pub(crate) fn sha256_path(path: &Path) -> anyhow::Result<(String, u64)> {
    let file = File::open(path).with_context(|| format!("打开文件失败：{}", path.display()))?;
    sha256_reader(file).with_context(|| format!("读取文件失败：{}", path.display()))
}

/// 异步流式计算普通文件摘要；拒绝符号链接与特殊文件。
pub(crate) async fn sha256_file(path: &Path) -> anyhow::Result<String> {
    sha256_open_file(files::open_regular(path)?)
        .await
        .map(|(digest, _)| digest)
        .with_context(|| format!("读取文件失败：{}", path.display()))
}

/// 异步流式计算已打开普通文件的摘要与字节数；不重解析路径，摘要与调用方核对的身份来自
/// 同一个描述符，避免目录项在两次打开之间被替换。
pub(crate) async fn sha256_open_file(file: File) -> anyhow::Result<(String, u64)> {
    let mut file = tokio::fs::File::from_std(file);
    // 调用方（如 `backup create`）此前可能经 `try_clone()` 把同一个内核打开文件描述读到 EOF；
    // 必须先将偏移归零再计摘要，否则会读取 0 字节导致大小校验误判。
    file.seek(SeekFrom::Start(0)).await.context("定位待摘要文件开头失败")?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; BUFFER_BYTES];
    let mut total = 0_u64;
    loop {
        let count = file.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
        total += count as u64;
    }
    Ok((lower_hex(&digest.finalize()), total))
}

/// 恰好 `length` 位的小写十六进制（`0-9a-f`）；大写与其他字符一律拒绝。
pub(crate) fn is_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{is_lower_hex, sha256_bytes, sha256_reader};

    const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn digests_agree_and_count_bytes() {
        assert_eq!(sha256_bytes(b""), EMPTY_SHA256);
        let (digest, bytes) = sha256_reader(Cursor::new(b"auction".to_vec())).expect("读取");
        assert_eq!(digest, sha256_bytes(b"auction"));
        assert_eq!(bytes, 7);
        // 跨越缓冲区边界的输入与一次性摘要一致。
        let large = vec![7_u8; super::BUFFER_BYTES * 2 + 3];
        let (digest, bytes) = sha256_reader(Cursor::new(large.clone())).expect("读取");
        assert_eq!(digest, sha256_bytes(&large));
        assert_eq!(bytes, large.len() as u64);
    }

    #[test]
    fn lower_hex_requires_exact_length_and_lowercase() {
        assert!(is_lower_hex(EMPTY_SHA256, 64));
        assert!(is_lower_hex(&"0".repeat(40), 40));
        assert!(!is_lower_hex(&EMPTY_SHA256.to_uppercase(), 64));
        assert!(!is_lower_hex(&EMPTY_SHA256[..63], 64));
        assert!(!is_lower_hex(&format!("{EMPTY_SHA256}0"), 64));
        assert!(!is_lower_hex(&"g".repeat(64), 64));
        assert!(!is_lower_hex("", 64));
        assert!(is_lower_hex("", 0));
    }

    #[tokio::test]
    async fn sha256_open_file_rewinds_shared_offset_after_eof_read() {
        use std::io::{Read as _, Seek};

        let dir =
            std::env::temp_dir().join(format!("auction-digest-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        let path = dir.join("payload.bin");
        let payload = b"auction-backup-payload".to_vec();
        std::fs::write(&path, &payload).expect("写入样本");

        let mut reader = std::fs::File::open(&path).expect("打开样本");
        let mut sink = Vec::new();
        reader.read_to_end(&mut sink).expect("先读至 EOF");
        assert_eq!(reader.stream_position().expect("位置"), payload.len() as u64);

        let cloned = reader.try_clone().expect("复制描述符");
        let (digest, total) = super::sha256_open_file(cloned).await.expect("摘要读取");
        assert_eq!(digest, sha256_bytes(&payload));
        assert_eq!(total, payload.len() as u64);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
