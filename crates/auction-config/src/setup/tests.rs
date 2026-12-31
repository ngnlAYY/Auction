//! 首次密钥强度、部署安全警告与原子轮换后的重新加载回归。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};

use toml::Value;
use uuid::Uuid;

use super::FirstRunConfig;
use crate::settings::HttpListenMode;
use crate::{AppConfig, AuctionScheduleConfig, PostgresConnectionConfig, Role};

fn fixture() -> FirstRunConfig {
    FirstRunConfig {
        database: PostgresConnectionConfig {
            host: "127.0.0.1".to_owned(),
            port: 5432,
            username: "test_admin_security".to_owned(),
            password: "not-a-real-database-password".to_owned(),
            name: "test_admin_security".to_owned(),
        },
        admin_actor: "operator".to_owned(),
        admin_secret: "a".repeat(32),
        public_origin: "https://auction.example.com".to_owned(),
        admin_origin: "https://admin.example.com".to_owned(),
        public_listener_port: 8090,
        admin_listener_port: 8091,
        metrics_enabled: true,
        schedule: AuctionScheduleConfig::default(),
        start_price: 1000,
        log_filter: "info".to_owned(),
        worker_concurrency: 4,
        worker_poll_interval_seconds: 15,
        realtime_poll_interval_millis: 250,
        control_group: "auction".to_owned(),
        control_uid: 1000,
    }
}

#[test]
fn first_run_requires_32_byte_admin_secret() {
    let mut input = fixture();
    assert!(input.validate().is_ok());
    input.admin_secret = "a".repeat(31);
    assert!(input.validate().is_err());
    input.admin_secret = format!("{}\t", "a".repeat(32));
    assert!(input.validate().is_err());
}

#[test]
fn first_run_disables_consignment_while_omitted_section_defaults_to_enabled() {
    // 只物化和读取临时 TOML，覆盖首次设置实际消费的模板。
    let directory = std::env::temp_dir().join(format!("auction-first-run-{}", Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&directory).unwrap();
    let config_dir = directory.join("config");
    fixture().write_to(&config_dir).unwrap();
    assert_eq!(
        fs::metadata(&config_dir).unwrap().mode() & 0o777,
        0o750,
        "published config directory must be traversable by the service account"
    );
    assert_eq!(
        fs::metadata(config_dir.join("runtime")).unwrap().mode() & 0o777,
        0o750,
        "runtime directory must be traversable by the service account"
    );
    let common_path = config_dir.join("common.toml");
    let mut common: toml::Table =
        toml::from_str(&fs::read_to_string(&common_path).unwrap()).unwrap();
    assert_eq!(common["consignment"]["enabled"].as_bool(), Some(false));
    // Public 不读取 Worker 角色文件，公开地址必须写进公共文件，即时出价的被超提醒才带链接。
    assert_eq!(common["public_base_url"].as_str(), Some(fixture().public_origin.as_str()));
    assert_eq!(common["consignment"].as_table().unwrap().len(), 17);
    let load = |role: Role| {
        AppConfig::load_from_path(role, config_dir.join(format!("{}.toml", role.name())))
            .unwrap()
            .consignment
    };
    let roles = [Role::Public, Role::Admin, Role::Worker];
    let current = roles.map(load);
    for config in current {
        assert!(!config.enabled());
    }
    // 显式改为 enabled = true 后与省略整节（使用代码默认值）的解析结果逐字段相等。
    common
        .get_mut("consignment")
        .and_then(toml::Value::as_table_mut)
        .unwrap()
        .insert("enabled".to_owned(), toml::Value::Boolean(true));
    fs::write(&common_path, toml::to_string(&common).unwrap()).unwrap();
    let enabled_explicit = roles.map(load);
    common.remove("consignment");
    fs::write(&common_path, toml::to_string(&common).unwrap()).unwrap();
    let legacy = roles.map(load);
    for config in &legacy {
        assert!(config.enabled());
    }
    assert_eq!(enabled_explicit, legacy);
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn security_warnings_and_secret_rotation_reload_without_exposing_secret() {
    // 仅物化临时配置；不连接数据库、真实账号或应用服务。
    let directory = std::env::temp_dir().join(format!("auction-admin-security-{}", Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&directory).unwrap();
    let config_dir = directory.join("config");
    fixture().write_to(&config_dir).unwrap();
    let load = || AppConfig::load_from_path(Role::Admin, config_dir.join("admin.toml")).unwrap();
    let mut config = load();
    assert!(config.admin_security_warnings().is_empty());
    config.http_security.trusted_proxy_cidrs.clear();
    config.http_security.trusted_unix_proxy = false;
    assert_eq!(config.admin_security_warnings().len(), 1);
    config.http_security.cookie_secure = false;
    assert!(config.admin_security_warnings().is_empty());

    let secrets_path = config_dir.join("secrets.toml");
    let mut secrets: Value = toml::from_str(&fs::read_to_string(&secrets_path).unwrap()).unwrap();
    secrets["admin_secret"] = Value::String("a".repeat(16));
    fs::write(&secrets_path, toml::to_string(&secrets).unwrap()).unwrap();
    let weak = load();
    assert_eq!(weak.admin_security_warnings().len(), 1);
    assert!(weak.admin_security_warnings()[0].contains("32"));
    assert!(!weak.admin_security_warnings()[0].contains(weak.admin_secret().unwrap()));

    // 轮换经原子 rename 发布；现存配置对象保持旧快照，重新加载只接受新材料。
    let replacement = "b".repeat(64);
    secrets["admin_secret"] = Value::String(replacement.clone());
    let pending = config_dir.join("secrets.pending");
    let mut file =
        OpenOptions::new().write(true).create_new(true).mode(0o600).open(&pending).unwrap();
    file.write_all(toml::to_string(&secrets).unwrap().as_bytes()).unwrap();
    file.sync_all().unwrap();
    fs::rename(&pending, &secrets_path).unwrap();
    let rotated = load();
    assert_eq!(rotated.admin_secret(), Some(replacement.as_str()));
    assert_ne!(weak.admin_secret(), rotated.admin_secret());
    assert!(rotated.admin_security_warnings().is_empty());
    fs::remove_dir_all(directory).unwrap();
}

/// Public 经 Unix 入口而不信任上游时只告警：来源不可识别，按来源的额度变成全站共用。
#[test]
fn public_unix_listener_without_trusted_proxy_warns_about_shared_limits() {
    let directory = std::env::temp_dir().join(format!("auction-public-unix-{}", Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&directory).unwrap();
    let config_dir = directory.join("config");
    fixture().write_to(&config_dir).unwrap();
    let mut config =
        AppConfig::load_from_path(Role::Public, config_dir.join("public.toml")).unwrap();
    config.http_security.trusted_unix_proxy = false;
    assert!(config.public_security_warnings().is_empty(), "TCP 入口有对端地址");
    config.listener.as_mut().unwrap().mode = HttpListenMode::Unix;
    assert_eq!(config.public_security_warnings().len(), 1);
    config.http_security.trusted_unix_proxy = true;
    assert!(config.public_security_warnings().is_empty());
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn default_schedule_opens_preview_on_wednesday_midnight() {
    let schedule = AuctionScheduleConfig::default();
    assert_eq!(schedule.preview_day, "Wednesday");
    assert_eq!(schedule.preview_time, "00:00");
    assert!(schedule.validate().is_ok());
}
