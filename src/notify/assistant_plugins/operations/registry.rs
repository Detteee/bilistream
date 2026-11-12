use super::*;

pub(in super::super) fn system_image(legacy: &crate::notify::config::LlmConfig) -> InstalledPlugin {
    let config = ImageConfiguration::from_legacy(legacy);
    InstalledPlugin {
        id: IMAGE_PLUGIN.into(),
        name: "图片生成".into(),
        kind: "image_generation".into(),
        origin: "system".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        description: "规划、生成和编辑图片；随程序提供。".into(),
        author: "Bilistream".into(),
        homepage: String::new(),
        installed: true,
        enabled: config.enabled,
        revision: 1,
        generation: 1,
        digest: learning::hash_json(&(IMAGE_PLUGIN, env!("CARGO_PKG_VERSION"))),
        settings: Some(config.settings),
        characters: BTreeMap::new(),
    }
}

pub(super) fn install(
    edit: &Edit<'_, '_>,
    registry: &mut PluginRegistry,
    package: &package::InstallPackage,
) -> Result<Change, learning::Error> {
    let tx = edit.tx;
    let at = edit.at;
    check_revision(registry.revision, edit.expected_revision)?;
    package.validate()?;
    let previous = registry.plugins.get(&package.manifest.id).cloned();
    if let Some(plugin) = previous
        .as_ref()
        .filter(|plugin| plugin.installed && plugin.digest == package.digest)
    {
        return Ok((package.manifest.id.clone(), plugin.generation, 0));
    }
    if previous.is_none() && registry.plugins.len() >= MAX_PLUGINS {
        return Err(learning::Error::Capacity("plugins"));
    }
    let plugin = InstalledPlugin {
        id: package.manifest.id.clone(),
        name: package.manifest.name.clone(),
        kind: "characters".into(),
        origin: "external".into(),
        version: package.manifest.version.clone(),
        description: package.manifest.description.clone(),
        author: package.manifest.author.clone(),
        homepage: package.manifest.homepage.clone(),
        installed: true,
        enabled: previous
            .as_ref()
            .is_some_and(|plugin| plugin.installed && plugin.enabled),
        revision: advance(previous.as_ref().map_or(0, |plugin| plugin.revision))?,
        generation: advance(previous.as_ref().map_or(0, |plugin| plugin.generation))?,
        digest: package.digest.clone(),
        settings: None,
        characters: previous.map_or_else(BTreeMap::new, |plugin| plugin.characters),
    };
    remove_sources_in(tx, &plugin.id)?;
    for profile in std::iter::once(None).chain(package.profiles.iter().map(Some)) {
        let source = PluginSource {
            plugin_id: plugin.id.clone(),
            character_id: profile.map_or_else(String::new, |profile| profile.id.clone()),
            revision: plugin.revision,
            updated_at: at,
            descriptor: package.source.clone(),
            profile: profile.cloned(),
            digest: profile
                .map_or_else(|| learning::hash_json(&package.source), learning::hash_json),
        };
        save_in(tx, PluginRecord::Source(source))?;
    }
    let result = (
        plugin.id.clone(),
        plugin.generation,
        package.profiles.len() as u64,
    );
    registry.plugins.insert(plugin.id.clone(), plugin);
    Ok(result)
}

pub(super) fn toggle(
    edit: &Edit<'_, '_>,
    registry: &mut PluginRegistry,
    plugin_id: &str,
    enabled: bool,
    impact_hash: &Option<String>,
) -> Result<Change, learning::Error> {
    let store = edit.store;
    let tx = edit.tx;
    let before = registry
        .plugins
        .get(plugin_id)
        .filter(|plugin| plugin.installed)
        .ok_or(learning::Error::NotFound)?;
    check_revision(before.revision, edit.expected_revision)?;
    if before.enabled
        && !enabled
        && impact_hash.as_deref() != impact_in(store, tx, plugin_id)?["impact_hash"].as_str()
    {
        return Err(learning::Error::ImpactChanged);
    }
    if enabled && before.kind == "image_generation" {
        let settings = before
            .settings
            .as_ref()
            .ok_or(learning::Error::Invalid("plugin_image_settings"))?;
        if settings.provider_id.is_empty()
            || settings.model_id.is_empty()
            || settings.planner_routes.is_empty()
        {
            return Err(learning::Error::Invalid("plugin_image_unconfigured"));
        }
    }
    let plugin = registry
        .plugins
        .get_mut(plugin_id)
        .ok_or(learning::Error::NotFound)?;
    plugin.enabled = enabled;
    plugin.revision = advance(plugin.revision)?;
    plugin.generation = advance(plugin.generation)?;
    let mut affected = 0;
    for member in plugin.characters.values().filter(|member| !member.deleted) {
        set_character_status(
            tx,
            &member.character_id,
            enabled && member.enabled,
            edit.operation,
        )?;
        affected += 1;
    }
    Ok((plugin_id.to_owned(), plugin.generation, affected))
}

pub(super) fn image_settings(
    edit: &Edit<'_, '_>,
    registry: &mut PluginRegistry,
    settings: &ImageSettings,
) -> Result<Change, learning::Error> {
    settings.validate()?;
    let plugin = registry
        .plugins
        .get_mut(IMAGE_PLUGIN)
        .ok_or(learning::Error::NotFound)?;
    check_revision(plugin.revision, edit.expected_revision)?;
    if plugin.enabled
        && (settings.planner_routes.is_empty()
            || settings.provider_id.is_empty()
            || settings.model_id.is_empty())
    {
        return Err(learning::Error::Invalid("plugin_image_unconfigured"));
    }
    plugin.settings = Some(settings.clone());
    plugin.revision = advance(plugin.revision)?;
    plugin.generation = advance(plugin.generation)?;
    Ok((IMAGE_PLUGIN.into(), plugin.generation, 1))
}

pub(super) fn reset_image_settings(
    edit: &Edit<'_, '_>,
    registry: &mut PluginRegistry,
) -> Result<Change, learning::Error> {
    let plugin = registry
        .plugins
        .get_mut(IMAGE_PLUGIN)
        .ok_or(learning::Error::NotFound)?;
    check_revision(plugin.revision, edit.expected_revision)?;
    plugin.enabled = false;
    plugin.settings = Some(ImageSettings::default());
    plugin.revision = advance(plugin.revision)?;
    plugin.generation = advance(plugin.generation)?;
    Ok((IMAGE_PLUGIN.into(), plugin.generation, 1))
}

pub(super) fn adopt(
    edit: &Edit<'_, '_>,
    registry: &mut PluginRegistry,
    plugin_id: &str,
    characters: &[CharacterAdoption],
) -> Result<Change, learning::Error> {
    let tx = edit.tx;
    if !learning::lifecycle_state_in(tx)?.is_some_and(|state| state.characters_initialized) {
        return Err(learning::Error::Invalid("characters_not_initialized"));
    }
    let before = registry
        .plugins
        .get(plugin_id)
        .filter(|plugin| plugin.installed && plugin.kind == "characters")
        .ok_or(learning::Error::NotFound)?;
    check_revision(before.revision, edit.expected_revision)?;
    if characters.is_empty() || characters.len() > 50 {
        return Err(learning::Error::Invalid("plugin_character_selection"));
    }
    let mut seen = BTreeSet::new();
    for choice in characters {
        if !seen.insert(&choice.character_id)
            || registry.plugins.iter().any(|(id, plugin)| {
                id != plugin_id
                    && plugin
                        .characters
                        .get(&choice.character_id)
                        .is_some_and(|member| !member.deleted)
            })
        {
            return Err(learning::Error::Invalid("plugin_character_owner"));
        }
        let source = source_in(tx, plugin_id, &choice.character_id)?
            .and_then(|source| source.profile)
            .ok_or(learning::Error::NotFound)?;
        let profile = choice.profile.as_ref().unwrap_or(&source);
        if profile.id != choice.character_id {
            return Err(learning::Error::Invalid("plugin_character_id"));
        }
        let old = learning::entry_in(tx, &profiles::entry_id(&choice.character_id))?;
        check_revision(
            old.as_ref().map_or(0, |entry| entry.revision),
            choice.expected_revision,
        )?;
        if old.is_some() && !choice.adopt_existing {
            return Err(learning::Error::Invalid(
                "plugin_character_adoption_required",
            ));
        }
        if retired(tx, &choice.character_id)? {
            return Err(learning::Error::Revoked);
        }
        let effective = registry.plugins[plugin_id].enabled && choice.enabled;
        save_character(
            tx,
            profile,
            choice.expected_revision,
            effective,
            edit.operation,
        )?;
        registry
            .plugins
            .get_mut(plugin_id)
            .ok_or(learning::Error::NotFound)?
            .characters
            .insert(
                choice.character_id.to_owned(),
                CharacterMember {
                    character_id: choice.character_id.to_owned(),
                    enabled: choice.enabled,
                    deleted: false,
                    imported_digest: learning::hash_json(
                        &serde_json::to_string(profile)
                            .map_err(|_| learning::Error::Invalid("character_profile"))?,
                    ),
                },
            );
    }
    let plugin = registry
        .plugins
        .get_mut(plugin_id)
        .ok_or(learning::Error::NotFound)?;
    plugin.revision = advance(plugin.revision)?;
    plugin.generation = advance(plugin.generation)?;
    profiles::validate_inventory_in(tx)?;
    Ok((
        plugin_id.to_owned(),
        plugin.generation,
        characters.len() as u64,
    ))
}

pub(super) fn retired(conn: &Connection, id: &str) -> Result<bool, learning::Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM learning_records WHERE kind='retired' AND target=?1)",
        [profiles::entry_id(id)],
        |row| row.get(0),
    )?)
}

fn save_character(
    tx: &Transaction<'_>,
    profile: &profiles::Profile,
    expected: u64,
    enabled: bool,
    operation: &learning::OperationKey,
) -> Result<learning::Entry, learning::Error> {
    profile.validate()?;
    let value = learning::Value {
        kind: learning::Kind::CharacterProfile,
        topic: profile.id.clone(),
        predicate: "character_profile".into(),
        text: serde_json::to_string(profile)
            .map_err(|_| learning::Error::Invalid("character_profile"))?,
        context: String::new(),
        audience: learning::Audience::Global,
        status: if enabled {
            learning::Status::UserConfirmed
        } else {
            learning::Status::Disabled
        },
        evidence_ids: vec!["operator".into()],
        valid_from: None,
        expires_at: None,
    };
    let at = crate::storage::now();
    let evidence = vec![learning::Evidence {
        id: "operator".into(),
        source: learning::Source::Administrator {
            principal: "webui_operator".into(),
            operation_id: operation.id.clone(),
        },
        audience: learning::Audience::Global,
        public_topic: false,
        observed_at: at,
        occurred_at: Some(at),
        excerpt: "管理员管理插件角色资料".into(),
    }];
    learning::update_typed_in(tx, expected, value, evidence, operation)
}

pub(super) fn set_character_status(
    tx: &Transaction<'_>,
    id: &str,
    enabled: bool,
    operation: &learning::OperationKey,
) -> Result<(), learning::Error> {
    let entry =
        learning::entry_in(tx, &profiles::entry_id(id))?.ok_or(learning::Error::NotFound)?;
    if entry.value.status == learning::Status::Retracted || retired(tx, id)? {
        return Err(learning::Error::Revoked);
    }
    let desired = if enabled {
        learning::Status::UserConfirmed
    } else {
        learning::Status::Disabled
    };
    if entry.value.status != desired {
        let profile: profiles::Profile = serde_json::from_str(&entry.value.text)
            .map_err(|_| learning::Error::Invalid("character_profile"))?;
        save_character(tx, &profile, entry.revision, enabled, operation)?;
    }
    Ok(())
}

pub(crate) fn effective_character_enabled_in(
    tx: &Transaction<'_>,
    character: &str,
    intent: bool,
) -> Result<bool, learning::Error> {
    let Some(mut registry) = registry_in(tx)? else {
        return Ok(intent);
    };
    let owner = registry
        .plugins
        .iter()
        .find(|(_, plugin)| {
            plugin
                .characters
                .get(character)
                .is_some_and(|member| !member.deleted)
        })
        .map(|(id, _)| id.clone());
    let Some(owner) = owner else {
        return Ok(intent);
    };
    let plugin = registry
        .plugins
        .get_mut(&owner)
        .ok_or(learning::Error::Revoked)?;
    plugin
        .characters
        .get_mut(character)
        .ok_or(learning::Error::Revoked)?
        .enabled = intent;
    plugin.revision = advance(plugin.revision)?;
    plugin.generation = advance(plugin.generation)?;
    let effective = plugin.installed && plugin.enabled && intent;
    registry.revision = advance(registry.revision)?;
    registry.updated_at = crate::storage::now();
    save_in(tx, PluginRecord::Registry(registry))?;
    Ok(effective)
}

pub(crate) fn character_deleted_in(
    tx: &Transaction<'_>,
    character: &str,
) -> Result<(), learning::Error> {
    let Some(mut registry) = registry_in(tx)? else {
        return Ok(());
    };
    if let Some(default) = default_in(tx, character)? {
        if let Some(id) = default.design_id {
            clear_default_in(tx, character, &id)?;
        }
    }
    let mut changed = false;
    for plugin in registry.plugins.values_mut() {
        if let Some(member) = plugin.characters.get_mut(character) {
            member.deleted = true;
            member.enabled = false;
            plugin.revision = advance(plugin.revision)?;
            plugin.generation = advance(plugin.generation)?;
            changed = true;
        }
    }
    if changed {
        registry.revision = advance(registry.revision)?;
        registry.updated_at = crate::storage::now();
        save_in(tx, PluginRecord::Registry(registry))?;
    }
    Ok(())
}

pub(crate) fn character_dependencies_in(
    conn: &Connection,
    character: &str,
) -> Result<Vec<Value>, learning::Error> {
    let mut references = Vec::new();
    for kind in ["plugin_artwork", "character_design"] {
        for record in records_in(conn, kind, 4097)? {
            match record {
                PluginRecord::Artwork(artwork)
                    if !artwork.deleted
                        && artwork
                            .roles
                            .iter()
                            .any(|role| role.character_id == character) =>
                {
                    references.push(json!({"kind":"artwork","id":artwork.id,"revision":artwork.revision,"plugin_id":artwork.plugin_id,"reference":artwork.reference}));
                }
                PluginRecord::Design(design)
                    if !design.deleted && design.character_id == character =>
                {
                    references.push(json!({"kind":"design","id":design.id,"revision":design.revision,"plugin_id":design.plugin_id,"enabled":design.enabled}));
                }
                _ => {}
            }
        }
    }
    if let Some(default) = default_in(conn, character)? {
        references.push(json!({"kind":"default_design","id":default.character_id,"revision":default.revision,"design_id":default.design_id}));
    }
    Ok(references)
}
