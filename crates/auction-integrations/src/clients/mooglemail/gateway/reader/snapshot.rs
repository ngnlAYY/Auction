//! 只读快照：Item Shop Credits 余额与 Armory 装备身份集合。
//!
//! 与收件读取共用只读凭据会话与抓取预算；不执行 organize/解锁/寄送等任何写操作。

use auction_time::Timestamp;

use super::MoogleMailGateway;
use super::error::within_budget;
use crate::clients::mooglemail::error::{MoogleMailError, MoogleMailErrorCategory};
use crate::clients::mooglemail::gateway::operation_error;
use crate::clients::mooglemail::parser::{MoogleMailBalanceSnapshot, MoogleMailInventorySnapshot};
use crate::clients::mooglemail::protocol::{
    MoogleMailInventoryCategory, MoogleMailOperation, MoogleMailWorld,
};
use crate::cryptobox::secret::SensitiveBytes;

impl MoogleMailGateway {
    /// 读取并校验一个 world 的 Item Shop Credits 余额。
    pub async fn read_balance(
        &self,
        world: MoogleMailWorld,
        observed_at: Timestamp,
    ) -> Result<MoogleMailBalanceSnapshot, MoogleMailError> {
        if observed_at.timestamp_nanos_opt().is_none() {
            return Err(operation_error(
                MoogleMailOperation::Balance,
                world,
                MoogleMailErrorCategory::Configuration,
            ));
        }
        let operation = MoogleMailOperation::Balance;
        let deadline = self.fetch_deadline(world, operation)?;
        within_budget(deadline, world, operation, "read_balance_timeout", async {
            let session = self.credentials.begin_read(world, operation).await?;
            let result = async {
                let target = self.client.balance(world)?;
                // 账号页面明文随作用域清零，解析失败与预算取消同样覆盖。
                let document = SensitiveBytes(self.client.get(&target, session.cookie()).await?);
                self.client
                    .diagnose_parse(
                        &target,
                        &document.0,
                        self.parser.parse_balance(&document.0, world, observed_at),
                    )
                    .await
            }
            .await;
            session.settle_read(result).await
        })
        .await
    }

    /// 只读读取一个 world、一个已批准分类的完整 Armory 装备身份集合。
    pub async fn read_inventory_ids(
        &self,
        world: MoogleMailWorld,
        category: MoogleMailInventoryCategory,
        observed_at: Timestamp,
    ) -> Result<MoogleMailInventorySnapshot, MoogleMailError> {
        if observed_at.timestamp_nanos_opt().is_none() {
            return Err(operation_error(
                MoogleMailOperation::Inventory,
                world,
                MoogleMailErrorCategory::Configuration,
            ));
        }
        let operation = MoogleMailOperation::Inventory;
        let deadline = self.fetch_deadline(world, operation)?;
        within_budget(deadline, world, operation, "read_inventory_timeout", async {
            let session = self.credentials.begin_read(world, operation).await?;
            let result = async {
                let target = self.client.inventory(world, category);
                // 账号页面明文随作用域清零，解析失败与预算取消同样覆盖。
                let document = SensitiveBytes(self.client.get(&target, session.cookie()).await?);
                self.client
                    .diagnose_parse(
                        &target,
                        &document.0,
                        self.parser.parse_inventory_ids(&document.0, world, category, observed_at),
                    )
                    .await
            }
            .await;
            session.settle_read(result).await
        })
        .await
    }
}
