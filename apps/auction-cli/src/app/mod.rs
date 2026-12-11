//! 命令分派与稳定退出码；错误正文只包含已脱敏的上下文，调用方应依据退出码而非文本判断结果。

use anyhow::Context;
use clap::Parser;

use crate::cli::{Cli, Command, ConfigCommand};
use crate::config_dir::ConfigDir;

mod output;

use output::report_error;
pub(crate) use output::{print_json, progress};

/// 成功。
const EXIT_OK: u8 = 0;
/// 配置加载或部署预检失败（clap 参数错误同样以 2 退出）。
const EXIT_CONFIG: u8 = 2;
/// 数据库、迁移、备份、恢复或重建失败。
const EXIT_DATABASE: u8 = 3;
/// systemd 启停编排失败或角色未就绪。
const EXIT_SERVICE: u8 = 4;
/// 业务运维命令失败、被拒绝，或已提交但需要人工处理（如资金冻结）。
const EXIT_OPERATION: u8 = 5;

// 保留资金证据的单一闭集 target：safe_diagnostics 以显式 target "auction::diagnostics" 发出事件，
// 模块路径从不会成为 tracing target；普通 HTTP/SQL 日志继续关闭。
const LOG_FILTER: &str = "off,auction::panic=error,auction::diagnostics=warn";

/// 解析参数并执行命令；显式 `--help`/`--version` 由 clap 以 0 退出，非法参数以 2 退出。
pub(crate) async fn run() -> u8 {
    let cli = Cli::parse();
    let failure_code = failure_code(&cli.command);
    match dispatch(cli).await {
        Ok(()) => EXIT_OK,
        Err(error) => {
            match auction_process::task_error_kind(error.as_ref()) {
                Some(kind) => report_error(format_args!("task failed: {kind}")),
                None => report_error(format_args!("{error:#}")),
            }
            failure_code
        }
    }
}

/// 退出码按命令类别分配，不按底层错误类型二次分类。
fn failure_code(command: &Command) -> u8 {
    match command {
        Command::Config(_) => EXIT_CONFIG,
        Command::Service(_) | Command::Deploy(_) | Command::Rollback(_) => EXIT_SERVICE,
        Command::Db(_) | Command::Backup(_) | Command::Wal(_) => EXIT_DATABASE,
        Command::Alert(_)
        | Command::Switch(_)
        | Command::Web(_)
        | Command::Credential(_)
        | Command::Keys(_)
        | Command::Forum(_)
        | Command::Pm(_)
        | Command::Mail(_)
        | Command::Funds(_)
        | Command::Settlement(_)
        | Command::Recovery(_)
        | Command::Consignment(_)
        | Command::User(_) => EXIT_OPERATION,
    }
}

async fn dispatch(cli: Cli) -> anyhow::Result<()> {
    auction_observability::init_json_stderr(LOG_FILTER).context("初始化命令日志失败")?;
    auction_observability::install_safe_panic_hook();
    let config_dir = ConfigDir::new(&cli.config_dir)?;
    match cli.command {
        Command::Config(ConfigCommand::Show { role }) => {
            crate::config_dir::show(&config_dir, role.role())
        }
        Command::Config(ConfigCommand::Check { strict }) => {
            let deployment = crate::config_dir::check(&config_dir, strict)?;
            print_json(&deployment.report())
        }
        Command::Service(args) => crate::service::run(&config_dir, args).await,
        Command::Deploy(args) => crate::deploy::run(&config_dir, args).await,
        Command::Rollback(args) => crate::deploy::run_rollback(&config_dir, args).await,
        Command::Db(command) => crate::database::run(&config_dir, command).await,
        Command::Backup(command) => crate::backup::run(&config_dir, command).await,
        Command::Wal(command) => crate::backup::wal::run(&config_dir, command).await,
        Command::Alert(command) => crate::operations::alerts::run(&config_dir, command).await,
        Command::Switch(command) => crate::operations::switches::run(&config_dir, command).await,
        Command::Credential(command) => {
            crate::operations::credentials::run(&config_dir, command).await
        }
        Command::Keys(command) => crate::operations::keys::run(&config_dir, command).await,
        Command::Forum(command) => crate::operations::forum::run(&config_dir, command).await,
        Command::Pm(command) => crate::operations::watch_pm::run(&config_dir, command).await,
        Command::Mail(command) => crate::operations::mail::run(&config_dir, command).await,
        Command::Funds(command) => crate::operations::funds::run(&config_dir, command).await,
        Command::Settlement(command) => {
            crate::operations::settlement::run(&config_dir, command).await
        }
        Command::Recovery(command) => crate::operations::recovery::run(&config_dir, command).await,
        Command::Web(command) => crate::web::materialize::run(command).await,
        Command::Consignment(command) => {
            crate::operations::consignment::run(&config_dir, command).await
        }
        Command::User(command) => crate::operations::user::run(&config_dir, command).await,
    }
}
