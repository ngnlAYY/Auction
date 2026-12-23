//! 真实现金用途分配规则；冻结经济金额不重算，余额观察不等于自有资金。

use crate::{DomainError, SettlementAmount};

/// 现金账户稳定身份；凭据版本及运行代不参与经济账户键。
/// 调试输出隐去真实 UID，避免资金身份通过日志泄露。
#[derive(Clone, PartialEq, Eq)]
pub struct FundingAccountKey(String);

crate::redacted_debug!(FundingAccountKey);

impl FundingAccountKey {
    /// 只接受规范正十进制 UID，现金固定为 Main Credits。
    pub fn new(uid: &str) -> Result<Self, DomainError> {
        if uid.starts_with('0')
            || !uid.bytes().all(|byte| byte.is_ascii_digit())
            || uid.parse::<i64>().ok().filter(|value| *value > 0).is_none()
        {
            return Err(DomainError::InvalidSettlementFacts("资金账户 UID 无效"));
        }
        Ok(Self(uid.to_owned()))
    }

    /// 返回经过校验的认证 UID。
    pub fn uid(&self) -> &str {
        &self.0
    }
}

/// 只校验既有冻结 B+C=S+T，不计算新的税或补偿。
#[derive(Debug, Clone, Copy)]
pub struct FundingSplit {
    pub buyer: SettlementAmount,
    pub compensation: SettlementAmount,
    pub seller: SettlementAmount,
    pub tax: SettlementAmount,
}

impl FundingSplit {
    /// 校验来源与用途严格守恒。
    pub fn validate(self) -> Result<Self, DomainError> {
        if self.buyer.checked_add(self.compensation)? != self.seller.checked_add(self.tax)? {
            return Err(DomainError::InvalidSettlementFacts("资金来源与用途不守恒"));
        }
        Ok(self)
    }
}

/// 对账只能授权真实现金扣除既有占用、完整旧责任与在途收款预留之后的余量。
///
/// `collection_reserve` 是已外发未入账的收款面额上界：这部分现金可能是买家刚付的钱，入账时会
/// 另行发行来源，不能再被当成自有或补偿额度授权一次。
pub fn funding_reconciliation_capacity(
    observed: SettlementAmount,
    allocated: SettlementAmount,
    liabilities: SettlementAmount,
    proprietary: SettlementAmount,
    compensation: SettlementAmount,
    collection_reserve: SettlementAmount,
) -> Result<SettlementAmount, DomainError> {
    observed
        .checked_sub(allocated)?
        .checked_sub(liabilities)?
        .checked_sub(proprietary)?
        .checked_sub(compensation)?
        .checked_sub(collection_reserve)
}

#[cfg(test)]
mod tests {
    use super::{FundingAccountKey, funding_reconciliation_capacity};
    use crate::SettlementAmount;

    fn amount(value: i64) -> SettlementAmount {
        SettlementAmount::new(value).expect("合法金额")
    }

    /// 六项逐一扣减：恰好覆盖时余量为零，任一项多 1 即不足；预留与其他占用同等对待。
    #[test]
    fn reconciliation_capacity_subtracts_the_collection_reserve() {
        let capacity = |observed, reserve| {
            funding_reconciliation_capacity(
                amount(observed),
                amount(100),
                amount(20),
                amount(5),
                amount(4),
                amount(reserve),
            )
        };
        assert_eq!(capacity(215, 86).expect("恰好覆盖"), amount(0));
        assert_eq!(capacity(216, 86).expect("有余量"), amount(1));
        assert!(capacity(214, 86).is_err(), "预留使现金不足");
        assert_eq!(capacity(129, 0).expect("没有预留时与原口径一致"), amount(0));
        assert!(capacity(128, 0).is_err());
    }

    #[test]
    fn debug_redacts_funding_account_uid() {
        let key = FundingAccountKey::new("123456789").expect("合法资金账户 UID");
        let text = format!("{key:?}");
        assert_eq!(text, "[REDACTED]");
        assert!(!text.contains("123456789"));
    }
}
