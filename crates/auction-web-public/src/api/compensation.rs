//! Public 补偿池 HTTP DTO 与请求。

pub(crate) use auction_contracts::{
    PublicCompensationLotPageResponse as CompensationLotPage,
    PublicCompensationLotResponse as CompensationLot,
    PublicCompensationResponse as CompensationPoolPage,
    PublicCompensationRoundResponse as CompensationRound,
};

use auction_web_shared::valid_uuid;

use super::{decoder, send_get};

pub(crate) async fn fetch_compensation_pool(
    page: i64,
    page_size: i64,
) -> Result<CompensationPoolPage, String> {
    let page = page.max(1);
    let url = format!("/api/v1/compensation-pool?page={page}&page_size={page_size}");
    let response = send_get(&url).await.map_err(|error| error.code().to_owned())?;
    if !response.ok() {
        return Err(decoder::decode_error_code(response).await);
    }
    decoder::decode_compensation_pool(response).await
}

pub(crate) async fn fetch_compensation_lots(
    auction_id: String,
    page: i64,
    page_size: i64,
) -> Result<CompensationLotPage, String> {
    if !valid_uuid(&auction_id) {
        return Err("invalid_auction_id".to_owned());
    }
    let page = page.max(1);
    let url =
        format!("/api/v1/compensation-pool/{auction_id}/lots?page={page}&page_size={page_size}");
    let response = send_get(&url).await.map_err(|error| error.code().to_owned())?;
    if !response.ok() {
        return Err(decoder::decode_error_code(response).await);
    }
    decoder::decode_compensation_lots(response).await
}

#[cfg(test)]
mod tests {
    use futures_util::FutureExt;

    use super::fetch_compensation_lots;

    #[test]
    fn compensation_lots_reject_invalid_auction_id_before_fetching() {
        for invalid in ["", "not-a-uuid", "00000000-0000-0000-0000-000000000000"] {
            assert_eq!(
                fetch_compensation_lots(invalid.to_owned(), 1, 20)
                    .now_or_never()
                    .expect("无效场次应立即失败"),
                Err("invalid_auction_id".to_owned()),
                "{invalid}"
            );
        }
    }
}
