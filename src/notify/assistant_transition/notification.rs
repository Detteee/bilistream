//! Retained credential/watch ordering metadata is normalized only by conversion.
use super::*;
use crate::notify::{config::WatchConfig, credentials, watch_sync};
use serde_json::Value;
use std::collections::HashMap;

#[cfg(test)]
mod tests;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PredecessorCredentials {
    generation: u64,
    openid_appid: String,
    updated_by: String,
    updated_at: u64,
    #[serde(rename = "holder_seed")]
    _holder_seed: bool,
    #[serde(rename = "migration_notice")]
    _migration_notice: Option<Value>,
}

pub(super) fn prepare(
    records: &HashMap<String, Document>,
    configuration: &mut Option<Value>,
    writer: &str,
    at: u64,
) -> io::Result<BTreeMap<String, Value>> {
    let mut targets = BTreeMap::new();
    let raw = records.get(store::CONFIG_RECORD);
    let mut config = configuration
        .clone()
        .or_else(|| raw.map(|doc| doc.value.clone()));
    let old = records.get(credentials::CREDENTIALS_RECORD);
    let old_meta: PredecessorCredentials = old
        .map(|doc| serde_json::from_value(doc.value.clone()).map_err(domain))
        .transpose()?
        .unwrap_or_default();
    let mut meta = credentials::CredentialsMeta {
        generation: old_meta.generation,
        openid_appid: old_meta.openid_appid,
        updated_by: old_meta.updated_by,
        updated_at: old_meta.updated_at,
    };
    let appid = config
        .as_ref()
        .and_then(|config| config.pointer("/qq/app_id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let secret = records
        .get(store::SECRETS_RECORD)
        .and_then(|doc| doc.value.pointer("/qq/app_secret"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if meta.generation == 0 && !appid.is_empty() && !secret.is_empty() {
        meta.generation = 1;
        meta.updated_by = writer.into();
        meta.updated_at = at;
        // Existing unversioned bindings have no proven AppID association.
        meta.openid_appid.clear();
    }
    if old.is_some() || meta.generation > 0 {
        let value = serde_json::to_value(meta).map_err(domain)?;
        if old.is_none_or(|doc| doc.value != value) {
            targets.insert(credentials::CREDENTIALS_RECORD.into(), value);
        }
    }
    for list in [watch_sync::List::Private, watch_sync::List::Group] {
        let old = records.get(list.record());
        let mut meta = watch_sync::parse_meta(list, old.cloned())?;
        let Some(config) = config.as_mut() else {
            if meta.revision > 0 {
                return Err(invalid("assistant_transition_watch_missing"));
            }
            continue;
        };
        let object = config
            .as_object_mut()
            .ok_or_else(|| invalid("assistant_transition_configuration"))?;
        let value = object
            .entry(list.member())
            .or_insert_with(|| serde_json::json!(WatchConfig::default()));
        let watch: WatchConfig = serde_json::from_value(value.clone()).map_err(domain)?;
        crate::notify::config::validate_watch_fields(&watch)
            .map_err(|_| invalid("assistant_transition_watch"))?;
        if list == watch_sync::List::Group
            && watch
                .channels
                .iter()
                .any(|channel| channel.kind() != "configured")
        {
            return Err(invalid("assistant_transition_group_watch"));
        }
        if meta.revision == 0 && (watch.enabled || !watch.channels.is_empty()) {
            meta.revision = 1;
            meta.updated_by = writer.into();
            meta.updated_at = at;
            targets.insert(
                list.record().into(),
                serde_json::to_value(meta).map_err(domain)?,
            );
        }
    }
    if config.as_ref() != raw.map(|doc| &doc.value) {
        *configuration = config;
    }
    validate(&targets)?;
    Ok(targets)
}

pub(super) fn validate(targets: &BTreeMap<String, Value>) -> io::Result<()> {
    for (name, value) in targets {
        match name.as_str() {
            credentials::CREDENTIALS_RECORD => {
                serde_json::from_value::<credentials::CredentialsMeta>(value.clone())
                    .map_err(domain)?;
            }
            watch_sync::WATCH_RECORD | watch_sync::GROUP_WATCH_RECORD => {
                serde_json::from_value::<watch_sync::WatchMeta>(value.clone()).map_err(domain)?;
            }
            _ => return Err(invalid("assistant_transition_notification_target")),
        }
    }
    Ok(())
}
