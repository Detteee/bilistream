use super::*;

pub(in super::super) async fn cancel(
    permit: ResourcePermit,
    auth: Mutation,
    operation: learning::OperationKey,
    expected_revision: u64,
    plugin_id: String,
) -> Response {
    permit.reply(move || {
        let store = auth.store();
        let item = match stickers::plugin::status(&store, &operation) {
            Ok(item) => item,
            Err(problem) => return super::super::super::notify_stickers::error_reply(problem),
        };
        if item.as_ref().and_then(|item| item.plugin_owner.as_ref()).is_some_and(|owner| plugin_id != owner.identity.plugin_id) {
            return learning_error(learning::Error::Invalid("plugin_import_owner"));
        }
        match stickers::plugin::cancel_staged(&store, &operation, expected_revision, &|| auth.current()) {
            Ok(()) => reply(StatusCode::OK, Some(json!({"outcome":"cancelled","operation":operation,"gallery_revision":stickers::library(&store).ok().map(|library| library.revision)})), "已取消本节点未提交的素材暂存"),
            Err(problem) => super::super::super::notify_stickers::error_reply(problem),
        }
    }).await
}

pub(in super::super) async fn recover(
    permit: ResourcePermit,
    auth: Mutation,
    operation: learning::OperationKey,
    expected_revision: u64,
    plugin_id: String,
) -> Response {
    let store = auth.store();
    let receipt = match learning::operation_receipt(&store, &operation) {
        Ok(receipt) => receipt,
        Err(problem) => return learning_error(problem),
    };
    let import = match &receipt.result {
        learning::OperationResult::PluginChanged {
            import: Some(import),
            ..
        } if receipt.operation_kind == "plugin_write" => (**import).clone(),
        _ => return learning_error(learning::Error::Invalid("plugin_import_receipt")),
    };
    if plugin_id != import.identity.plugin_id {
        return learning_error(learning::Error::Invalid("plugin_import_owner"));
    }
    let selected = match artwork(&store, &import.identity.artwork_id).and_then(|art| {
        check_source(&store, &art)?;
        Ok(art)
    }) {
        Ok(value) => value,
        Err(problem) => return learning_error(problem),
    };
    if selected.content_digest != import.identity.content_digest
        || selected.source_id != import.identity.source_id
        || selected.work_id != import.identity.work_id
        || selected.plugin_id.as_deref() != Some(import.identity.plugin_id.as_str())
        || !selected.enabled
    {
        return learning_error(learning::Error::Revoked);
    }
    let plugin = match installed(&store, &import.identity.plugin_id, true) {
        Ok(plugin) => plugin,
        Err(problem) => return learning_error(problem),
    };
    let library = match stickers::library(&store) {
        Ok(library) => library,
        Err(problem) => return super::super::super::notify_stickers::error_reply(problem),
    };
    if library.revision != expected_revision {
        return learning_error(learning::Error::Conflict(library.revision));
    }
    if !auth.current() {
        return learning_error(learning::Error::Revoked);
    }
    let bytes = match download(&selected.original_url, stickers::MAX_FILE_BYTES as usize).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    crate::notify::media::run_admitted(move || {
        let _permit = permit;
        let request = stickers::plugin::ImportRequest {
            identity: import.identity,
            operation,
            request_digest: receipt.request_digest.clone(),
            artwork_generation: import.artwork_generation,
            expected_gallery_revision: expected_revision,
        };
        match stickers::plugin::reacquire(&store, &request, &bytes, plugin.generation, &|| {
            auth.current() && media_current(&store, Some(&plugin), &selected, true)
        }) {
            Ok(_) => reply(
                StatusCode::OK,
                Some(operation_view(&store, receipt)),
                "原导入素材已恢复",
            ),
            Err(problem) => super::super::super::notify_stickers::error_reply(problem),
        }
    })
    .await
    .unwrap_or_else(|| {
        reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            Some(json!({"outcome":"unknown"})),
            "素材恢复结果待核对，请读取原操作结果",
        )
    })
}
