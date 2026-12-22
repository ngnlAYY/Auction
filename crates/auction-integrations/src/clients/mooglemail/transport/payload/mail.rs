//! 普通 MoogleMail delivery payload 的安全校验。

use auction_application::delivery::{DeliveryTransportError, DeliveryWorkClaim};
use auction_application::mail::{
    MailDeliveryOperation, MailDeliveryOrigin, MailDeliveryShape, MailNotificationTemplate,
};
use serde::Deserialize;

use crate::clients::mooglemail::MoogleMailWorld;
use crate::clients::mooglemail::protocol::valid_line;
use crate::clients::mooglemail::transport::{
    MAIL_DELIVERY_SCHEMA_VERSION, MailDeliveryPayload, invalid_payload,
};
use crate::safe_diagnostics;

/// 通知类投递的 `origin_kind` 闭集，取自应用层的投递来源闭集：解码、发送分派与投递可用性闸门
/// （`DeliveryTransport::available`）都用本函数，新增来源只改应用层闭集；漏列会把已入队的通知
/// 判为 invalid_payload 永久失败。
pub(crate) fn is_notification_origin(origin_kind: &str) -> bool {
    notification_origin(origin_kind).is_some()
}

/// 寄售处置的载荷只由处置工作按工作行读取，不走通用投递；这里把它与表外来源一并排除。
fn notification_origin(origin_kind: &str) -> Option<MailDeliveryOrigin> {
    MailDeliveryOrigin::from_name(origin_kind)
        .filter(|origin| *origin != MailDeliveryOrigin::ConsignmentDisposition)
}

pub(crate) fn decode_payload(
    claim: &DeliveryWorkClaim,
) -> Result<(MailDeliveryPayload, MoogleMailWorld), DeliveryTransportError> {
    // 不变量 6：寄售处置误入通用投递时失败关闭，绝不据此发出领取或退回。
    let Some(origin) = notification_origin(&claim.origin_kind) else {
        return Err(invalid_payload());
    };
    if claim.delivery_id.is_nil()
        || !valid_line(&claim.recipient, 256, false)
        || !valid_line(&claim.origin_id, 512, false)
    {
        return Err(invalid_payload());
    }
    let payload = MailDeliveryPayload::deserialize(&claim.payload).map_err(
        safe_diagnostics::error_map("mail_delivery", "decode_mail_payload", invalid_payload),
    )?;
    let operation =
        MailDeliveryOperation::from_name(&payload.operation).ok_or_else(invalid_payload)?;
    let template = match payload.template.as_deref() {
        Some(name) => Some(MailNotificationTemplate::from_name(name).ok_or_else(invalid_payload)?),
        None => None,
    };
    // 来源 × 操作、资产、模板字段与来源身份只查应用层统一判定，和入队校验、资产冲突排除同一
    // 口径；表外模板与任一越界字段都判为无效载荷。
    let shape = MailDeliveryShape {
        origin,
        operation,
        command_id: claim.command_id,
        origin_id: &claim.origin_id,
        world: &payload.world,
        external_mail_id: &payload.external_mail_id,
        template,
        result_code: payload.result_code.as_deref(),
        user_key_user_id: payload.user_key_user_id,
        body: payload.body.as_deref(),
        credits: payload.credits,
        cod: payload.cod,
        attachment_ids: &payload.attachment_ids,
    };
    if payload.schema_version != MAIL_DELIVERY_SCHEMA_VERSION || !shape.admits() {
        return Err(invalid_payload());
    }
    let world = MoogleMailWorld::parse(&payload.world).ok_or_else(invalid_payload)?;
    Ok((payload, world))
}

#[cfg(test)]
mod tests {
    use auction_application::core::RequestHash;
    use auction_application::delivery::DeliveryWorkClaim;
    use auction_time::Timestamp;
    use serde_json::json;
    use uuid::Uuid;

    use super::decode_payload;

    fn claim(
        origin_kind: &str,
        origin_id: String,
        payload: serde_json::Value,
    ) -> DeliveryWorkClaim {
        let now = Timestamp::now();
        DeliveryWorkClaim {
            delivery_id: Uuid::new_v4(),
            command_id: Uuid::new_v4(),
            request_hash: RequestHash::new([7; 32]),
            origin_kind: origin_kind.to_owned(),
            origin_id,
            recipient: "FixtureBot".to_owned(),
            payload,
            lease_token: Uuid::new_v4(),
            lease_until: now,
            fencing_version: 7,
            attempt_count: 0,
            worker_id: "fixture-worker".to_owned(),
            claimed_at: now,
            created_at: now,
        }
    }

    #[test]
    fn intake_take_payload_decodes() {
        let payload = json!({
            "schema_version": 1,
            "operation": "take",
            "world": "main",
            "external_mail_id": "4242",
            "template": null,
            "result_code": null,
            "body": null,
            "user_key_user_id": null,
            "credits": 0,
            "cod": 0,
            "attachment_ids": ["900000001"]
        });
        let claim = claim("mail_intake", "main:4242:take".to_owned(), payload);
        assert!(decode_payload(&claim).is_ok());
    }

    /// 不变量 6：寄售处置来源一律被通用解码拒绝，即使载荷是通用投递的合法形状。
    #[test]
    fn consignment_disposition_origin_is_rejected() {
        let decision_id = Uuid::new_v4();
        let work_id = Uuid::new_v4();
        let origin_id = format!("consignment:{decision_id}:{work_id}");
        for schema_version in [1, 2] {
            let payload = json!({
                "schema_version": schema_version,
                "operation": "take",
                "world": "main",
                "external_mail_id": "4242",
                "template": null,
                "result_code": null,
                "body": null,
                "user_key_user_id": null,
                "credits": 0,
                "cod": 0,
                "attachment_ids": ["900000001"]
            });
            let claim = claim("consignment_disposition", origin_id.clone(), payload);
            assert!(decode_payload(&claim).is_err(), "schema {schema_version}");
        }
    }
}
