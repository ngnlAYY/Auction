//! 请求门等待与邮件长期操作锁的闭集。

auction_domain::closed_enum! {
    [all, label]
    /// 请求门等待结果。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum WaitOutcome {
        Acquired => "acquired",
        Error => "error",
        Canceled => "canceled",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 邮件长期操作锁等待结果；锁只记录是否获准。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MailLockOutcome {
        Acquired => "acquired",
        Canceled => "canceled",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 邮件锁种类。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MailLock {
        Exclusive => "exclusive",
        IncomingRead => "incoming_read",
        IncomingWrite => "incoming_write",
    }
}
