//! 数据库重建的 DDL 文本与标识符校验。

use super::model::{LocaleProvider, PostgresRebuildError, TargetDatabaseDefinition};
pub(super) use crate::database::quote_identifier;

pub(super) fn create_database_sql(
    database_name: &str,
    owner: &str,
    definition: &TargetDatabaseDefinition,
) -> Result<String, PostgresRebuildError> {
    let mut sql = format!(
        "CREATE DATABASE {} WITH OWNER = {} TEMPLATE = template0 ENCODING = {}",
        quote_identifier(database_name),
        quote_identifier(owner),
        quote_literal(&definition.encoding),
    );
    match definition.locale_provider {
        LocaleProvider::Builtin => {
            let locale = definition.provider_locale.as_deref().ok_or(
                PostgresRebuildError::UnsafePreflight {
                    reason: "builtin locale provider is missing its provider locale",
                },
            )?;
            sql.push_str(" LOCALE_PROVIDER = builtin BUILTIN_LOCALE = ");
            sql.push_str(&quote_literal(locale));
            // 不显式给出时会继承 template0 的值，重建后的定义校验在删库之后才失败。
            sql.push_str(" LC_COLLATE = ");
            sql.push_str(&quote_literal(&definition.lc_collate));
            sql.push_str(" LC_CTYPE = ");
            sql.push_str(&quote_literal(&definition.lc_ctype));
        }
        LocaleProvider::Libc => {
            sql.push_str(" LOCALE_PROVIDER = libc LC_COLLATE = ");
            sql.push_str(&quote_literal(&definition.lc_collate));
            sql.push_str(" LC_CTYPE = ");
            sql.push_str(&quote_literal(&definition.lc_ctype));
        }
        LocaleProvider::Icu => {
            let locale = definition.provider_locale.as_deref().ok_or(
                PostgresRebuildError::UnsafePreflight {
                    reason: "ICU locale provider is missing its provider locale",
                },
            )?;
            sql.push_str(" LOCALE_PROVIDER = icu ICU_LOCALE = ");
            sql.push_str(&quote_literal(locale));
            sql.push_str(" LC_COLLATE = ");
            sql.push_str(&quote_literal(&definition.lc_collate));
            sql.push_str(" LC_CTYPE = ");
            sql.push_str(&quote_literal(&definition.lc_ctype));
            if let Some(rules) = definition.icu_rules.as_deref().filter(|rules| !rules.is_empty()) {
                sql.push_str(" ICU_RULES = ");
                sql.push_str(&quote_literal(rules));
            }
        }
    }
    // PostgreSQL 允许 CREATEDB 角色隐式使用 pg_default，却会拒绝该角色在没有显式
    // tablespace CREATE 权限时写出 TABLESPACE = pg_default；省略该默认项才能保持原语义。
    if definition.tablespace != "pg_default" {
        sql.push_str(" TABLESPACE = ");
        sql.push_str(&quote_identifier(&definition.tablespace));
    }
    sql.push_str(" CONNECTION LIMIT = ");
    sql.push_str(&definition.connection_limit.to_string());
    Ok(sql)
}

fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

pub(super) fn validate_database_name(value: &str) -> Result<(), PostgresRebuildError> {
    if !crate::database::valid_ddl_database_name(value) {
        return Err(PostgresRebuildError::InvalidDatabaseName);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::model::{LocaleProvider, TargetDatabaseDefinition};
    use super::create_database_sql;

    #[test]
    fn builtin_provider_keeps_the_target_collation_and_ctype() {
        let definition = TargetDatabaseDefinition {
            encoding: "UTF8".to_owned(),
            locale_provider: LocaleProvider::Builtin,
            lc_collate: "C".to_owned(),
            lc_ctype: "C".to_owned(),
            provider_locale: Some("C.UTF-8".to_owned()),
            icu_rules: None,
            tablespace: "pg_default".to_owned(),
            connection_limit: -1,
        };
        let sql = create_database_sql("auction", "owner", &definition).expect("生成建库语句");
        assert!(sql.contains(
            " LOCALE_PROVIDER = builtin BUILTIN_LOCALE = 'C.UTF-8' LC_COLLATE = 'C' LC_CTYPE = 'C'"
        ));
    }
}
