//! stdout 只承载机器可读结果，stderr 承载进度；两者都不得包含连接串、Cookie 或密钥。

use std::io::Write;

use serde::Serialize;

/// 以单个 JSON 文档输出命令结果。
pub(crate) fn print_json<T: Serialize + ?Sized>(value: &T) -> anyhow::Result<()> {
    // 先完整序列化再一次性写出：stdout 是行缓冲，直接 to_writer_pretty 会把大报告拆成
    // 每行一次写系统调用；序列化中途失败也会把半截 JSON 留在管道上，违反“stdout 恰好
    // 一个机器可读文档、失败时非零退出”的契约。
    let mut document = serde_json::to_vec_pretty(value)?;
    document.push(b'\n');
    write_stdout(&document)
}

fn write_stdout(bytes: &[u8]) -> anyhow::Result<()> {
    let mut stdout = std::io::stdout().lock();
    match stdout.write_all(bytes).and_then(|()| stdout.flush()) {
        Ok(()) => Ok(()),
        // 下游提前关闭（如 `auction-cli ... | head -1`）时命令副作用已经完成；按成功收口，
        // 避免自动化把已提交的操作误判为失败并重试。
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// 输出一行人类可读进度。
pub(crate) fn progress(message: impl std::fmt::Display) {
    eprintln!("[auction-cli] {message}");
}
