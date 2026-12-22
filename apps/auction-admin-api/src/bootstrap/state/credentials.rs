//! 三个数据密钥域各自需要的 Admin 端口装配：装备收件、用户登录 key 与外部凭据。密钥环缺失时
//! 对应端口不装配。

use std::sync::Arc;

use anyhow::Context;
use auction_application::admin::{
    AdminCredentialCheckPort, AdminCredentialCheckService, AdminCredentialOpener,
    AdminCredentialPort, AdminCredentialService, AdminIntakePort, AdminIntakeService,
    AdminUserPort, AdminUserService,
};
use auction_config::{AppConfig, ConsignmentActivation, DataKeyDomain};
use auction_integrations::{
    ConsignmentReservationCrypto, CredentialSealer, CredentialVerifier, EquipmentKeySealer,
    MoogleMailLoginKeyIssuer, MoogleMailLoginKeyReader, build_keyring,
    consignment_reservation_crypto,
};
use auction_storage::DatabaseStore;

use super::super::config;
use super::database::SystemClock;

/// 装备域密钥环存在时装配收件端口。
pub(super) fn intake_port(
    config: &AppConfig,
    store: &Arc<DatabaseStore>,
) -> anyhow::Result<Option<Arc<dyn AdminIntakePort>>> {
    let equipment_keyring =
        build_keyring(DataKeyDomain::Equipment, config.data_key_inputs(DataKeyDomain::Equipment))
            .context("Admin equipment 域数据密钥配置无效")?;
    Ok(match equipment_keyring {
        Some(keyring) => {
            // URL 来源经 Worker control 执行；Admin 不持有 Cookie、HTTP 客户端或第二套
            // 请求限速器。socket 路径无效时装配明确不可用的端口，不回退到本地直连。
            // 构造失败（socket 路径非法或 client 构建失败）时本进程永久不可用，必须留下
            // 日志线索，否则运维会把 URL 来源误判为“暂时不可用”而不是配置错误。
            let remote: Arc<dyn auction_application::operations::WorkerRemoteReadPort> =
                match auction_integrations::WorkerRemoteReadClient::new(
                    config.worker_control_socket_path(),
                    std::time::Duration::from_secs(
                        auction_application::operations::WORKER_REMOTE_READ_TIMEOUT_SECONDS,
                    ),
                ) {
                    Ok(client) => Arc::new(client),
                    Err(error) => {
                        tracing::warn!(
                            error = %error,
                            "装配 Worker URL 来源读取端口失败，按永久不可用处理"
                        );
                        Arc::new(auction_application::operations::UnavailableWorkerRemoteRead)
                    }
                };
            let source = auction_integrations::WorkerEquipmentSourceReader::new(remote);
            let sealer = EquipmentKeySealer::new(Arc::clone(keyring.current()));
            let intake: Arc<dyn AdminIntakePort> = Arc::new(AdminIntakeService::new(
                Arc::clone(store),
                Arc::new(source),
                Arc::new(sealer),
                Arc::new(SystemClock),
                config::admin_intake_policy(config),
            ));
            Some(intake)
        }
        None => None,
    })
}

/// 用户登录域密钥环存在时装配用户端口。
pub(super) fn user_port(
    config: &AppConfig,
    store: &Arc<DatabaseStore>,
) -> anyhow::Result<Option<Arc<dyn AdminUserPort>>> {
    let user_login_keyring =
        build_keyring(DataKeyDomain::UserLogin, config.data_key_inputs(DataKeyDomain::UserLogin))
            .context("Admin user_login 域数据密钥配置无效")?;
    let users: Option<Arc<dyn AdminUserPort>> = match user_login_keyring {
        Some(keyring) => {
            let issuer = Arc::new(MoogleMailLoginKeyIssuer::new(Arc::clone(keyring.current())));
            let opener =
                Arc::new(MoogleMailLoginKeyReader::new(Arc::clone(store), Arc::clone(&keyring)));
            Some(Arc::new(AdminUserService::new(Arc::clone(store), issuer, opener)))
        }
        None => None,
    };
    Ok(users)
}

/// 凭据域密钥环决定的端口与预约码密码。
pub(super) struct CredentialPorts {
    pub(super) credentials: Option<Arc<dyn AdminCredentialPort>>,
    pub(super) check: Option<Arc<dyn AdminCredentialCheckPort>>,
    pub(super) deposit_crypto: Option<Arc<ConsignmentReservationCrypto>>,
}

pub(super) fn credential_ports(
    config: &AppConfig,
    activation: ConsignmentActivation,
    store: &Arc<DatabaseStore>,
) -> anyhow::Result<CredentialPorts> {
    let mut credential_check: Option<Arc<dyn AdminCredentialCheckPort>> = None;
    let credential_keyring =
        build_keyring(DataKeyDomain::Credential, config.data_key_inputs(DataKeyDomain::Credential))
            .context("Admin credential 域数据密钥配置无效")?;
    // 不变量 7：与 Admin 凭据服务复用同一份密钥环；激活后缺失即拒绝启动，未激活时忽略密钥环，
    // 不回显密钥材料。
    let deposit_crypto = consignment_reservation_crypto(
        activation == ConsignmentActivation::Enabled,
        credential_keyring.clone(),
    )?;
    let credentials: Option<Arc<dyn AdminCredentialPort>> = match credential_keyring {
        Some(keyring) => {
            let sealer = Arc::new(CredentialSealer::new(Arc::clone(&keyring)));
            let acquirer = Arc::new(
                auction_integrations::CredentialAcquirer::production(Arc::clone(keyring.current()))
                    .context("初始化凭据获取客户端失败")?,
            );
            let opener: Arc<dyn AdminCredentialOpener> = sealer.clone();
            // 邮件 Cookie 的在线检查经 Worker control 交给 Worker 执行，与邮件循环共用同账号在途锁和
            // 账号忙熔断；socket 路径无效时装配明确不可用的端口，不回退为 Admin 直连。
            // 构造失败时同样按永久不可用处理并要求人工修正配置；不要静默吞掉原因。
            let mail_check: Arc<
                dyn auction_application::operations::WorkerMailCredentialCheckPort,
            > = match auction_integrations::WorkerRemoteReadClient::new(
                config.worker_control_socket_path(),
                std::time::Duration::from_secs(
                    auction_application::operations::WORKER_MAIL_CREDENTIAL_CHECK_TIMEOUT_SECONDS,
                ),
            ) {
                Ok(client) => Arc::new(client),
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        "装配 Worker 邮件凭据在线检查端口失败，按永久不可用处理"
                    );
                    Arc::new(auction_application::operations::UnavailableWorkerMailCredentialCheck)
                }
            };
            let verifier = Arc::new(
                CredentialVerifier::production(opener, mail_check)
                    .context("初始化凭据检查客户端失败")?,
            );
            credential_check = Some(Arc::new(AdminCredentialCheckService::new(
                Arc::clone(store),
                verifier,
                Arc::new(SystemClock),
            )));
            Some(Arc::new(AdminCredentialService::new(Arc::clone(store), sealer, acquirer)))
        }
        None => None,
    };
    Ok(CredentialPorts { credentials, check: credential_check, deposit_crypto })
}
