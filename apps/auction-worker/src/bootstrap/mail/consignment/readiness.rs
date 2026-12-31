//! 寄售收件就绪心跳的运行时输入读取。

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use auction_application::consignment::{MailEvidenceSessionDraft, MailReadinessPolicy};
use auction_application::core::RequestHash;
use auction_application::runtime_switches::RuntimeSwitches;
use auction_config::{AppConfig, MoogleMailWorldConfig};
use auction_integrations::mooglemail::{
    CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION, MoogleMailGateway, MoogleMailWorld,
};
use auction_jobs::consignment::{MailEvidenceReadinessRuntime, MailEvidenceSessionSource};
use auction_storage::DatabaseStore;
use tokio::sync::OnceCell;

/// 单次认证会话读取的上限；启动期按世界均分，运行期重读沿用整额。
const SESSION_READ_BUDGET: Duration = Duration::from_secs(30);

struct GatewaySessionSource {
    gateway: Arc<MoogleMailGateway>,
    world: MoogleMailWorld,
    switches: RuntimeSwitches,
}

impl GatewaySessionSource {
    async fn read(&self, budget: Duration) -> Option<MailEvidenceSessionDraft> {
        match self.gateway.readiness_session(self.world, Instant::now() + budget).await {
            Ok(session) => Some(session),
            Err(error) => {
                tracing::warn!(
                    world_id = self.world.as_str(),
                    failure_code = error.category.as_str(),
                    "寄售收件就绪会话读取失败，该世界暂不就绪，稍后重读"
                );
                None
            }
        }
    }
}

impl MailEvidenceSessionSource for GatewaySessionSource {
    fn read_session(
        &self,
    ) -> Pin<Box<dyn Future<Output = Option<MailEvidenceSessionDraft>> + Send + '_>> {
        Box::pin(async move {
            // 主动暂停外部访问期间不发起补读，解除后由下一间隔继续。
            if self.switches.external_access_paused() {
                return None;
            }
            self.read(SESSION_READ_BUDGET).await
        })
    }
}

/// 为已装配 gateway 的世界读取认证会话并生成就绪心跳输入。
///
/// 读取失败时该世界保持未就绪，由心跳循环重读；读取器本身仍已装配，存量处置继续由调用方判定。
pub async fn readiness_runtimes(
    config: &AppConfig,
    store: Arc<DatabaseStore>,
    gateways: &HashMap<MoogleMailWorld, Arc<MoogleMailGateway>>,
    switches: &RuntimeSwitches,
) -> Vec<MailEvidenceReadinessRuntime> {
    let mut runtimes = Vec::new();
    let worlds = config.worker.mooglemail.configured_worlds();
    let proof_signing_ready = config.consignment_proof_signing_key_ring().is_some();
    // 启动期共用一个读取上限并按候选世界均分：前一个世界的网络超时不得耗尽后面世界的预算。
    let per_world = SESSION_READ_BUDGET / u32::try_from(worlds.len().max(1)).unwrap_or(1);
    for world_config in worlds {
        let Some(world) = MoogleMailWorld::parse(&world_config.world_id) else { continue };
        let Some(gateway) = gateways.get(&world) else { continue };
        let source =
            GatewaySessionSource { gateway: gateway.clone(), world, switches: switches.clone() };
        let session = OnceCell::new_with(source.read(per_world).await);
        let policy = build_readiness_policy(&world_config, proof_signing_ready);
        if policy.detail_ready && !proof_signing_ready {
            tracing::warn!(
                world_id = world.as_str(),
                "未配置寄售处置证明签名密钥，该世界收件 Take 与 Return 保持未就绪"
            );
        }
        runtimes.push(MailEvidenceReadinessRuntime {
            store: store.clone(),
            session,
            session_source: Arc::new(source),
            policy,
            valid_for_seconds: 120,
        });
    }
    runtimes
}

/// 根据世界的发件人白名单与处置证明签名密钥环装配状态生成就绪策略。
///
/// 保护不变量 6：必须同时满足 `detail_ready` 与已装配处置证明签名密钥环，才开启
/// `take_ready` / `return_ready` 并登记已签收验证器版本；缺签名密钥时保持 false，
/// 避免远端 Take 后因无法验签而被迫隔离。
fn build_readiness_policy(
    world_config: &MoogleMailWorldConfig,
    proof_signing_ready: bool,
) -> MailReadinessPolicy {
    let allowlist_mode =
        if world_config.sender_allowlist_disabled { "disabled" } else { "enforced" }.to_owned();
    let allowed_senders = world_config.sender_allowlist.clone();
    // 空白名单且未显式放行所有人时，邮箱读取器拒绝读取任何详情；就绪心跳必须同样失败关闭。
    let detail_ready = world_config.sender_allowlist_disabled || !allowed_senders.is_empty();
    let disposition_ready = detail_ready && proof_signing_ready;
    let validator_versions = if disposition_ready {
        vec![CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION.to_owned()]
    } else {
        Vec::new()
    };
    MailReadinessPolicy {
        policy_digest: readiness_policy_digest(
            &allowlist_mode,
            &allowed_senders,
            &validator_versions,
            detail_ready,
            disposition_ready,
        ),
        allowlist_mode,
        allowed_senders,
        validator_versions,
        detail_ready,
        take_ready: disposition_ready,
        return_ready: disposition_ready,
    }
}

fn readiness_policy_digest(
    allowlist_mode: &str,
    allowed_senders: &[String],
    validator_versions: &[String],
    detail_ready: bool,
    disposition_ready: bool,
) -> [u8; 32] {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"auction/consignment/mail-readiness-policy/v2\0");
    bytes.extend_from_slice(&(allowlist_mode.len() as u64).to_be_bytes());
    bytes.extend_from_slice(allowlist_mode.as_bytes());
    bytes.extend_from_slice(&(allowed_senders.len() as u64).to_be_bytes());
    for sender in allowed_senders {
        bytes.extend_from_slice(&(sender.len() as u64).to_be_bytes());
        bytes.extend_from_slice(sender.as_bytes());
    }
    bytes.extend_from_slice(&(validator_versions.len() as u64).to_be_bytes());
    for version in validator_versions {
        bytes.extend_from_slice(&(version.len() as u64).to_be_bytes());
        bytes.extend_from_slice(version.as_bytes());
    }
    bytes.push(u8::from(detail_ready));
    bytes.push(u8::from(disposition_ready));
    RequestHash::from_canonical_bytes(&bytes).as_bytes()
}

#[cfg(test)]
mod tests {
    use auction_application::consignment::CONSIGNMENT_PURCHASE_VALIDATORS_SIGNED;
    use auction_config::MoogleMailWorldConfig;
    use auction_integrations::mooglemail::{
        CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION,
        CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION, CONSIGNMENT_PARSER_VERSION,
    };

    use super::build_readiness_policy;

    fn world(allowlist_disabled: bool, senders: Vec<&str>) -> MoogleMailWorldConfig {
        MoogleMailWorldConfig {
            world_id: "main".to_owned(),
            mailbox_key: "mooglemail:main".to_owned(),
            sender_allowlist: senders.into_iter().map(str::to_owned).collect(),
            sender_allowlist_disabled: allowlist_disabled,
        }
    }

    #[test]
    fn readiness_policy_gates_take_and_return_on_detail_and_proof_signing_key() {
        let ready = build_readiness_policy(&world(false, vec!["MoogleMail"]), true);
        assert!(ready.detail_ready);
        assert!(ready.take_ready);
        assert!(ready.return_ready);
        assert_eq!(ready.validator_versions, vec![CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION]);

        let no_key = build_readiness_policy(&world(false, vec!["MoogleMail"]), false);
        assert!(no_key.detail_ready);
        assert!(!no_key.take_ready);
        assert!(!no_key.return_ready);
        assert!(no_key.validator_versions.is_empty());
        assert_ne!(ready.policy_digest, no_key.policy_digest);

        let no_detail = build_readiness_policy(&world(false, Vec::new()), true);
        assert!(!no_detail.detail_ready);
        assert!(!no_detail.take_ready);
        assert!(!no_detail.return_ready);
        assert!(no_detail.validator_versions.is_empty());
    }

    #[test]
    fn signed_consignment_validator_versions_are_consistent_across_crates() {
        // 变更该常量前须先处理隔离追加观察命令的请求摘要（含解析器版本、命令 ID 不含）：否则
        // 已重读过的隔离此后的重检全部以 command_id_conflict 取消，初始版本的隔离不可解除。
        assert_eq!(CONSIGNMENT_PARSER_VERSION, "mooglemail-consignment-parser-v1");
        assert_eq!(
            CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION,
            "mooglemail-consignment-disposition-v1"
        );
        assert_eq!(
            CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION,
            "consignment_dispatch_collected_v2"
        );
        for version in [
            CONSIGNMENT_PARSER_VERSION,
            CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION,
            CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION,
        ] {
            assert!(!version.contains("unsigned"), "{version}");
        }
        const {
            assert!(CONSIGNMENT_PURCHASE_VALIDATORS_SIGNED.main);
            assert!(CONSIGNMENT_PURCHASE_VALIDATORS_SIGNED.isekai);
        }
    }
}
