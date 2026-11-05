//! Read-only management projection and off-path directory/recognition upkeep.
use super::*;
use crate::notify::stickers::{bilibili as catalog, understand::Perspective};

fn management(store: &Arc<Store>) -> io::Result<(Context, account::AccountSnapshot, Guard)> {
    let alive = Arc::new(AtomicBool::new(true));
    let (ctx, account, _, guard) = resolve(&alive).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "请在当前助手节点配置有效的B站机器人账号",
        )
    })?;
    if !Arc::ptr_eq(store, &ctx.store) || (ctx.cfg.cluster.enabled && !sync::reconciled()) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "助手节点尚未同步完成",
        ));
    }
    let clustered = ctx.cfg.cluster.enabled;
    let current: Guard = Arc::new(move || guard() && (!clustered || sync::reconciled()));
    Ok((ctx, account, current))
}

pub(crate) fn emote_view(store: &Store) -> io::Result<serde_json::Value> {
    let ctx = current_context().filter(|ctx| std::ptr::eq(ctx.store.as_ref(), store));
    let account = ctx
        .as_ref()
        .and_then(|ctx| account::snapshot_from(store, &ctx.cfg).ok().flatten())
        .filter(|account| account.dedicated);
    let mut value = catalog::view(store, account.as_ref())?;
    let ready = ctx
        .as_ref()
        .and_then(|ctx| ctx.settings.load().ok())
        .and_then(|settings| {
            llm::plan_routes(&settings.config.0.llm, &settings.llm_providers).vision
        })
        .is_some_and(|route| route.wire().is_some());
    value["image_view_ready"] = ready.into();
    value["working"] = catalog::working().into();
    Ok(value)
}

pub(crate) async fn refresh_emotes(
    store: Arc<Store>,
    admission: Guard,
) -> io::Result<serde_json::Value> {
    let (ctx, account, guard) = management(&store)?;
    let role_guard = Arc::clone(&guard);
    let current: Guard = Arc::new(move || guard() && admission());
    catalog::refresh(
        Arc::clone(&store),
        ctx.cfg.cluster.node_id.clone(),
        account,
        current,
        role_guard,
    )
    .await?;
    emote_view(&store)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn edit_emote(
    store: Arc<Store>,
    expected_revision: u64,
    unique: String,
    enabled: bool,
    usage: String,
    perspective: Perspective,
    admission: Guard,
) -> io::Result<serde_json::Value> {
    let (ctx, account, guard) = management(&store)?;
    require_room(&store, account.room_id)?;
    let saved = Arc::clone(&store);
    let current: Guard = Arc::new(move || guard() && admission());
    let edit = catalog::Edit {
        expected_revision,
        unique,
        enabled,
        usage,
        perspective,
    };
    tokio::task::spawn_blocking(move || {
        catalog::edit(&saved, &ctx.cfg.cluster.node_id, edit, current)
    })
    .await
    .map_err(io::Error::other)??;
    emote_view(&store)
}

pub(crate) async fn recognize_emotes(
    store: Arc<Store>,
    expected_revision: u64,
    unique: Option<String>,
    admission: Guard,
) -> io::Result<serde_json::Value> {
    let (ctx, account, guard) = management(&store)?;
    require_room(&store, account.room_id)?;
    let settings = ctx.settings.load()?;
    if llm::plan_routes(&settings.config.0.llm, &settings.llm_providers)
        .vision
        .is_none_or(|route| route.wire().is_none())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "先配置 Image View，或手工填写表情用途",
        ));
    }
    let saved = Arc::clone(&store);
    let current: Guard = Arc::new(move || guard() && admission());
    tokio::task::spawn_blocking(move || {
        catalog::queue(
            &saved,
            &ctx.cfg.cluster.node_id,
            expected_revision,
            unique,
            current,
        )
    })
    .await
    .map_err(io::Error::other)??;
    emote_view(&store)
}

pub(super) fn maintain(
    room: &Arc<Mutex<Room>>,
    ctx: &Context,
    account: &account::AccountSnapshot,
    guard: &Guard,
    automatic: bool,
) {
    if ctx.cfg.cluster.enabled && !sync::reconciled() {
        return;
    }
    let at = now();
    let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
    if at < held.emote_next
        || held
            .emote_job
            .as_ref()
            .is_some_and(|task| !task.is_finished())
    {
        return;
    }
    held.emote_next = at.saturating_add(15);
    let quiet = at.saturating_sub(held.last_input) >= 5 && held.pending.is_none();
    let ctx = ctx.clone();
    let account = account.clone();
    let guard = Arc::clone(guard);
    let clustered = ctx.cfg.cluster.enabled;
    let guard: Guard = Arc::new(move || guard() && (!clustered || sync::reconciled()));
    let task = tokio::spawn(async move {
        if !catalog::fresh(&ctx.store, &account)
            && catalog::refresh(
                Arc::clone(&ctx.store),
                ctx.cfg.cluster.node_id.clone(),
                account.clone(),
                Arc::clone(&guard),
                Arc::clone(&guard),
            )
            .await
            .is_err()
        {
            return;
        }
        if !quiet || !guard() {
            return;
        }
        let Ok(settings) = ctx.settings.load() else {
            return;
        };
        let Some(route) = llm::plan_routes(&settings.config.0.llm, &settings.llm_providers)
            .vision
            .filter(|route| route.wire().is_some())
        else {
            return;
        };
        let _ = catalog::recognize_one(catalog::RecognitionInput {
            store: ctx.store,
            writer: ctx.cfg.cluster.node_id.clone(),
            account,
            current: guard,
            http: ctx.http,
            route,
            images: ctx.images,
            memory: ctx.memory,
            extra_limit: settings.config.0.llm.image_extra_hourly,
            automatic,
        })
        .await;
    });
    held.emote_job = Some(task.abort_handle());
}

fn require_room(store: &Store, room: u64) -> io::Result<()> {
    if catalog::load(store)?.is_none_or(|record| record.room_id != room) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "直播间已变化，请先刷新房间表情",
        ));
    }
    Ok(())
}
