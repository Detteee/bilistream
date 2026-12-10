use super::*;

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct GroupsUpdate {
    /// The roster revision the panel loaded.
    pub revision: u64,
    #[serde(default)]
    pub enabled: Vec<GroupToggle>,
    /// The group assistant ticks. Absent leaves every group as it was.
    #[serde(default)]
    pub assistant: Vec<GroupAssistant>,
    /// Optional panel rename; empty or missing leaves it alone, an empty
    /// string clears it back to `群 {local_id}`.
    pub name: Option<GroupNameUpdate>,
}

#[derive(Deserialize)]
pub struct GroupToggle {
    pub local_id: u32,
    pub enabled: bool,
}

#[derive(Deserialize)]
pub struct GroupAssistant {
    pub local_id: u32,
    pub assistant: bool,
}

#[derive(Deserialize)]
pub struct GroupNameUpdate {
    pub local_id: u32,
    pub name: String,
}

/// `PUT /api/notify/groups`: the per-group ticks, nothing else. Discovered
/// groups always start unticked, so this only ever flips `enabled`.
pub(crate) async fn update_notify_groups(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<GroupsUpdate>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return reply(io_status(&error), None, error.to_string()),
    };
    let node_id = local_node_id().await;
    let before = notify::groups::load(&store)
        .ok()
        .map(|roster| roster.revision);
    let toggles: Vec<(u32, bool)> = body
        .enabled
        .iter()
        .map(|toggle| (toggle.local_id, toggle.enabled))
        .collect();
    let assistants: Vec<(u32, bool)> = body
        .assistant
        .iter()
        .map(|toggle| (toggle.local_id, toggle.assistant))
        .collect();
    let revision = body.revision;
    let rename = body.name.map(|name| {
        (
            name.local_id,
            Some(name.name).filter(|name| !name.is_empty()),
        )
    });
    let save_store = Arc::clone(&store);
    let save_node = node_id.clone();
    let saved = tokio::task::spawn_blocking(move || {
        notify::groups::save_changes(
            &save_store,
            revision,
            notify::groups::RosterEdit {
                enabled: &toggles,
                assistant: &assistants,
                rename,
            },
            &save_node,
            crate::storage::now(),
        )
    })
    .await;
    match saved {
        Ok(Ok(roster)) => {
            if before != Some(roster.revision) {
                let _ = notify::send_command(Command::Reload);
                notify::openid_sync::spawn_push(Arc::clone(&store), node_id.clone());
            }
            reply(
                StatusCode::OK,
                Some(json!({"revision": roster.revision, "groups": roster.view()})),
                "群关注设置已保存",
            )
        }
        Ok(Err(notify::groups::SaveError::Refused { code, owner })) => {
            let refusal = match owner {
                Some(owner) => Refusal::not_owner(&owner, "修改群设置"),
                None => Refusal::simple(&code, "机器人设置正在同步，请稍后重试"),
            };
            refused(refusal)
        }
        Ok(Err(notify::groups::SaveError::Conflict { current })) => reply(
            StatusCode::CONFLICT,
            Some(json!({"code": "group_roster_conflict", "current_revision": current})),
            "群列表已被其他节点修改，请刷新后重试",
        ),
        Ok(Err(notify::groups::SaveError::Invalid)) => reply(
            StatusCode::BAD_REQUEST,
            Some(json!({"code": "group_roster_invalid"})),
            "群列表不合法",
        ),
        _ => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            Some(json!({"code": "group_roster_store"})),
            "群列表保存失败",
        ),
    }
}
