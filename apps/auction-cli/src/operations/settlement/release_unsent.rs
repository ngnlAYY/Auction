//! 资金占用释放的 CLI 边界；只调用应用端口，不访问游戏、不重建准入规则。

use anyhow::Context;
use auction_application::delivery::{
    DeliveryUnsentReleasePort, UnsentReleaseCommand, UnsentReleasePreview,
};
use serde_json::json;
use uuid::Uuid;

use crate::app::print_json;
use crate::cli::ReleaseUnsentArgs;
use crate::config_dir::ConfigDir;
use crate::support::text;

pub(super) async fn run(config_dir: &ConfigDir, args: ReleaseUnsentArgs) -> anyhow::Result<()> {
    let delivery_id = text::command_id(args.delivery_id, "delivery_id")?;
    // 错误确认或不完整执行声明在连接前拒绝；写入时不得先用新预览阻断原命令重放。
    let command = execution_command(&args)?;
    super::super::with_worker_store(
        config_dir,
        auction_storage::DatabaseConnectionPurpose::CliOperations,
        async |_, store| {
            if let Some(command) = command {
                let result = store.release_unsent(command).await.context(
                    "资金占用释放未确认完成；结果未知时保留原 command-id 与全部参数重放核对",
                )?;
                print_json(&json!({
                    "outcome": if result.replayed { "replayed" } else { "committed" },
                    "result": result,
                }))
            } else {
                let preview = store
                    .preview_unsent_release(delivery_id)
                    .await
                    .context("读取资金占用释放预览失败")?;
                print_preview(&preview)
            }
        },
    )
    .await
}

fn execution_command(args: &ReleaseUnsentArgs) -> anyhow::Result<Option<UnsentReleaseCommand>> {
    if !args.execute {
        return Ok(None);
    }
    let version = args.expected_fencing_version.context("--expected-fencing-version 必填")?;
    if version <= 0 {
        anyhow::bail!("--expected-fencing-version 必须为正数");
    }
    let command = UnsentReleaseCommand {
        command_id: text::command_id(
            args.command_id.context("--command-id 必填")?,
            "--command-id",
        )?,
        delivery_id: args.delivery_id,
        expected_fencing_version: version,
        actor: text::actor(args.actor.as_deref().context("--actor 必填")?)?.to_owned(),
        operator_identity: Some(super::super::operator_identity::capture()?),
        reason: args.reason.clone().context("--reason 必填")?,
    };
    let expected = confirmation(command.delivery_id, version);
    text::confirmation(args.confirm.as_deref().context("--confirm 必填")?, &expected)?;
    Ok(Some(command))
}

fn print_preview(preview: &UnsentReleasePreview) -> anyhow::Result<()> {
    // 不满足准入时不给出执行模板，避免操作者照抄一条必然被拒绝的命令。
    let execution = preview.eligible.then(|| {
        let confirm = confirmation(preview.delivery_id, preview.expected_fencing_version);
        let argv = json!([
            "auction-cli",
            "--config-dir",
            "<CONFIG_DIR>",
            "settlement",
            "release-unsent",
            preview.delivery_id.to_string(),
            "--execute",
            "--command-id",
            "<STABLE_COMMAND_UUID>",
            "--expected-fencing-version",
            preview.expected_fencing_version.to_string(),
            "--actor",
            "<ACTOR>",
            "--reason",
            "<RELEASE_REASON_AND_OPERATOR_RESPONSIBILITY>",
            "--confirm",
            confirm,
        ]);
        json!({ "confirm": confirm, "argv_template": argv })
    });
    print_json(&json!({
        "outcome": "preview",
        "preview": preview,
        "execution": execution,
        "note": "只读数据库预览；执行事务重新校验资格与版本。只接受系统已持久记录“未开始外写且结果确定”的卖方货款、买方退款投递（proof_tier=system_not_started），不接受操作者声明未寄出；结果未知、已有 Sent 观察或退件引用、寄售合同义务与异世界付款载体不在范围内。执行后原资金占用恢复为可用、旧投递永久退役，义务以下一派发编号经正常履约管线换新投递重寄并重新过资金门；这次补寄计入该义务的补寄次数；被释放的投递若是退件案件授权的补寄，案件在重寄的派发取得 Sent 证明后结束。argv_template 是独立参数数组，禁止 eval。",
    }))
}

fn confirmation(delivery_id: Uuid, version: i64) -> String {
    format!("RELEASE UNSENT FUNDS {delivery_id} {version} SYSTEM NOT STARTED REDISPATCH")
}
