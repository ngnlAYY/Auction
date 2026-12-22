//! 固定楼层未知写入的只读证明与写前意图登记守卫。
//!
//! 证明只读回远端，比较沿用 `ForumReadPost::matches`（正文加首帖标题/描述元数据），
//! 不另造摘要；存储层只存取意图文本，判定全部在这里完成。

use std::sync::atomic::{AtomicBool, Ordering};

use auction_application::core::{ApplicationError, Clock};
use auction_application::forum::{
    ForumFixedPostContents, ForumReadPost, ForumRemoteError, ForumRenderedPost,
    ForumRenderedThread, ForumReplyTopic, ForumTopicMetadata,
};

use super::super::ForumReplyRuntime;

/// 写入可能已发出但远端内容无法证明：不重试，等只读证明或人工处理。
pub(super) fn write_unknown() -> ApplicationError {
    ForumRemoteError::new("write_unknown", false, true).into()
}

/// 一个固定楼层的候选内容，按优先级排列：本轮渲染、库镜像、写前意图（缺失时不参与）。
/// 意图缺失指旧版标记、续页数不符或损坏。
struct Floor<'a> {
    post_id: &'a str,
    candidates: Vec<(&'a str, Option<ForumTopicMetadata>)>,
}

fn metadata(title: &str, description: Option<&str>) -> ForumTopicMetadata {
    ForumTopicMetadata {
        title: Some(title.to_owned()),
        description: description.map(str::to_owned),
    }
}

/// 按优先级排列候选；意图缺失时只有渲染与镜像。
fn candidates<'a>(
    rendered: (&'a str, Option<ForumTopicMetadata>),
    mirror: (&'a str, Option<ForumTopicMetadata>),
    intent: Option<(&'a str, Option<ForumTopicMetadata>)>,
) -> Vec<(&'a str, Option<ForumTopicMetadata>)> {
    let mut all = vec![rendered, mirror];
    all.extend(intent);
    all
}

/// 一个楼层读回后的判定：返回与远端相等的首个候选（渲染 > 镜像 > 意图），三者皆不等为 `None`。
fn judge<'a, 'b>(
    current: &ForumReadPost,
    floor: &'b Floor<'a>,
) -> Option<&'b (&'a str, Option<ForumTopicMetadata>)> {
    floor.candidates.iter().find(|(body, meta)| current.matches(body, meta.as_ref()))
}

/// 不变量 4、6：只读逐楼层读回，先读完全部再决定；读失败原样返回、绝不当作放行。
/// 全部楼层等于本轮渲染、库镜像或写前意图之一才返回证明，否则 `write_unknown`；
/// 本函数不调用任何写端口，因此证明之前绝不发 POST。
///
/// 返回“已证明的远端内容”（逐楼层取与远端相等的那个候选），调用方必须把它与清门禁、
/// 清意图同事务落为镜像，才能保持“远端内容 ∈ {库镜像, 当前意图}”。首帖 description 不入库，
/// 返回值里保持本轮渲染值，存储层不会持久化它。
pub(super) async fn prove_write_unknown(
    runtime: &ForumReplyRuntime,
    topic: &ForumReplyTopic,
    catalog: &ForumRenderedThread,
    system_log: &ForumRenderedPost,
) -> Result<(ForumRenderedThread, ForumRenderedPost), ApplicationError> {
    // 意图的续页数与当前布局不一致时整体不用 (c)。
    let intent = topic
        .content_write_intent
        .as_ref()
        .filter(|intent| intent.continuation_bodies.len() == topic.catalog_continuation.len());
    let mut floors = vec![Floor {
        post_id: &topic.catalog_post_id,
        // 库里不保存首帖 description，镜像候选只核对标题。
        candidates: candidates(
            (&catalog.body, Some(metadata(&catalog.title, Some(&catalog.description)))),
            (&topic.catalog_body, Some(metadata(&topic.title, None))),
            intent.map(|intent| {
                (
                    intent.catalog_body.as_str(),
                    Some(metadata(&intent.title, Some(&intent.description))),
                )
            }),
        ),
    }];
    for (index, (page, previous)) in
        catalog.catalog_continuation.iter().zip(&topic.catalog_continuation).enumerate()
    {
        floors.push(Floor {
            post_id: &previous.post_id,
            candidates: candidates(
                (&page.body, None),
                (&previous.body, None),
                intent.map(|intent| (intent.continuation_bodies[index].as_str(), None)),
            ),
        });
    }
    floors.push(Floor {
        post_id: &topic.system_log_post_id,
        candidates: candidates(
            (&system_log.body, None),
            (&topic.system_log_body, None),
            intent.map(|intent| (intent.system_log_body.as_str(), None)),
        ),
    });
    let mut reads = Vec::with_capacity(floors.len());
    for floor in &floors {
        reads.push(
            runtime
                .writer
                .read_post(topic.world, topic.thread_id.clone(), floor.post_id.to_owned())
                .await?,
        );
    }
    let mut proven = Vec::with_capacity(floors.len());
    for (current, floor) in reads.iter().zip(&floors) {
        let Some(candidate) = judge(current, floor) else {
            return Err(write_unknown());
        };
        proven.push(candidate);
    }
    let mut proven = proven.into_iter();
    let mut proven_catalog = catalog.clone();
    if let Some((body, meta)) = proven.next() {
        proven_catalog.body = (*body).to_owned();
        if let Some(title) = meta.as_ref().and_then(|meta| meta.title.as_deref()) {
            proven_catalog.title = title.to_owned();
        }
    }
    for page in &mut proven_catalog.catalog_continuation {
        if let Some((body, _)) = proven.next() {
            page.body = (*body).to_owned();
        }
    }
    let mut proven_system_log = system_log.clone();
    if let Some((body, _)) = proven.next() {
        proven_system_log.body = (*body).to_owned();
    }
    Ok((proven_catalog, proven_system_log))
}

/// 写前意图登记守卫：每次固定楼层刷新在第一次编辑 POST 之前至多登记一次；镜像成功语句或暂存进度
/// 清除意图后，同一领取内的下一次刷新重新登记。
pub(super) struct WriteIntentGuard<'a> {
    clock: &'a dyn Clock,
    contents: ForumFixedPostContents,
    registered: AtomicBool,
}

impl<'a> WriteIntentGuard<'a> {
    pub(super) fn new(
        catalog: &ForumRenderedThread,
        system_log: &ForumRenderedPost,
        clock: &'a dyn Clock,
    ) -> Self {
        Self {
            clock,
            contents: ForumFixedPostContents {
                title: catalog.title.clone(),
                description: catalog.description.clone(),
                catalog_body: catalog.body.clone(),
                continuation_bodies: catalog
                    .catalog_continuation
                    .iter()
                    .map(|page| page.body.clone())
                    .collect(),
                system_log_body: system_log.body.clone(),
            },
            registered: AtomicBool::new(false),
        }
    }

    /// 不变量 4：登记在围栏下持久化后才允许发 POST；登记失败直接向上返回、不置位，
    /// 此时尚无未确认写入。意图要保留到镜像成功语句同条清除，因此镜像更新必须在全部编辑之后。
    pub(super) async fn ensure_registered(
        &self,
        runtime: &ForumReplyRuntime,
        topic: &ForumReplyTopic,
    ) -> Result<(), ApplicationError> {
        if self.registered.load(Ordering::Acquire) {
            return Ok(());
        }
        runtime
            .store
            .register_content_write_intent(topic.clone(), self.contents.clone(), self.clock.now())
            .await?;
        self.registered.store(true, Ordering::Release);
        Ok(())
    }
}
