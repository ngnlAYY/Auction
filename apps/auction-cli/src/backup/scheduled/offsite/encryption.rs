//! 主机 age 进程的公钥加密；有界消费 stderr，密文封存后永不重新加密。

use std::path::Path;

use anyhow::Context;

use super::model::Cipher;
use crate::support::files::{FileIdentity, PrivateDirectory, is_not_found};
use crate::support::process;

/// 无记录而有已发布密文表示上次在封存后、checkpoint 前中断；认领原字节，不能重新加密。
pub(super) async fn seal(
    directory: &PrivateDirectory,
    input: &Path,
    plain_identity: FileIdentity,
    file_name: &str,
    recipient: &str,
    existing: Option<&Cipher>,
) -> anyhow::Result<Cipher> {
    if let Some(existing) = existing {
        validate(directory, existing).await?;
        if existing.file_name != file_name {
            anyhow::bail!("密文名称不一致");
        }
        return Ok(existing.clone());
    }
    match directory.open(file_name) {
        Ok(_) => return inspect(directory, file_name).await,
        Err(error) if is_not_found(&error) => {}
        Err(error) => return Err(error),
    }
    let temporary = format!("{file_name}.partial");
    discard_partial(directory, file_name)?;
    // main 在启动时设置的 umask 077 会由 age 继承；让 age 自行创建私有临时文件，
    // 不依赖其覆盖已存在输出文件的行为。封存前仍通过目录句柄检查 owner/权限/单链接。
    let input_file = crate::support::files::open_regular(input)?;
    if FileIdentity::of(&input_file.metadata()?) != plain_identity {
        anyhow::bail!("明文备份身份变化");
    }
    let output = directory.path.join(&temporary);
    let (status, captured) = process::age_encrypt(recipient, &output, input).await?;
    if !status.success() {
        // 失败残留只由本次调用创建；按目录句柄核对身份后清理，避免占用封存前的磁盘预算。
        if let Ok(file) = directory.open(&temporary)
            && let Ok(metadata) = file.metadata()
        {
            let _ = directory.remove(&temporary, FileIdentity::of(&metadata));
        }
        anyhow::bail!("age 加密失败：{}", process::describe(Ok(captured)));
    }
    let identity = FileIdentity::of(&directory.open(&temporary)?.metadata()?);
    if identity.bytes == 0
        || FileIdentity::of(&crate::support::files::open_regular(input)?.metadata()?)
            != plain_identity
    {
        anyhow::bail!("age 加密期间文件身份变化");
    }
    directory.publish_file(&temporary, file_name)?;
    inspect(directory, file_name).await
}

/// 丢弃中断遗留的 `<密文名>.partial`。不变量：未封存临时文件从未允许上传，持锁后可以丢弃它并重做，
/// 已封存文件绝不重做。
pub(super) fn discard_partial(directory: &PrivateDirectory, file_name: &str) -> anyhow::Result<()> {
    let temporary = format!("{file_name}.partial");
    match directory.open(&temporary) {
        Ok(file) => directory.remove(&temporary, FileIdentity::of(&file.metadata()?)),
        Err(error) if is_not_found(&error) => Ok(()),
        Err(error) => Err(error),
    }
}

pub(super) async fn validate(directory: &PrivateDirectory, cipher: &Cipher) -> anyhow::Result<()> {
    let actual = inspect(directory, &cipher.file_name).await?;
    if actual.identity != cipher.identity || actual.sha256 != cipher.sha256 {
        anyhow::bail!("暂存密文身份或摘要变化，禁止重加密");
    }
    Ok(())
}

async fn inspect(directory: &PrivateDirectory, name: &str) -> anyhow::Result<Cipher> {
    // 身份与摘要必须来自同一个已固定的描述符：按路径重开会重新解析祖先，目录项被替换时
    // identity 与 sha256 会描述两份不同的字节。
    let file = directory.open(name)?;
    let identity = FileIdentity::of(&file.metadata()?);
    let (sha256, hashed_bytes) =
        crate::support::digest::sha256_open_file(file).await.context("读取暂存密文摘要失败")?;
    if identity.bytes == 0 || hashed_bytes != identity.bytes {
        anyhow::bail!("密文读取期间变化");
    }
    Ok(Cipher { file_name: name.to_owned(), identity, sha256 })
}

#[cfg(test)]
mod tests {
    use super::discard_partial;
    use crate::support::files::PrivateDirectory;
    use crate::support::temp_root::TempRoot;

    // 中断残留必须在磁盘门禁前回收，否则同一密文按两份占用计算；已封存文件保留。
    #[test]
    fn interrupted_partial_is_discarded_and_sealed_cipher_kept() {
        let root = TempRoot::new("offsite-partial", 0o700);
        let directory = PrivateDirectory::prepare(root.path()).expect("暂存目录");
        directory.create_file("a.dump.age", 0o600).expect("已封存");
        directory.create_file("a.dump.age.partial", 0o600).expect("残留");
        discard_partial(&directory, "a.dump.age").expect("清理");
        assert!(!directory.contains("a.dump.age.partial").expect("查询"));
        assert!(directory.contains("a.dump.age").expect("查询"));
        discard_partial(&directory, "a.dump.age").expect("缺失视为已清理");
    }
}
