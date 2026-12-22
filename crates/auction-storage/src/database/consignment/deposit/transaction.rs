//! 存入类命令的顶层事务样板：同一锁集合、仲裁、回执重放与提交后转错误的固定顺序。

use crate::database::consignment::commands::errors::WriteError;

/// 生成存入类端口命令的事务体。
///
/// 保护的不变量：先取锁集合再开 Serializable 快照，仲裁 command_id（同请求重放原回执、首次才
/// 执行阶段），确定拒绝与成功都随同一事务落库，提交后才由 `into_result` 把拒绝变成错误。锁集合
/// 来自锁外预读，挂单的卖家与实物身份不可变，阶段内另以锁定行校验归属。`stage` 闭包的参数是
/// 仓库与写入器，返回阶段 future；它引用的调用方局部值只能是 `Copy` 值（如测试固定时刻）。
macro_rules! deposit_command {
    (
        $repo:expr, $command:ident, $sellers:expr, $equipment:expr,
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
        use crate::database::consignment::deposit::outcome::{
            DEPOSIT_REJECTION_CODE, DepositStep, replay,
        };

        let input = ($repo, $command, $sellers, $equipment);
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
            |($repository, $command, _, _), tx| {
                Box::pin(async move {
                    match tx
                        .arbitrate($actor, $op, $target, $command.request_hash, $request_id)
                        .await?
                    {
                        DepositArbitration::Replay(stored) => {
                            replay(&stored, DEPOSIT_REJECTION_CODE)
                        }
                        DepositArbitration::First($writer) => match $stage.await? {
                            DepositStep::Rejected(rejection) => {
                                Ok(DepositStep::Rejected(rejection))
                            }
                            DepositStep::Done((receipt, children)) => {
                                $children(tx.connection(), children).await?;
                                Ok(DepositStep::Done(receipt))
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
