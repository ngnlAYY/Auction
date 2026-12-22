//! MoogleMail 请求指标闭集：操作、边界结果、信号、预算与说明信类别。

auction_domain::closed_enum! {
    [all, label]
    /// MoogleMail 说明信预算的稳定类别标签。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MailNoticeClass {
        /// 注册或登录 key 轮换的账号回信。
        AccountReply => "account_reply",
        /// 拒收说明与换绑结果等发件人说明信。
        Explanation => "explanation",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// MoogleMail 读取和写入协议的物理请求操作闭集；邮件适配器与指标共用同一份，稳定名称同时用于
    /// 安全错误分类的 operation 字段与表单动作。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum MailOperation {
        Inbox => "inbox",
        /// 已读历史列表；不得当作新入站业务来源。
        ReadMail => "read_mail",
        Detail => "detail",
        Sent => "sent",
        SentDetail => "sent_detail",
        Balance => "balance",
        Equipment => "equipment",
        Identity => "identity",
        /// Armory organize 正向库存页面，只读不提交表单。
        Inventory => "inventory",
        /// Armory organize 固定写入目标；不能接收任意分类或动作参数。
        InventoryOrganize => "inventory_organize",
        /// 将明确选中的装备移出仓库。
        EquipmentUnstore => "equipment_unstore",
        /// 解除明确选中装备的保护和锁定；不卸下已穿戴装备。
        EquipmentUnlock => "equipment_unlock",
        Compose => "compose",
        AttachAdd => "attach_add",
        AttachCod => "attach_cod",
        Send => "send",
        ReturnMessage => "return_message",
        Take => "attach_remove",
        /// 丢弃 compose 页当前草稿；只允许由受控维护流程在精确匹配已知投递时使用。
        Discard => "discard",
        /// Admin 在线检查候选 Cookie 时由 Worker 代读的 Item Shop 余额页；与 `Balance` 同页，但
        /// Cookie 未证明属于当前运行账号，成功不结束账号忙碌期。
        CredentialCheck => "credential_check",
    }
}

impl MailOperation {
    /// 与 `label` 同一稳定名称；邮件适配器的错误、表单动作与诊断字段经此访问。
    pub const fn as_str(self) -> &'static str {
        self.label()
    }
}

impl std::fmt::Display for MailOperation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 邮件请求边界结果；ok 只表示请求终结，不表示资产或投递证明完成。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MailRequestCategory {
        Ok => "ok",
        Canceled => "canceled",
        Configuration => "configuration",
        CredentialUnavailable => "credential_unavailable",
        SessionExpired => "session_expired",
        AccountBusy => "account_busy",
        RateLimited => "rate_limited",
        RemoteTemporary => "remote_temporary",
        SentScanPageLimit => "sent_scan_page_limit",
        SentScanTimeout => "sent_scan_timeout",
        PersistenceUnavailable => "persistence_unavailable",
        ResponseTooLarge => "response_too_large",
        ProtocolDrift => "protocol_drift",
        IdentityMismatch => "identity_mismatch",
        IdentityUnproven => "identity_unproven",
        NotObserved => "not_observed",
        WriteUnknown => "write_unknown",
    }
}

auction_domain::closed_enum! {
    [label]
    /// 邮件请求中识别到的额外信号；可与 write_unknown 结果同时出现。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MailSignal {
        AccountBusy => "account_busy",
        RateLimited => "rate_limited",
        Timeout => "timeout",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 邮件预算 owner 阶段。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MailPhase {
        PollFetch => "poll_fetch",
        PollBatch => "poll_batch",
        Maintenance => "maintenance",
        ReadObservation => "read_observation",
        SharedRead => "shared_read",
        SentScan => "sent_scan",
        ReadScan => "read_scan",
        SentBaselineBefore => "sent_baseline_before",
        SentBaselineAfter => "sent_baseline_after",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 邮件预算类型。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MailBudget {
        Time => "time",
        Pages => "pages",
    }
}
