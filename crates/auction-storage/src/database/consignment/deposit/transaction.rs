//! 存入类命令的顶层事务样板：同一锁集合、仲裁、回执重放与提交后转错误的固定顺序。

use crate::database::consignment::commands::errors::WriteError;

/// 生成存入类端口命令的事务体。
///
/// 保护的不变量：先取锁集合并在 Serializable 事务内核对（`ensure_lock_set`），再仲裁
/// command_id（同请求重放原回执、首次才执行阶段），确定拒绝与成功都随同一事务落库，提交后才由
/// `into_result` 把拒绝变成错误。`stage` 闭包的参数是仓库与写入器，返回阶段 future；
/// `extra` 把一个调用方值放进事务输入元组（如测试固定时刻），不能直接捕获进 `Fn` 闭包。
macro_rules! deposit_command {
    (
        $repo:expr, $command:ident, $sellers:expr, $equipment:expr
        $(, extra $extra:ident = $extra_value:expr)?,
        actor: $actor:expr,
        op: $op:expr,
        target: $target:expr,
        request_id: $request_id:expr,
        stage: |$repository:ident, $writer:pat_param| $stage:expr,
        children: $children:path $(,)?
    ) => {{
        use crate::database::consignment::commands::errors::WriteError;
        use crate::database::consignment::commands::ledger::DepositArbitration;
        use crate::database::consignment::commands::session::{LockKeys, with_deposit_transaction};
        use crate::database::consignment::deposit::outcome::{FirstOutcome, PortOutcome, replay};

        let input = ($repo, $command, $sellers, $equipment $(, $extra_value)?);
        let keys = LockKeys {
            command_id: input.1.command_id.as_uuid(),
            sellers: &input.2,
            equipment: &input.3,
        };
        with_deposit_transaction(
            input.0.store(),
            keys,
            &[],
            &input,
            |($repository, $command, sellers, equipment $(, $extra)?), tx| {
                Box::pin(async move {
                    tx.ensure_lock_set(sellers, equipment, &[])?;
                    match tx
                        .arbitrate($actor, $op, $target, $command.request_hash, $request_id)
                        .await?
                    {
                        DepositArbitration::Replay(stored) => replay(&stored),
                        DepositArbitration::First($writer) => match $stage.await? {
                            FirstOutcome::Rejected(rejection) => {
                                Ok(PortOutcome::Rejected(rejection))
                            }
                            FirstOutcome::Accepted { receipt, children } => {
                                $children(tx.connection(), children).await?;
                                Ok(PortOutcome::Accepted(receipt))
                            }
                        },
                    }
                })
            },
        )
        .await
        .map_err(WriteError::into_application)?
        .into_result()
    }};
}

pub(super) use deposit_command;

/// 不需要写子事实的命令（如季关闭）使用的空子事实写入。
pub(super) async fn no_children(
    _connection: &mut sqlx::PgConnection,
    _children: (),
) -> Result<(), WriteError> {
    Ok(())
}
