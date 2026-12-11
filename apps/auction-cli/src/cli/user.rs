//! 用户运维命令的参数定义；改名写入要求稳定命令 ID、操作者、版本栅栏与逐字确认。

use clap::Subcommand;
use uuid::Uuid;

#[derive(Debug, Subcommand)]
pub(crate) enum UserCommand {
    /// 只读预演改名：新名字是否空闲、对象未完结的结算义务与在途投递、领先的未结 lot 数。
    ///
    /// 只保证新名字在本库唯一，不证明它属于该用户；不写入任何数据。
    RenamePreview {
        /// 被改名用户的 UUID。
        #[arg(long)]
        user_id: Uuid,
        /// 新名字；username 与 game_player_id 同改为该值。
        #[arg(long)]
        new_name: String,
    },
    /// 改名（释放旧名，用于论坛显示名撞名后的人工处置）。
    ///
    /// 与 Admin 改名共用同一事务与改名历史，可在 Admin 改名历史页回滚；对象仍有未完结结算义务
    /// 或在途投递时拒绝。不合并用户、不迁移出价与结算、不补录被跳过的楼层。
    Rename {
        /// 被改名用户的 UUID。
        #[arg(long)]
        user_id: Uuid,
        /// 新名字；username 与 game_player_id 同改为该值。
        #[arg(long)]
        new_name: String,
        /// rename-preview 输出中的 state_version。
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        expected_state_version: i64,
        /// 稳定命令 UUID；重复提交只重放同一请求，同 ID 不同参数冲突。
        #[arg(long)]
        command_id: Uuid,
        /// 写入审计的操作者标识；落库为 `cli:<actor>`。
        #[arg(long)]
        actor: String,
        /// 逐字确认：`RENAME USER <用户UUID> TO <新名字>`。
        #[arg(long, value_name = "TEXT")]
        confirm: String,
    },
}
