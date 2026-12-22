//! 寄售合同种类。

crate::closed_enum! {
    [parse = parse]
    /// 寄售合同种类；数据库码 `sale` / `withdrawal`。
    ///
    /// 定义在 settlement 侧，由 `consignment` 模块重导出，避免结算反向依赖寄售。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum ConsignmentContractKind {
        Sale => "sale",
        Withdrawal => "withdrawal",
    }
}

#[cfg(test)]
mod tests {
    use super::ConsignmentContractKind;

    #[test]
    fn kind_names_round_trip_and_unknown_is_rejected() {
        for kind in [ConsignmentContractKind::Sale, ConsignmentContractKind::Withdrawal] {
            assert_eq!(ConsignmentContractKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(ConsignmentContractKind::parse("Sale"), None);
    }
}
