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
///
/// 尽力而为：stderr 不可写（终端断开后写已挂断的 pty 返回 EIO）时丢弃提示，不 panic。
/// `eprintln!` 遇到非 EBADF 的写错误会 panic，会让停机窗口内的 deploy / rollback 在写出
/// 回执前沿 unwind 退出；进度只给人看，机器可读结果与回执不经它。
pub(crate) fn progress(message: impl std::fmt::Display) {
    write_best_effort(&mut std::io::stderr().lock(), format_args!("[auction-cli] {message}"));
}

/// 报告命令的最终错误；与 [`progress`] 一样不因 stderr 不可写而 panic，退出码照常返回。
pub(crate) fn report_error(message: impl std::fmt::Display) {
    write_best_effort(&mut std::io::stderr().lock(), format_args!("auction-cli: {message}"));
}

/// 写一行并忽略写入失败。
fn write_best_effort(writer: &mut impl Write, line: std::fmt::Arguments<'_>) {
    // 与 auction-observability 的 panic hook 同一写法：诊断输出失败不得升级为第二次故障。
    let _ = writeln!(writer, "{line}");
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind, Write};

    use super::write_best_effort;

    /// 恒失败的写入器，模拟已挂断的终端（写 pty 返回 EIO）。
    struct BrokenTerminal;

    impl Write for BrokenTerminal {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(Error::from(ErrorKind::Other))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(Error::from(ErrorKind::Other))
        }
    }

    #[test]
    fn progress_write_failure_does_not_panic() {
        write_best_effort(&mut BrokenTerminal, format_args!("[auction-cli] 停机中"));
    }
}
