//! 装备来源解析的闭集诊断码；不携带原名称、页面、URL 或装备 key。

auction_domain::closed_enum! {
    [parse = from_code]
    /// 页面提取与装备语义识别的失败原因；独立于收件策略拒绝。
    ///
    /// `as_str` 返回允许进入日志及诊断投影的稳定码；`from_code` 校验已持久化的诊断码，
    /// 任意外部文本不能成为来源失败原因。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum EquipmentSourceDetailCode {
        InvalidName => "equipment_name_invalid",
        UnknownQuality => "equipment_quality_unknown",
        UnknownKind => "equipment_kind_unknown",
        UnknownCategory => "equipment_category_unknown",
        CategoryMismatch => "equipment_category_mismatch",
        InvalidLevel => "equipment_level_invalid",
        PageStructure => "equipment_page_structure_invalid",
        InvalidAttributes => "equipment_attributes_invalid",
        CanonicalMismatch => "equipment_canonical_mismatch",
    }
}
