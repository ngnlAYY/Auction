//! 多个用例共用的端口替身：预约密钥 AEAD、时钟、装备密钥封装、首派内容来源、资金预检与取锁后暂停钩子。
//!
//! 替身只给出固定、明显的假值，不连接任何外部服务。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use auction_application::admin::{AdminIntakeError, EquipmentKeySealerPort};
use auction_application::consignment::{
    ConsignmentError, ReservationSecretAad, ReservationSecretCrypto, ReservationSecretCryptoError,
    SealedReservationSecret,
};
use auction_application::core::Clock;
use auction_application::settlement::{
    ConsignmentFundingPreflight, FundingFuture, FundingPreflightFact,
};
use auction_domain::consignment::deposit::{TokenText, format_token, parse_token};
use auction_domain::consignment::funding::FundingMode;
use auction_domain::{EquipmentId, EquipmentKey, EquipmentKeyEnvelope, SettlementWorld};
use auction_storage::{
    FirstDispatchContent, FirstDispatchContentSource, FirstDispatchRequest, TestAfterLock,
    WithdrawalDispatchRequest,
};
use auction_time::Timestamp;
use tokio::sync::Notify;
use uuid::Uuid;

/// 一律失败的预约密钥 AEAD：用例不经过预约密钥的封装与打开路径。
pub struct NoCrypto;

impl ReservationSecretCrypto for NoCrypto {
    fn seal(
        &self,
        _token: &TokenText,
        _aad: ReservationSecretAad,
    ) -> Result<SealedReservationSecret, ReservationSecretCryptoError> {
        Err(ReservationSecretCryptoError)
    }

    fn open(
        &self,
        _sealed: &SealedReservationSecret,
        _aad: ReservationSecretAad,
    ) -> Result<TokenText, ReservationSecretCryptoError> {
        Err(ReservationSecretCryptoError)
    }
}

/// 明文“封装”的预约密钥 AEAD：只证明端口与真实数据库接线，不提供任何保密性。
pub struct PlainCrypto;

impl ReservationSecretCrypto for PlainCrypto {
    fn seal(
        &self,
        token: &TokenText,
        _aad: ReservationSecretAad,
    ) -> Result<SealedReservationSecret, ReservationSecretCryptoError> {
        SealedReservationSecret::new(
            token.as_str().as_bytes().to_vec(),
            [7_u8; 12],
            "test-key".to_owned(),
            "a".repeat(64),
        )
    }

    fn open(
        &self,
        sealed: &SealedReservationSecret,
        _aad: ReservationSecretAad,
    ) -> Result<TokenText, ReservationSecretCryptoError> {
        let text =
            std::str::from_utf8(sealed.ciphertext()).map_err(|_| ReservationSecretCryptoError)?;
        let token = parse_token(text).map_err(|_| ReservationSecretCryptoError)?;
        Ok(format_token(*token.as_bytes()))
    }
}

/// 墙上时钟；生产装配根同样使用系统时间。
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// 固定时钟：命令与夹具使用同一时刻，避免测试依赖进程走到下一秒。
#[derive(Clone, Copy)]
pub struct FixedClock(pub Timestamp);

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        self.0
    }
}

/// 只返回固定信封的装备密钥封装替身。
pub struct FixedSealer;

impl EquipmentKeySealerPort for FixedSealer {
    fn seal(
        &self,
        _equipment_id: EquipmentId,
        _key: &EquipmentKey,
    ) -> Result<EquipmentKeyEnvelope, AdminIntakeError> {
        Ok(EquipmentKeyEnvelope::new(
            vec![0xa1; 28],
            vec![0xb2; 12],
            "fake-data-key".into(),
            "ab".repeat(32),
        )
        .expect("固定信封"))
    }
}

/// 假首派内容来源：明显的假文本与固定摘要，标的装备就是规范装备。
pub struct FakeContent;

impl FirstDispatchContentSource for FakeContent {
    fn content(
        &self,
        request: &FirstDispatchRequest<'_>,
    ) -> Result<FirstDispatchContent, ConsignmentError> {
        Ok(FirstDispatchContent {
            template: "consignment_cod".to_owned(),
            subject: "fake subject".to_owned(),
            body_digest: [0xd1; 32],
            equipment_ids: vec![request.canonical_eid.to_owned()],
        })
    }

    fn withdrawal_content(
        &self,
        request: &WithdrawalDispatchRequest<'_>,
    ) -> Result<FirstDispatchContent, ConsignmentError> {
        Ok(FirstDispatchContent {
            template: "consignment_equipment_withdrawal".to_owned(),
            subject: "fake withdrawal subject".to_owned(),
            body_digest: [0xd2; 32],
            equipment_ids: vec![request.canonical_eid.to_owned()],
        })
    }
}

/// 资金预检替身：严格现金、UID 7001、开户边界 2026-01-02；边界来源须是用例写入的对账行。
pub struct ReadyPreflight(pub &'static str);

impl ConsignmentFundingPreflight for ReadyPreflight {
    fn preflight(&self, _world: SettlementWorld) -> FundingFuture<'_, FundingPreflightFact> {
        let ready = FundingPreflightFact::Ready {
            uid: "7001".to_owned(),
            mode: FundingMode::StrictCash,
            boundary_at: Timestamp::parse_from_rfc3339("2026-01-02T00:00:00Z").expect("夹具边界"),
            boundary_source_id: Some(Uuid::parse_str(self.0).expect("夹具来源")),
            account_version: 0,
        };
        Box::pin(async move { Ok(ready) })
    }
}

/// 取锁后停住、直到 `release` 被通知才继续开快照的钩子；`entered` 在停住时通知。
pub fn pause_hook(entered: Arc<Notify>, release: Arc<Notify>) -> Box<TestAfterLock> {
    Box::new(move || -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let (entered, release) = (entered.clone(), release.clone());
        Box::pin(async move {
            entered.notify_one();
            release.notified().await;
        })
    })
}
