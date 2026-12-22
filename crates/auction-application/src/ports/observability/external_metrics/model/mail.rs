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
    /// MoogleMail 物理请求操作；与既有安全错误分类的 operation 字符串保持一致。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MailOperation {
        Inbox => "inbox",
        ReadMail => "read_mail",
        Detail => "detail",
        Sent => "sent",
        SentDetail => "sent_detail",
        Balance => "balance",
        Equipment => "equipment",
        Identity => "identity",
        Inventory => "inventory",
        InventoryOrganize => "inventory_organize",
        EquipmentUnstore => "equipment_unstore",
        EquipmentUnlock => "equipment_unlock",
        Compose => "compose",
        AttachAdd => "attach_add",
        AttachCod => "attach_cod",
        Send => "send",
        ReturnMessage => "return_message",
        AttachRemove => "attach_remove",
        Discard => "discard",
        /// Admin 在线检查候选 Cookie 时由 Worker 代读的余额页；不代表当前运行凭据，成功不结束
        /// 账号忙碌期。
        CredentialCheck => "credential_check",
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
