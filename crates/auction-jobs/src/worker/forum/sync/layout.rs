//! 固定楼层的顺序建立与 exact post 对账；不能覆盖抢楼或借重试移动系统日志。

use std::{borrow::Cow, sync::Arc};

use auction_application::core::ApplicationError;
use auction_application::forum::{
    ForumPostWriter, ForumPublishedLayout, ForumPublishedThread, ForumRemoteError,
    ForumRenderedPost, ForumRenderedThread, ForumTopicMetadata, ForumTopicReader,
    ForumWriteProgress, forum_catalog_marker, forum_catalog_page_marker, forum_system_log_marker,
};

pub(super) struct FixedLayoutRequest {
    pub world: auction_domain::SettlementWorld,
    pub auction_id: auction_domain::AuctionId,
    pub published: ForumPublishedThread,
    pub catalog: ForumRenderedThread,
    pub system_log: ForumRenderedPost,
    pub allow_layout_writes: bool,
    pub allow_content_update: bool,
    pub catalog_written: bool,
    pub verify_post_body: bool,
    pub legacy_thread_id: Option<String>,
    pub write_progress: ForumWriteProgress,
}

pub(super) async fn ensure_fixed_layout(
    reader: Arc<dyn ForumTopicReader>,
    writer: Arc<dyn ForumPostWriter>,
    request: FixedLayoutRequest,
) -> Result<ForumPublishedLayout, ApplicationError> {
    let FixedLayoutRequest {
        world,
        auction_id,
        published,
        catalog,
        system_log,
        allow_layout_writes,
        allow_content_update,
        mut catalog_written,
        verify_post_body,
        legacy_thread_id,
        write_progress,
    } = request;
    let mut preview = reader.fetch_topic(world, published.thread_id.clone()).await?;
    let catalog_marker = forum_catalog_marker(auction_id);
    // 请求已转移目录所有权；续页直接移动，避免额外复制整份 BBCode 正文。
    let mut replies = catalog
        .catalog_continuation
        .into_iter()
        .enumerate()
        .map(|(index, page)| (page, forum_catalog_page_marker(auction_id, index + 2)))
        .collect::<Vec<_>>();
    replies.push((system_log, forum_system_log_marker(auction_id)));

    // 先核对现存的整个固定区，再做任何写入；旧日志或用户占楼绝不能被改成装备页。
    for (index, (_, marker)) in replies.iter().enumerate() {
        if let Some(post) = preview.posts.get(index)
            && !post.post.text.contains(marker)
        {
            return Err(fixed_layout_error("fixed_layout_conflict", false));
        }
    }
    if !allow_layout_writes && replies.len() > preview.posts.len() {
        return Err(fixed_layout_error("write_authorization_required", false));
    }
    if !preview.catalog_post_text.contains(&catalog_marker) {
        if preview.catalog_post_text.contains("auction-catalog-v1:")
            || legacy_thread_id.as_deref() != Some(published.thread_id.as_str())
        {
            return Err(fixed_layout_error("fixed_layout_conflict", false));
        }
        if !allow_layout_writes {
            return Err(fixed_layout_error("write_authorization_required", false));
        }
        let proof = writer
            .edit_post(
                world,
                published.thread_id.clone(),
                preview.catalog_post_id.clone(),
                Some(ForumTopicMetadata {
                    title: Some(catalog.title.clone()),
                    description: Some(catalog.description.clone()),
                }),
                ForumRenderedPost { body: catalog.body.clone() },
                write_progress.clone(),
            )
            .await?;
        if proof.thread_id != published.thread_id || proof.post_id != preview.catalog_post_id {
            return Err(fixed_layout_error("write_unknown", true));
        }
        preview = reader.fetch_topic(world, published.thread_id.clone()).await?;
        if preview.catalog_post_id != proof.post_id
            || !preview.catalog_post_text.contains(&catalog_marker)
        {
            return Err(fixed_layout_error("write_unknown", true));
        }
        catalog_written = true;
    }
    let catalog_post_id = preview.catalog_post_id.clone();
    let verify_content = verify_post_body || allow_layout_writes;
    let policy = FixedPostPolicy {
        verify_body: verify_post_body,
        allow_update: allow_content_update,
        write_confirmed: catalog_written,
        write_progress: &write_progress,
    };
    if verify_content {
        reconcile_or_update_fixed_post(
            writer.as_ref(),
            world,
            &published.thread_id,
            &catalog_post_id,
            Some(ForumTopicMetadata {
                title: Some(catalog.title),
                description: Some(catalog.description),
            }),
            Cow::Owned(ForumRenderedPost { body: catalog.body }),
            policy,
        )
        .await?;
    }

    let mut reply_ids = Vec::with_capacity(replies.len());
    for (index, (body, marker)) in replies.iter().enumerate() {
        let (post_id, written) = if let Some(post) = preview.posts.get(index) {
            if !post.post.text.contains(marker) {
                return Err(fixed_layout_error("fixed_layout_conflict", false));
            }
            (post.post.id.clone(), false)
        } else {
            if !allow_layout_writes {
                return Err(fixed_layout_error("write_authorization_required", false));
            }
            let proof = writer
                .reply_topic(
                    world,
                    published.thread_id.clone(),
                    body.clone(),
                    write_progress.clone(),
                )
                .await?;
            if proof.thread_id != published.thread_id {
                return Err(fixed_layout_error("write_unknown", true));
            }
            let confirmed = reader.fetch_topic(world, published.thread_id.clone()).await?;
            // 新回复必须落在预定楼层；每次重新读取也复核之前已确认的完整前缀。
            if confirmed.catalog_post_id != catalog_post_id
                || !confirmed.catalog_post_text.contains(&catalog_marker)
                || reply_ids.iter().enumerate().any(|(previous, post_id)| {
                    confirmed.posts.get(previous).is_none_or(|post| {
                        &post.post.id != post_id || !post.post.text.contains(&replies[previous].1)
                    })
                })
                || confirmed.posts.get(index).is_none_or(|post| {
                    post.post.id != proof.post_id || !post.post.text.contains(marker)
                })
            {
                return Err(fixed_layout_error("fixed_layout_conflict", true));
            }
            preview = confirmed;
            (proof.post_id, true)
        };
        if post_id == catalog_post_id || reply_ids.contains(&post_id) {
            return Err(fixed_layout_error("fixed_layout_conflict", written));
        }
        // 关闭正文校验且本轮已有回执时，原校验路径直接成功，无需再复制整页正文。
        if verify_content && (verify_post_body || !written) {
            reconcile_or_update_fixed_post(
                writer.as_ref(),
                world,
                &published.thread_id,
                &post_id,
                None,
                Cow::Borrowed(body),
                FixedPostPolicy { write_confirmed: written, ..policy },
            )
            .await?;
        }
        reply_ids.push(post_id);
    }
    let system_log_post_id =
        reply_ids.pop().ok_or_else(|| fixed_layout_error("fixed_layout_conflict", false))?;
    Ok(ForumPublishedLayout {
        thread: published,
        catalog_post_id,
        catalog_continuation_post_ids: reply_ids,
        system_log_post_id,
    })
}

#[derive(Clone, Copy)]
struct FixedPostPolicy<'a> {
    verify_body: bool,
    allow_update: bool,
    /// 仅指本轮目标正文的创建/编辑/回复回执，不是历史帖子身份。
    write_confirmed: bool,
    write_progress: &'a ForumWriteProgress,
}

/// 已有远端布局证明后，按配置核对正文；任何内容更新仍须本轮人工授权。
/// 续页与日志先借用正文；只有确需编辑才取得所有权，已匹配或拒绝写入时不复制整页。
async fn reconcile_or_update_fixed_post(
    writer: &dyn ForumPostWriter,
    world: auction_domain::SettlementWorld,
    thread_id: &str,
    post_id: &str,
    metadata: Option<ForumTopicMetadata>,
    expected: Cow<'_, ForumRenderedPost>,
    policy: FixedPostPolicy<'_>,
) -> Result<(), ApplicationError> {
    if policy.verify_body {
        let observed = writer.read_post(world, thread_id.to_owned(), post_id.to_owned()).await?;
        if observed.matches(&expected.body, metadata.as_ref()) {
            return Ok(());
        }
        if policy.write_confirmed {
            // 本轮已经写过，正文证明失败不能借尚在作用域内的授权再次 POST。
            return Err(fixed_layout_error("write_unknown", true));
        }
    } else if policy.write_confirmed {
        // 本轮目标已有回执，不重复编辑刚创建、升级或补齐的固定帖。
        return Ok(());
    }
    if !policy.allow_update {
        return Err(fixed_layout_error("write_authorization_required", false));
    }
    let verification = policy.verify_body.then(|| (expected.body.clone(), metadata.clone()));
    let proof = writer
        .edit_post(
            world,
            thread_id.to_owned(),
            post_id.to_owned(),
            metadata,
            expected.into_owned(),
            policy.write_progress.clone(),
        )
        .await?;
    if proof.thread_id != thread_id || proof.post_id != post_id {
        return Err(fixed_layout_error("write_unknown", true));
    }
    if let Some((expected_body, metadata)) = verification {
        let confirmed = writer.read_post(world, thread_id.to_owned(), post_id.to_owned()).await?;
        if !confirmed.matches(&expected_body, metadata.as_ref()) {
            return Err(fixed_layout_error("write_unknown", true));
        }
    }
    Ok(())
}

fn fixed_layout_error(code: &'static str, write_started: bool) -> ApplicationError {
    ApplicationError::ForumRemote(ForumRemoteError::new(code, false, write_started))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use auction_application::admin::{
        AdminForumBidPost, AdminForumCatalog, AdminForumPost, AdminForumPreviewResult,
    };
    use auction_application::core::{ApplicationError, ApplicationFuture};
    use auction_application::forum::{
        ForumPostWriter, ForumPublishedPost, ForumPublishedThread, ForumReadPost,
        ForumRenderedPost, ForumRenderedThread, ForumTopicCursor, ForumTopicMetadata,
        ForumTopicReader, ForumTopicScan, ForumWriteProgress, forum_catalog_marker,
        forum_catalog_page_marker, forum_system_log_marker,
    };
    use auction_domain::{AuctionId, SettlementWorld};
    use uuid::Uuid;

    use super::{FixedLayoutRequest, ensure_fixed_layout};

    const THREAD: &str = "5000";
    const CATALOG_ID: &str = "100";

    fn auction() -> AuctionId {
        AuctionId::from_uuid(Uuid::from_u128(7))
    }

    #[derive(Default)]
    struct State {
        catalog_text: String,
        catalog_body: String,
        posts: Vec<(String, String)>,
        /// 写入调用日志：reply / edit:<post_id>。
        writes: Vec<String>,
    }

    /// 模拟远端论坛：按预定楼层保存正文，可注入“回执不一致”与“写入未落地”。
    #[derive(Default)]
    struct Remote {
        state: Mutex<State>,
        reply_wrong_thread: bool,
        reply_not_persisted: bool,
        edit_wrong_post: bool,
        edit_not_applied: bool,
    }

    impl ForumTopicReader for Remote {
        fn fetch_topic(
            &self,
            _world: SettlementWorld,
            _thread_id: String,
        ) -> ApplicationFuture<'_, AdminForumPreviewResult> {
            let state = self.state.lock().unwrap();
            let preview = AdminForumPreviewResult {
                catalog_post_id: CATALOG_ID.to_owned(),
                catalog_post_text: state.catalog_text.clone(),
                catalog: AdminForumCatalog {
                    categories: Vec::new(),
                    lots: Vec::new(),
                    warnings: Vec::new(),
                },
                posts: state
                    .posts
                    .iter()
                    .map(|(id, text)| AdminForumBidPost {
                        post: AdminForumPost {
                            id: id.clone(),
                            author_id: None,
                            author: None,
                            text: text.clone(),
                            edited: false,
                        },
                        commands: Vec::new(),
                        warnings: Vec::new(),
                        ignored: false,
                    })
                    .collect(),
                warnings: Vec::new(),
            };
            Box::pin(async move { Ok(preview) })
        }

        fn fetch_topic_since(
            &self,
            _world: SettlementWorld,
            _thread_id: String,
            _cursor: Option<ForumTopicCursor>,
            _fixed_through_post_number: u32,
        ) -> ApplicationFuture<'_, ForumTopicScan> {
            unreachable!("固定楼层对账只整页读取")
        }
    }

    impl ForumPostWriter for Remote {
        fn reply_topic(
            &self,
            _world: SettlementWorld,
            thread_id: String,
            body: ForumRenderedPost,
            _progress: ForumWriteProgress,
        ) -> ApplicationFuture<'_, ForumPublishedPost> {
            let mut state = self.state.lock().unwrap();
            state.writes.push("reply".to_owned());
            let post_id = format!("{}", 200 + state.posts.len());
            if !self.reply_not_persisted {
                state.posts.push((post_id.clone(), body.body));
            }
            let thread_id = if self.reply_wrong_thread { "other".to_owned() } else { thread_id };
            Box::pin(async move { Ok(ForumPublishedPost { thread_id, post_id }) })
        }

        fn edit_post(
            &self,
            _world: SettlementWorld,
            thread_id: String,
            post_id: String,
            _metadata: Option<ForumTopicMetadata>,
            body: ForumRenderedPost,
            _progress: ForumWriteProgress,
        ) -> ApplicationFuture<'_, ForumPublishedPost> {
            let mut state = self.state.lock().unwrap();
            state.writes.push(format!("edit:{post_id}"));
            if !self.edit_not_applied {
                if post_id == CATALOG_ID {
                    state.catalog_text.clone_from(&body.body);
                    state.catalog_body = body.body;
                } else if let Some(post) = state.posts.iter_mut().find(|post| post.0 == post_id) {
                    post.1 = body.body;
                }
            }
            let reported = if self.edit_wrong_post { "999".to_owned() } else { post_id };
            Box::pin(async move { Ok(ForumPublishedPost { thread_id, post_id: reported }) })
        }

        fn read_post(
            &self,
            _world: SettlementWorld,
            _thread_id: String,
            post_id: String,
        ) -> ApplicationFuture<'_, ForumReadPost> {
            let state = self.state.lock().unwrap();
            let read = if post_id == CATALOG_ID {
                ForumReadPost {
                    body: state.catalog_body.clone(),
                    metadata: Some(ForumTopicMetadata {
                        title: Some("title".to_owned()),
                        description: Some("desc".to_owned()),
                    }),
                }
            } else {
                let body = state
                    .posts
                    .iter()
                    .find(|post| post.0 == post_id)
                    .map_or_default(|post| post.1.clone());
                ForumReadPost { body, metadata: None }
            };
            Box::pin(async move { Ok(read) })
        }
    }

    fn catalog_body() -> String {
        format!("catalog {}", forum_catalog_marker(auction()))
    }

    fn page_body() -> String {
        format!("page2 {}", forum_catalog_page_marker(auction(), 2))
    }

    fn log_body() -> String {
        format!("log {}", forum_system_log_marker(auction()))
    }

    /// 远端已有首帖与给定的回复楼层。
    fn remote(posts: &[(&str, String)]) -> Remote {
        let remote = Remote::default();
        {
            let mut state = remote.state.lock().unwrap();
            state.catalog_text = catalog_body();
            state.catalog_body = catalog_body();
            state.posts = posts.iter().map(|(id, text)| ((*id).to_owned(), text.clone())).collect();
        }
        remote
    }

    fn request(with_page: bool) -> FixedLayoutRequest {
        FixedLayoutRequest {
            world: SettlementWorld::Main,
            auction_id: auction(),
            published: ForumPublishedThread {
                board_id: 1,
                thread_id: THREAD.to_owned(),
                thread_url: "https://forums.example/t/5000".to_owned(),
            },
            catalog: ForumRenderedThread {
                title: "title".to_owned(),
                description: "desc".to_owned(),
                reconciliation_titles: Vec::new(),
                body: catalog_body(),
                catalog_continuation: if with_page {
                    vec![ForumRenderedPost { body: page_body() }]
                } else {
                    Vec::new()
                },
            },
            system_log: ForumRenderedPost { body: log_body() },
            allow_layout_writes: false,
            allow_content_update: false,
            catalog_written: false,
            verify_post_body: false,
            legacy_thread_id: None,
            write_progress: ForumWriteProgress::default(),
        }
    }

    async fn run(
        remote: &Arc<Remote>,
        request: FixedLayoutRequest,
    ) -> Result<auction_application::forum::ForumPublishedLayout, (&'static str, bool)> {
        ensure_fixed_layout(remote.clone(), remote.clone(), request).await.map_err(|error| {
            match error {
                ApplicationError::ForumRemote(error) => {
                    assert!(!error.retryable(), "固定布局错误不可自动重试");
                    (error.code(), error.write_started())
                }
                other => panic!("非论坛错误: {other:?}"),
            }
        })
    }

    fn writes(remote: &Remote) -> Vec<String> {
        remote.state.lock().unwrap().writes.clone()
    }

    #[tokio::test]
    async fn complete_layout_is_returned_without_any_write() {
        let remote = Arc::new(remote(&[("201", page_body()), ("202", log_body())]));
        let layout = run(&remote, request(true)).await.unwrap();
        assert_eq!(layout.catalog_post_id, CATALOG_ID);
        assert_eq!(layout.catalog_continuation_post_ids, ["201"]);
        assert_eq!(layout.system_log_post_id, "202");
        assert_eq!(layout.thread.thread_id, THREAD);
        assert!(writes(&remote).is_empty());
    }

    #[tokio::test]
    async fn missing_floors_are_created_in_order_only_with_authorization() {
        let remote = Arc::new(remote(&[]));
        assert_eq!(
            run(&remote, request(true)).await.unwrap_err(),
            ("write_authorization_required", false)
        );
        assert!(writes(&remote).is_empty());

        let mut authorized = request(true);
        authorized.allow_layout_writes = true;
        authorized.allow_content_update = true;
        let layout = run(&remote, authorized).await.unwrap();
        assert_eq!(layout.catalog_continuation_post_ids, ["200"]);
        assert_eq!(layout.system_log_post_id, "201");
        // 首帖未获本轮回执，先盲编辑一次；新回复已有回执，不再编辑。
        assert_eq!(writes(&remote), ["edit:100", "reply", "reply"]);
        let state = remote.state.lock().unwrap();
        assert_eq!(state.posts[0].1, page_body());
        assert_eq!(state.posts[1].1, log_body());
    }

    #[tokio::test]
    async fn partial_layout_only_appends_missing_floors() {
        let remote = Arc::new(remote(&[("300", page_body())]));
        let mut authorized = request(true);
        authorized.allow_layout_writes = true;
        authorized.verify_post_body = true;
        let layout = run(&remote, authorized).await.unwrap();
        assert_eq!(layout.catalog_continuation_post_ids, ["300"]);
        assert_eq!(layout.system_log_post_id, "201");
        assert_eq!(writes(&remote), ["reply"]);
    }

    #[tokio::test]
    async fn foreign_or_stale_floors_fail_closed_before_any_write() {
        for posts in [
            // 用户占楼：#2 不含目录续页标记。
            vec![("201", "someone elses post".to_owned())],
            // 旧日志占在续页楼层。
            vec![("201", log_body())],
        ] {
            let remote = Arc::new(remote(&posts));
            let mut authorized = request(true);
            authorized.allow_layout_writes = true;
            authorized.allow_content_update = true;
            assert_eq!(
                run(&remote, authorized).await.unwrap_err(),
                ("fixed_layout_conflict", false)
            );
            assert!(writes(&remote).is_empty());
        }
        // 同一 post ID 占了两个楼层。
        let remote = Arc::new(remote(&[(CATALOG_ID, page_body()), ("202", log_body())]));
        assert_eq!(
            run(&remote, request(true)).await.unwrap_err(),
            ("fixed_layout_conflict", false)
        );
    }

    #[tokio::test]
    async fn catalog_without_marker_is_upgraded_only_for_the_legacy_thread() {
        let legacy_text = "auction-catalog-v1:old".to_owned();
        let setup = |text: &str| {
            let remote = remote(&[("201", log_body())]);
            remote.state.lock().unwrap().catalog_text = text.to_owned();
            Arc::new(remote)
        };
        // 非旧主题、或已带另一标记的首帖：绝不改写。
        for (text, legacy) in [
            ("user text", None),
            (legacy_text.as_str(), Some(THREAD)),
            ("user text", Some("other")),
        ] {
            let remote = setup(text);
            let mut req = request(false);
            req.allow_layout_writes = true;
            req.legacy_thread_id = legacy.map(str::to_owned);
            assert_eq!(
                run(&remote, req).await.unwrap_err(),
                ("fixed_layout_conflict", false),
                "{text}"
            );
            assert!(writes(&remote).is_empty());
        }
        // 旧主题首帖无标记：需要授权，授权后编辑并再次读取确认。
        let remote = setup("legacy body");
        let mut req = request(false);
        req.legacy_thread_id = Some(THREAD.to_owned());
        assert_eq!(run(&remote, req).await.unwrap_err(), ("write_authorization_required", false));
        let mut req = request(false);
        req.legacy_thread_id = Some(THREAD.to_owned());
        req.allow_layout_writes = true;
        req.verify_post_body = true;
        assert!(run(&remote, req).await.is_ok());
        assert_eq!(writes(&remote), ["edit:100"]);
    }

    #[tokio::test]
    async fn legacy_upgrade_requires_exact_proof_and_remote_confirmation() {
        for (wrong_post, not_applied) in [(true, false), (false, true)] {
            let mut remote = remote(&[("201", log_body())]);
            remote.state.lock().unwrap().catalog_text = "legacy body".to_owned();
            remote.edit_wrong_post = wrong_post;
            remote.edit_not_applied = not_applied;
            let remote = Arc::new(remote);
            let mut req = request(false);
            req.legacy_thread_id = Some(THREAD.to_owned());
            req.allow_layout_writes = true;
            assert_eq!(run(&remote, req).await.unwrap_err(), ("write_unknown", true));
        }
    }

    #[tokio::test]
    async fn reply_receipts_must_match_thread_and_the_reread_floor() {
        // 回执的主题不是目标主题。
        let mut wrong_thread = remote(&[]);
        wrong_thread.reply_wrong_thread = true;
        // 回复未出现在重读的楼层上：不能当作已写入成功，也不能重发。
        let mut vanished = remote(&[]);
        vanished.reply_not_persisted = true;
        for (remote, expected) in
            [(wrong_thread, ("write_unknown", true)), (vanished, ("fixed_layout_conflict", true))]
        {
            let remote = Arc::new(remote);
            let mut req = request(false);
            req.allow_layout_writes = true;
            req.catalog_written = true;
            assert_eq!(run(&remote, req).await.unwrap_err(), expected);
            assert_eq!(writes(&remote), ["reply"], "失败后不得重发");
        }
    }

    #[tokio::test]
    async fn body_verification_updates_only_when_authorized_and_proves_the_result() {
        let drifted = |edit_not_applied: bool| {
            let mut remote = remote(&[("201", log_body())]);
            {
                let mut state = remote.state.lock().unwrap();
                state.catalog_body = "edited by someone".to_owned();
            }
            remote.edit_not_applied = edit_not_applied;
            Arc::new(remote)
        };
        let verify = |update: bool| {
            let mut req = request(false);
            req.verify_post_body = true;
            req.allow_content_update = update;
            req
        };
        // 正文漂移且未授权更新。
        let remote = drifted(false);
        assert_eq!(
            run(&remote, verify(false)).await.unwrap_err(),
            ("write_authorization_required", false)
        );
        assert!(writes(&remote).is_empty());
        // 授权后编辑并读回确认。
        assert!(run(&remote, verify(true)).await.is_ok());
        assert_eq!(writes(&remote), ["edit:100"]);
        // 编辑未生效：读回不一致，结果未知。
        let remote = drifted(true);
        assert_eq!(run(&remote, verify(true)).await.unwrap_err(), ("write_unknown", true));
        // 本轮已写过首帖却读回不一致：不借授权再次编辑。
        let remote = drifted(false);
        let mut confirmed = verify(true);
        confirmed.catalog_written = true;
        assert_eq!(run(&remote, confirmed).await.unwrap_err(), ("write_unknown", true));
        assert!(writes(&remote).is_empty());
    }

    #[tokio::test]
    async fn matching_bodies_ignore_trailing_newlines_and_skip_edits() {
        let remote = Arc::new(remote(&[("201", format!("{}\r\n", log_body()))]));
        remote.state.lock().unwrap().catalog_body.push('\n');
        let mut req = request(false);
        req.verify_post_body = true;
        assert!(run(&remote, req).await.is_ok());
        assert!(writes(&remote).is_empty());
    }
}
