//! `sqlx` 结果的上下文扩展：行列读取与 begin / commit / execute 失败统一经 [`storage_error_from`] 映射。

use auction_application::core::ApplicationError;
use sqlx::postgres::{PgRow, Postgres};
use sqlx::{Decode, Row, Type};

use crate::database::backend::{retryable_storage_error, storage_error_from};

/// `PgRow` 的列读取：`row.field("列", "中文上下文")?` 等价于
/// `row.try_get("列").map_err(|error| storage_error_from(error, "中文上下文"))`。
pub(crate) trait RowField {
    /// 读取并解码一列；失败只带固定上下文，驱动原文不进入应用错误（不变量 7）。
    fn field<'r, T>(&'r self, name: &str, context: &'static str) -> Result<T, ApplicationError>
    where
        T: Decode<'r, Postgres> + Type<Postgres>;

    /// 读取文本列并按闭集名称表（如 `LotStatus::from_name`）解析。列值不在闭集内时按列解码
    /// 错误失败关闭（不变量 6），不原样透传给内层；错误里不带列值。
    fn try_named<T>(&self, name: &str, parse: fn(&str) -> Option<T>) -> Result<T, sqlx::Error>;

    /// 可空列的 [`RowField::try_named`]：NULL 保持为 `None`。
    fn try_named_optional<T>(
        &self,
        name: &str,
        parse: fn(&str) -> Option<T>,
    ) -> Result<Option<T>, sqlx::Error>;

    /// [`RowField::try_named`] 加固定上下文，对应 [`RowField::field`] 的调用形状。
    fn named<T>(
        &self,
        name: &str,
        parse: fn(&str) -> Option<T>,
        context: &'static str,
    ) -> Result<T, ApplicationError> {
        self.try_named(name, parse).map_err(|error| storage_error_from(error, context))
    }

    /// 可空列的 [`RowField::named`]。
    fn named_optional<T>(
        &self,
        name: &str,
        parse: fn(&str) -> Option<T>,
        context: &'static str,
    ) -> Result<Option<T>, ApplicationError> {
        self.try_named_optional(name, parse).map_err(|error| storage_error_from(error, context))
    }
}

impl RowField for PgRow {
    fn field<'r, T>(&'r self, name: &str, context: &'static str) -> Result<T, ApplicationError>
    where
        T: Decode<'r, Postgres> + Type<Postgres>,
    {
        self.try_get(name).map_err(|error| storage_error_from(error, context))
    }

    fn try_named<T>(&self, name: &str, parse: fn(&str) -> Option<T>) -> Result<T, sqlx::Error> {
        let value: &str = self.try_get(name)?;
        parse(value).ok_or_else(|| outside_closed_set(name))
    }

    fn try_named_optional<T>(
        &self,
        name: &str,
        parse: fn(&str) -> Option<T>,
    ) -> Result<Option<T>, sqlx::Error> {
        let value: Option<&str> = self.try_get(name)?;
        value.map(|value| parse(value).ok_or_else(|| outside_closed_set(name))).transpose()
    }
}

fn outside_closed_set(name: &str) -> sqlx::Error {
    sqlx::Error::ColumnDecode { index: name.to_owned(), source: "列值不在闭集内".into() }
}

/// `Result<_, sqlx::Error>` 的错误映射：只适用于错误类型为 `ApplicationError` 的调用点。
pub(crate) trait SqlContext<T> {
    /// 等价于 `map_err(|error| storage_error_from(error, context))`。
    fn sql_context(self, context: &'static str) -> Result<T, ApplicationError>;

    /// 等价于 `map_err(|error| retryable_storage_error(error, context))`，保留 40001/40P01 的可重试分类。
    fn retryable_context(self, context: &'static str) -> Result<T, ApplicationError>;
}

impl<T> SqlContext<T> for Result<T, sqlx::Error> {
    fn sql_context(self, context: &'static str) -> Result<T, ApplicationError> {
        self.map_err(|error| storage_error_from(error, context))
    }

    fn retryable_context(self, context: &'static str) -> Result<T, ApplicationError> {
        self.map_err(|error| retryable_storage_error(error, context))
    }
}

#[cfg(test)]
mod tests {
    use super::SqlContext;
    use crate::database::backend::storage_error_from;

    #[test]
    fn sql_context_maps_driver_error_to_fixed_context() {
        let error = Err::<(), _>(sqlx::Error::RowNotFound).sql_context("读取测试失败").unwrap_err();
        assert_eq!(
            error.to_string(),
            storage_error_from(sqlx::Error::RowNotFound, "读取测试失败").to_string()
        );
        assert!(Ok::<_, sqlx::Error>(1).sql_context("读取测试失败").is_ok());
        assert!(Ok::<_, sqlx::Error>(1).retryable_context("读取测试失败").is_ok());
    }
}
