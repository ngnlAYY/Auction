//! 世界闭集：系统服务的游戏世界。
//!
//! 世界代码同时是数据库 `worlds.id` 的取值、接口与配置字段的取值和规范编码的组成部分；
//! 代码表在 `stable_name` 模块。各层收到字符串时经本类型判定或解析，不各自手写代码清单。

use std::str::FromStr;

use serde::Deserialize;
use serde::Serialize;
use thiserror::Error;

/// 系统服务的游戏世界。
///
/// 数据库列、接口字段与配置使用 [`World::as_str`] 的小写代码；serde 派生形式是变体名，
/// 两者互不替代。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum World {
    Main,
    Isekai,
}

impl World {
    /// 按声明顺序列出全部世界；指标等固定槽位以此为下标。
    pub const ALL: [Self; 2] = [Self::Main, Self::Isekai];

    /// 字符串是否为闭集内的世界代码；只校验、不取值的调用方使用。
    pub fn is_code(value: &str) -> bool {
        Self::from_name(value).is_some()
    }
}

/// 世界代码不在闭集内；不回显原输入。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("世界代码不在闭集内")]
pub struct UnknownWorld;

impl FromStr for World {
    type Err = UnknownWorld;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::from_name(value).ok_or(UnknownWorld)
    }
}

#[cfg(test)]
mod tests {
    use super::UnknownWorld;
    use super::World;

    #[test]
    fn world_codes_round_trip_and_unknown_values_fail_closed() {
        for world in World::ALL {
            assert_eq!(World::from_name(world.as_str()), Some(world));
            assert_eq!(world.as_str().parse::<World>(), Ok(world));
            assert!(World::is_code(world.as_str()));
        }
        for rejected in ["", "Main", "MAIN", " main", "main ", "shared", "persistent"] {
            assert_eq!(World::from_name(rejected), None);
            assert_eq!(rejected.parse::<World>(), Err(UnknownWorld));
            assert!(!World::is_code(rejected));
        }
    }

    #[test]
    fn serde_form_stays_the_variant_name() {
        assert_eq!(serde_json::to_string(&World::Main).unwrap(), r#""Main""#);
        assert_eq!(serde_json::from_str::<World>(r#""Isekai""#).unwrap(), World::Isekai);
        assert!(serde_json::from_str::<World>(r#""isekai""#).is_err());
    }
}
