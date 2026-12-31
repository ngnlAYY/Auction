//! systemctl 的有界异步调用；只读取 unit 属性或请求启停，不解析或回显 unit 环境中的其他值。

use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::Context;
use serde::Serialize;
use tokio::process::Command;

use crate::cli::UnitArgs;
use crate::support::process::capture;

const SHOW_TIMEOUT: Duration = Duration::from_secs(10);
const START_TIMEOUT: Duration = Duration::from_secs(90);
/// systemd unit 自己的有限停止预算之外，给客户端回执额外留十秒。
const STOP_RECEIPT_MARGIN: Duration = Duration::from_secs(10);
const MAX_SYSTEMCTL_STDOUT_BYTES: usize = 64 * 1024;
const MAX_SYSTEMCTL_STDERR_BYTES: usize = 16 * 1024;
const PROPERTIES: &str =
    "LoadState,ActiveState,SubState,MainPID,InvocationID,User,DynamicUser,Environment";

/// 分体部署的三个角色，顺序即启动顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ManagedRole {
    Worker,
    Admin,
    Public,
}

impl ManagedRole {
    pub(crate) const START_ORDER: [Self; 3] = [Self::Worker, Self::Admin, Self::Public];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Worker => "worker",
            Self::Admin => "admin",
            Self::Public => "public",
        }
    }
}

/// unit 的安全状态快照；Environment 只保留 AUCTION_CONFIG_FILE。
#[derive(Debug, Clone, Serialize)]
pub(crate) struct UnitState {
    pub(crate) load_state: String,
    pub(crate) active_state: String,
    pub(crate) sub_state: String,
    pub(crate) main_pid: u32,
    pub(crate) invocation_id: String,
    #[serde(skip)]
    pub(crate) user: String,
    #[serde(skip)]
    pub(crate) dynamic_user: bool,
    pub(crate) config_file: Option<PathBuf>,
}

impl UnitState {
    pub(crate) fn running(&self) -> bool {
        self.load_state == "loaded" && self.active_state == "active" && self.main_pid > 0
    }

    /// 迁移与恢复只接受明确停止的 unit；转换中的 activating/deactivating 不算停止。
    /// unit 文件删除后 daemon-reload，仍在运行的进程显示为 `not-found` + `active`，因此只看
    /// `active_state`。
    pub(crate) fn stopped(&self) -> bool {
        matches!(self.active_state.as_str(), "inactive" | "failed")
    }
}

pub(crate) struct Systemctl {
    executable: PathBuf,
    units: [String; 3],
}

impl Systemctl {
    pub(crate) fn new(args: &UnitArgs) -> anyhow::Result<Self> {
        if !args.systemctl.is_absolute() {
            anyhow::bail!("--systemctl 必须是绝对路径");
        }
        let metadata = std::fs::metadata(&args.systemctl)
            .with_context(|| format!("找不到 systemctl：{}", args.systemctl.display()))?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            anyhow::bail!("--systemctl 必须指向有执行权限的普通文件");
        }
        let units = [args.worker_unit.clone(), args.admin_unit.clone(), args.public_unit.clone()];
        for unit in &units {
            validate_unit(unit)?;
        }
        if units[0] == units[1] || units[1] == units[2] || units[0] == units[2] {
            anyhow::bail!("三个角色必须使用不同的 systemd unit");
        }
        Ok(Self { executable: args.systemctl.clone(), units })
    }

    pub(crate) fn unit(&self, role: ManagedRole) -> &str {
        match role {
            ManagedRole::Worker => &self.units[0],
            ManagedRole::Admin => &self.units[1],
            ManagedRole::Public => &self.units[2],
        }
    }

    pub(crate) async fn show(&self, role: ManagedRole) -> anyhow::Result<UnitState> {
        let output = self
            .run(&["show", "--property", PROPERTIES, "--", self.unit(role)], SHOW_TIMEOUT)
            .await
            .with_context(|| format!("读取 {} unit 状态失败", role.name()))?;
        parse_show(&output)
    }

    pub(crate) async fn start(&self, role: ManagedRole) -> anyhow::Result<()> {
        self.run(&["start", "--", self.unit(role)], START_TIMEOUT)
            .await
            .with_context(|| format!("启动 {} unit 失败", self.unit(role)))
            .map(drop)
    }

    pub(crate) async fn stop(&self, role: ManagedRole) -> anyhow::Result<()> {
        let value = self
            .run(
                &["show", "--property=TimeoutStopUSec", "--value", "--", self.unit(role)],
                SHOW_TIMEOUT,
            )
            .await?;
        let timeout = stop_timeout(&value)?
            .checked_add(STOP_RECEIPT_MARGIN)
            .context("unit stop receipt budget overflow")?;
        self.run(&["stop", "--", self.unit(role)], timeout)
            .await
            .with_context(|| format!("停止 {} unit 失败", self.unit(role)))
            .map(drop)
    }

    /// 超时会终止 systemctl 客户端，但已提交给 systemd 的 job 可能仍在执行，须重新读取状态。
    async fn run(&self, arguments: &[&str], timeout: Duration) -> anyhow::Result<String> {
        let mut child = Command::new(&self.executable)
            .args(arguments)
            .env("SYSTEMD_PAGER", "")
            .env("SYSTEMD_COLORS", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("启动 systemctl 失败")?;
        let stdout = child.stdout.take().context("systemctl 标准输出管道不可用")?;
        let stderr = child.stderr.take().context("systemctl 标准错误管道不可用")?;
        tokio::time::timeout(timeout, async {
            let (status, stdout, stderr) = tokio::join!(
                child.wait(),
                capture(stdout, MAX_SYSTEMCTL_STDOUT_BYTES),
                capture(stderr, MAX_SYSTEMCTL_STDERR_BYTES),
            );
            let status = status.context("等待 systemctl 失败")?;
            let (stdout, stdout_exceeded) = stdout.context("读取 systemctl 标准输出失败")?;
            let (stderr, stderr_exceeded) = stderr.context("读取 systemctl 标准错误失败")?;
            if stdout_exceeded || stderr_exceeded {
                anyhow::bail!("systemctl 输出超过有界读取上限");
            }
            if !status.success() {
                let stderr = String::from_utf8_lossy(&stderr);
                let line = stderr.lines().next().unwrap_or_default().chars().take(256);
                anyhow::bail!("systemctl 返回 {}：{}", status, line.collect::<String>());
            }
            String::from_utf8(stdout).context("systemctl 输出不是 UTF-8")
        })
        .await
        .map_err(|_| {
            anyhow::anyhow!("systemctl 超过 {} 秒未返回；请重新核对 unit 状态", timeout.as_secs())
        })?
    }
}

/// systemd unit 名称闭集：防止参数注入，并拒绝空基名与模板（`foo@.service`）：模板能通过
/// `show` 的装载检查，却只会在停机后的 `start` 才失败。
fn validate_unit(unit: &str) -> anyhow::Result<()> {
    let stem = unit.strip_suffix(".service").filter(|stem| !stem.is_empty());
    let name_and_instance = stem.is_some_and(|stem| match stem.split_once('@') {
        Some((name, instance)) => {
            !name.is_empty() && !instance.is_empty() && !instance.contains('@')
        }
        None => true,
    });
    let valid = unit.len() <= 256
        && !unit.starts_with('-')
        && name_and_instance
        && unit.bytes().all(|byte| byte.is_ascii_alphanumeric() || b":_.@-\\".contains(&byte));
    if !valid {
        anyhow::bail!("systemd unit 名称无效：{unit}");
    }
    Ok(())
}

fn parse_show(output: &str) -> anyhow::Result<UnitState> {
    let mut state = UnitState {
        load_state: String::new(),
        active_state: String::new(),
        sub_state: String::new(),
        main_pid: 0,
        invocation_id: String::new(),
        user: String::new(),
        dynamic_user: false,
        config_file: None,
    };
    let mut has_sub_state = false;
    let mut has_main_pid = false;
    let mut has_invocation_id = false;
    for line in output.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        match key {
            "LoadState" => state.load_state = value.to_owned(),
            "ActiveState" => state.active_state = value.to_owned(),
            "SubState" => {
                state.sub_state = value.to_owned();
                has_sub_state = true;
            }
            "MainPID" => {
                state.main_pid = value.parse().context("systemctl MainPID 格式无效")?;
                has_main_pid = true;
            }
            "InvocationID" => {
                state.invocation_id = value.to_owned();
                has_invocation_id = true;
            }
            "User" => state.user = value.to_owned(),
            "DynamicUser" => state.dynamic_user = value == "yes",
            "Environment" => state.config_file = environment_config_file(value),
            _ => {}
        }
    }
    if state.load_state.is_empty()
        || state.active_state.is_empty()
        || !has_sub_state
        || !has_main_pid
        || !has_invocation_id
    {
        anyhow::bail!("systemctl show 输出缺少必要状态属性");
    }
    if state.active_state == "active" && (state.main_pid == 0 || state.invocation_id.is_empty()) {
        anyhow::bail!("systemctl active 状态缺少有效 MainPID 或 InvocationID");
    }
    Ok(state)
}

fn environment_config_file(value: &str) -> Option<PathBuf> {
    let mut entries = Vec::new();
    let mut entry = String::new();
    let mut quoted = false;
    let mut quote_closed = false;
    let mut chars = value.chars().peekable();
    let mut token_started = false;
    while let Some(character) = chars.next() {
        match character {
            '"' if quoted => {
                quoted = false;
                quote_closed = true;
            }
            '"' if !quote_closed && !token_started => {
                quoted = true;
                token_started = true;
            }
            '"' => return None,
            '\\' if !quote_closed => {
                let next = chars.next()?;
                match next {
                    's' => entry.push(' '),
                    't' => entry.push('\t'),
                    'n' => entry.push('\n'),
                    'r' => entry.push('\r'),
                    'x' => {
                        let high = chars.next()?.to_digit(16)?;
                        let low = chars.next()?.to_digit(16)?;
                        entry.push(char::from_u32(high * 16 + low)?);
                    }
                    '\\' | '"' => entry.push(next),
                    _ => return None,
                }
            }
            '\\' => return None,
            character if character.is_whitespace() && !quoted => {
                if token_started {
                    entries.push(std::mem::take(&mut entry));
                }
                token_started = false;
                quote_closed = false;
            }
            other if !quote_closed => {
                token_started = true;
                entry.push(other);
            }
            _ => return None,
        }
    }
    if quoted {
        return None;
    }
    if token_started {
        entries.push(entry);
    }
    // systemd 对同名变量按后写的生效；Environment 列表保持赋值顺序，因此倒序取最后一项。
    entries
        .into_iter()
        .rev()
        .find_map(|entry| entry.strip_prefix("AUCTION_CONFIG_FILE=").map(PathBuf::from))
}

/// unit 的 AUCTION_CONFIG_FILE 必须与预检使用的角色文件是同一文件。
pub(crate) fn require_config_binding(
    role: ManagedRole,
    state: &UnitState,
    expected: &Path,
) -> anyhow::Result<()> {
    let configured = state
        .config_file
        .as_deref()
        .with_context(|| format!("{} unit 未设置 Environment=AUCTION_CONFIG_FILE", role.name()))?;
    // 相对路径由进程按 unit 的 WorkingDirectory 解析，这里按 CLI 的工作目录解析会核对到别的文件。
    if !configured.is_absolute() {
        anyhow::bail!(
            "{} unit 的 AUCTION_CONFIG_FILE 必须是绝对路径：{}",
            role.name(),
            configured.display()
        );
    }
    let configured = std::fs::canonicalize(configured)
        .with_context(|| format!("解析 {} unit 的 AUCTION_CONFIG_FILE 失败", role.name()))?;
    let expected = std::fs::canonicalize(expected)
        .with_context(|| format!("解析 {} 预检角色文件失败", role.name()))?;
    if configured != expected {
        anyhow::bail!(
            "{} unit 的 AUCTION_CONFIG_FILE（{}）与 --config-dir 中的角色文件（{}）不一致",
            role.name(),
            configured.display(),
            expected.display()
        );
    }
    Ok(())
}

/// 把一个有限时长数值分量换算成微秒；`systemctl show --value` 会输出 `1.500000s` 这类
/// 小数形式，因此小数部分必须支持，且换算结果要精确落在微秒上（不透支精度）。
fn timespan_component_micros(number: &str, scale: u64) -> anyhow::Result<u64> {
    let (whole, fraction) =
        number.split_once('.').map_or((number, None), |parts| (parts.0, Some(parts.1)));
    let whole: u64 = if whole.is_empty() {
        0
    } else {
        whole.parse().context("解析 TimeoutStopUSec 数值失败")?
    };
    let Some(fraction) = fraction else {
        return whole.checked_mul(scale).context("TimeoutStopUSec 超出可表示范围");
    };
    if fraction.is_empty()
        || fraction.len() > 18
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        anyhow::bail!("TimeoutStopUSec 分量的小数部分无效");
    }
    let digits = u32::try_from(fraction.len()).context("TimeoutStopUSec 小数位数超出范围")?;
    let denominator =
        10_u64.checked_pow(digits).context("TimeoutStopUSec 小数位数超出可表示范围")?;
    let fractional: u64 = fraction.parse().context("解析 TimeoutStopUSec 数值失败")?;
    let whole = u128::from(whole)
        .checked_mul(u128::from(scale))
        .context("TimeoutStopUSec 超出可表示范围")?;
    let scaled = u128::from(fractional)
        .checked_mul(u128::from(scale))
        .context("TimeoutStopUSec 超出可表示范围")?;
    if scaled % u128::from(denominator) != 0 {
        anyhow::bail!("TimeoutStopUSec 分量精度超出微秒");
    }
    let micros = whole
        .checked_add(scaled / u128::from(denominator))
        .context("TimeoutStopUSec 超出可表示范围")?;
    u64::try_from(micros).context("TimeoutStopUSec 超出可表示范围")
}

/// systemctl 将 USEC 属性格式化为有限时间片（如 1min 30s）；拒绝 infinity 和未知单位。
/// 只解析单个指定属性，绝不读取或打印其他 unit 配置。
fn stop_timeout(value: &str) -> anyhow::Result<Duration> {
    let value = value.trim();
    if value.is_empty() || value.len() > 128 || value == "infinity" {
        anyhow::bail!("TimeoutStopUSec 必须是有限时长");
    }
    let mut micros = 0_u64;
    let mut component_count = 0_usize;
    let mut previous_scale = u64::MAX;
    for part in value.split_whitespace() {
        let split = part
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .context("TimeoutStopUSec 分量缺少时间单位")?;
        let (number, unit) = part.split_at(split);
        let scale = match unit {
            "us" | "µs" => 1,
            "ms" => 1_000,
            "s" => 1_000_000,
            "min" => 60_000_000,
            "h" => 3_600_000_000,
            "d" => 86_400_000_000,
            _ => anyhow::bail!("TimeoutStopUSec 单位不受支持"),
        };
        if scale >= previous_scale {
            anyhow::bail!("TimeoutStopUSec 时间单位顺序或重复分量无效");
        }
        previous_scale = scale;
        component_count += 1;
        let component = timespan_component_micros(number, scale)?;
        if component == 0 {
            anyhow::bail!("TimeoutStopUSec 不允许零时长分量");
        }
        micros = micros.checked_add(component).context("TimeoutStopUSec 超出可表示范围")?;
    }
    if component_count == 0 {
        anyhow::bail!("TimeoutStopUSec 缺少时间分量");
    }
    if micros == 0 {
        anyhow::bail!("TimeoutStopUSec 必须大于零");
    }
    Ok(Duration::from_micros(micros))
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        sync::OnceLock,
        time::Duration,
    };

    use super::{
        ManagedRole, Systemctl, UnitState, environment_config_file, parse_show,
        require_config_binding, stop_timeout, validate_unit,
    };
    use crate::cli::UnitArgs;

    /// 按 unit 名称决定行为的假 systemctl：ok 返回完整状态，fail 非零退出，big 输出超限，
    /// bin 输出非 UTF-8。进程内只写一次，避免并发写入后立即执行触发 ETXTBSY。
    fn fake_systemctl() -> &'static Path {
        static SCRIPT: OnceLock<PathBuf> = OnceLock::new();
        SCRIPT.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("auction-systemd-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).expect("建立目录");
            let path = dir.join("systemctl");
            let body = r#"#!/bin/sh
for last; do :; done
case "$last" in
  big.service) head -c 70000 /dev/zero; exit 0;;
  bin.service) printf '\377'; exit 0;;
  fail.service)
    if [ "$2" = "--property=TimeoutStopUSec" ]; then echo infinity; exit 0; fi
    echo "boom first line" >&2; echo "second line" >&2; exit 3;;
esac
if [ "$1" = show ] && [ "$2" = "--property=TimeoutStopUSec" ]; then echo "1min 30s"; exit 0; fi
if [ "$1" = show ]; then
  printf 'LoadState=loaded\nActiveState=active\nSubState=running\nMainPID=42\nInvocationID=abc\nUser=auction\nDynamicUser=no\nEnvironment=A=1 AUCTION_CONFIG_FILE=/etc/auction/worker.toml\n'
fi
exit 0
"#;
            fs::write(&path, body).expect("写入脚本");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("设置权限");
            path
        })
    }

    fn unit_args(systemctl: &Path, units: [&str; 3]) -> UnitArgs {
        UnitArgs {
            systemctl: systemctl.to_path_buf(),
            state_dir: PathBuf::from("/nonexistent"),
            worker_unit: units[0].to_owned(),
            admin_unit: units[1].to_owned(),
            public_unit: units[2].to_owned(),
        }
    }

    fn state(load: &str, active: &str, pid: u32) -> UnitState {
        UnitState {
            load_state: load.to_owned(),
            active_state: active.to_owned(),
            sub_state: "x".to_owned(),
            main_pid: pid,
            invocation_id: "id".to_owned(),
            user: String::new(),
            dynamic_user: false,
            config_file: None,
        }
    }

    /// unit 名称闭集拒绝空基名与模板：它们能通过 `show`，却只会在停机后的 `start` 才失败。
    #[test]
    fn unit_names_reject_empty_bases_and_templates() {
        for valid in ["auction-worker.service", "auction@blue.service"] {
            validate_unit(valid).expect(valid);
        }
        for invalid in [
            ".service",
            "-worker.service",
            "auction@.service",
            "auction@a@b.service",
            "worker.socket",
            "worker",
            "/opt/worker.service",
        ] {
            assert!(validate_unit(invalid).is_err(), "{invalid}");
        }
        assert!(validate_unit(&format!("{}.service", "a".repeat(250))).is_err());
        assert!(validate_unit("bad name.service").is_err());
    }

    #[test]
    fn roles_start_worker_first_and_unit_states_classify_transitions() {
        let names: Vec<_> = ManagedRole::START_ORDER.iter().map(|role| role.name()).collect();
        assert_eq!(names, ["worker", "admin", "public"]);
        // running 要求已装载、active 且有主进程；stopped 不把转换中的状态当作已停止。
        assert!(state("loaded", "active", 7).running());
        assert!(!state("loaded", "active", 0).running());
        assert!(!state("not-found", "active", 7).running());
        for (load, active, stopped) in [
            ("loaded", "inactive", true),
            ("loaded", "failed", true),
            ("not-found", "inactive", true),
            ("not-found", "active", false),
            ("not-found", "deactivating", false),
            ("loaded", "activating", false),
            ("loaded", "deactivating", false),
            ("loaded", "active", false),
        ] {
            assert_eq!(state(load, active, 0).stopped(), stopped, "{load}/{active}");
        }
    }

    #[test]
    fn show_output_requires_complete_state_and_valid_pid() {
        let full = "LoadState=loaded\nActiveState=active\nSubState=running\nMainPID=42\n\
                    InvocationID=abc\nUser=auction\nDynamicUser=yes\n\
                    Environment=AUCTION_CONFIG_FILE=/etc/w.toml\nIgnored\nOther=1\n";
        let parsed = parse_show(full).expect("完整输出");
        assert!(parsed.running() && parsed.dynamic_user);
        assert_eq!((parsed.user.as_str(), parsed.main_pid), ("auction", 42));
        assert_eq!(parsed.config_file.as_deref(), Some(Path::new("/etc/w.toml")));

        // 已停止的 unit 允许 MainPID=0 与空 InvocationID。
        let stopped =
            "LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=0\nInvocationID=\n";
        assert!(parse_show(stopped).expect("停止状态").stopped());

        for (name, output) in [
            ("缺 LoadState", "ActiveState=active\nSubState=r\nMainPID=1\nInvocationID=a\n"),
            ("缺 SubState", "LoadState=loaded\nActiveState=inactive\nMainPID=0\nInvocationID=\n"),
            ("缺 MainPID", "LoadState=loaded\nActiveState=inactive\nSubState=d\nInvocationID=\n"),
            ("缺 InvocationID", "LoadState=loaded\nActiveState=inactive\nSubState=d\nMainPID=0\n"),
            (
                "PID 非数字",
                "LoadState=loaded\nActiveState=active\nSubState=r\nMainPID=x\nInvocationID=a\n",
            ),
            (
                "active 无主进程",
                "LoadState=loaded\nActiveState=active\nSubState=r\nMainPID=0\nInvocationID=a\n",
            ),
            (
                "active 无调用 ID",
                "LoadState=loaded\nActiveState=active\nSubState=r\nMainPID=3\nInvocationID=\n",
            ),
            ("空输出", ""),
        ] {
            assert!(parse_show(output).is_err(), "{name}");
        }
    }

    #[test]
    fn environment_parser_extracts_last_config_file_and_fails_closed() {
        let path = |value| environment_config_file(value).map(|path| path.display().to_string());
        for (input, expected) in [
            ("A=1 AUCTION_CONFIG_FILE=/etc/a.toml", Some("/etc/a.toml")),
            ("AUCTION_CONFIG_FILE=/old AUCTION_CONFIG_FILE=/new", Some("/new")),
            (r#""AUCTION_CONFIG_FILE=/etc/my dir/a.toml" B=2"#, Some("/etc/my dir/a.toml")),
            (r"AUCTION_CONFIG_FILE=/etc/my\sdir\t\n\r", Some("/etc/my dir\t\n\r")),
            (r#"AUCTION_CONFIG_FILE=/etc/\x41\\\""#, Some("/etc/A\\\"")),
            ("  AUCTION_CONFIG_FILE=/x   ", Some("/x")),
            ("FOO=1", None),
            ("", None),
            // 未闭合引号、未知转义、不完整十六进制转义、引号后紧跟字符均失败关闭。
            (r#""AUCTION_CONFIG_FILE=/x"#, None),
            (r"AUCTION_CONFIG_FILE=/x\q", None),
            (r"AUCTION_CONFIG_FILE=/x\x4", None),
            (r"AUCTION_CONFIG_FILE=/x\xZZ", None),
            (r#""a"b"#, None),
            (r#""a"\s"#, None),
            ("AUCTION_CONFIG_FILE=/x\\", None),
            (r#"A"B"#, None),
        ] {
            assert_eq!(path(input).as_deref(), expected, "{input}");
        }
    }

    #[test]
    fn stop_timeout_accepts_finite_exact_spans_only() {
        for (input, micros) in [
            ("1min 30s", 90_000_000),
            ("  45s\n", 45_000_000),
            ("1.5s", 1_500_000),
            ("0.5s", 500_000),
            ("500ms", 500_000),
            ("10µs", 10),
            ("10us", 10),
            ("1d 2h 3min 4s 5ms 6us", 86_400_000_000 + 7_200_000_000 + 180_000_000 + 4_005_006),
            ("1.25min", 75_000_000),
        ] {
            assert_eq!(stop_timeout(input).expect(input), Duration::from_micros(micros), "{input}");
        }
        let too_long = format!("1s{}1ms", " ".repeat(130));
        for input in [
            "",
            "   ",
            "infinity",
            "30",
            "1x",
            "s",
            "30s 1min",
            "30s 30s",
            "0s",
            "1min 0s",
            "1.s",
            "1.0000001s",
            "1.5us",
            "1.5a",
            "0.0s",
            "18446744073709551615d",
            "18446744073709551615us 1us",
            too_long.as_str(),
        ] {
            assert!(stop_timeout(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn config_binding_requires_same_canonical_file() {
        let dir = std::env::temp_dir().join(format!("auction-binding-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("目录");
        let real = dir.join("worker.toml");
        let other = dir.join("admin.toml");
        fs::write(&real, "").expect("写入");
        fs::write(&other, "").expect("写入");
        let link = dir.join("link.toml");
        std::os::unix::fs::symlink(&real, &link).expect("符号链接");

        let mut unit = state("loaded", "active", 1);
        // 未设置 Environment 失败关闭。
        assert!(require_config_binding(ManagedRole::Worker, &unit, &real).is_err());
        // 符号链接与规范路径指向同一文件时通过。
        unit.config_file = Some(link);
        require_config_binding(ManagedRole::Worker, &unit, &real).expect("同一文件");
        unit.config_file = Some(other);
        let error = require_config_binding(ManagedRole::Admin, &unit, &real).expect_err("不同文件");
        assert!(format!("{error:#}").contains("不一致"));
        unit.config_file = Some(PathBuf::from("worker.toml"));
        let error =
            require_config_binding(ManagedRole::Worker, &unit, &real).expect_err("相对路径");
        assert!(format!("{error:#}").contains("绝对路径"));
        unit.config_file = Some(dir.join("missing.toml"));
        assert!(require_config_binding(ManagedRole::Worker, &unit, &real).is_err());
        unit.config_file = Some(real);
        assert!(require_config_binding(ManagedRole::Worker, &unit, &dir.join("gone")).is_err());
        fs::remove_dir_all(&dir).expect("清理");
    }

    #[test]
    fn systemctl_new_validates_binary_and_distinct_units() {
        let script = fake_systemctl();
        let good = ["a.service", "b.service", "c.service"];
        let systemctl = Systemctl::new(&unit_args(script, good)).expect("合法参数");
        assert_eq!(systemctl.unit(ManagedRole::Worker), "a.service");
        assert_eq!(systemctl.unit(ManagedRole::Admin), "b.service");
        assert_eq!(systemctl.unit(ManagedRole::Public), "c.service");

        let plain = script.with_file_name("plain");
        fs::write(&plain, "").expect("写入");
        for (name, args) in [
            ("相对路径", unit_args(Path::new("systemctl"), good)),
            ("不存在", unit_args(Path::new("/nonexistent/systemctl"), good)),
            ("无执行权限", unit_args(&plain, good)),
            ("目录", unit_args(script.parent().expect("父目录"), good)),
            ("重复 unit", unit_args(script, ["a.service", "b.service", "a.service"])),
            ("相邻重复", unit_args(script, ["a.service", "a.service", "c.service"])),
            ("非法 unit", unit_args(script, ["a.service", "-b.service", "c.service"])),
        ] {
            assert!(Systemctl::new(&unit_args_clone(&args)).is_err(), "{name}");
        }
    }

    fn unit_args_clone(args: &UnitArgs) -> UnitArgs {
        args.clone()
    }

    #[tokio::test]
    async fn systemctl_calls_are_bounded_and_report_failures() {
        let script = fake_systemctl();
        let ok = Systemctl::new(&unit_args(script, ["ok.service", "fail.service", "big.service"]))
            .expect("构造");
        let state = ok.show(ManagedRole::Worker).await.expect("读取状态");
        assert!(state.running());
        assert_eq!(state.config_file.as_deref(), Some(Path::new("/etc/auction/worker.toml")));
        ok.start(ManagedRole::Worker).await.expect("启动");
        ok.stop(ManagedRole::Worker).await.expect("停止");

        // 非零退出只回显 stderr 首行。
        let error = ok.start(ManagedRole::Admin).await.expect_err("启动失败");
        let text = format!("{error:#}");
        assert!(text.contains("boom first line") && !text.contains("second line"), "{text}");
        assert!(ok.show(ManagedRole::Admin).await.is_err());
        // 无限停止超时在发出 stop 前就拒绝。
        let error = ok.stop(ManagedRole::Admin).await.expect_err("无限超时");
        assert!(format!("{error:#}").contains("有限时长"));
        // 超过有界读取上限失败关闭。
        let error = ok.show(ManagedRole::Public).await.expect_err("输出超限");
        assert!(format!("{error:#}").contains("有界读取上限"));

        let utf = Systemctl::new(&unit_args(script, ["bin.service", "b.service", "c.service"]))
            .expect("构造");
        let error = utf.start(ManagedRole::Worker).await.expect_err("非 UTF-8");
        assert!(format!("{error:#}").contains("UTF-8"));
    }
}
