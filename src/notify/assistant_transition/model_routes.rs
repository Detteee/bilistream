//! Materialize the predecessor's implicit reply selection once.
use super::{domain, invalid};
use crate::notify::config::{ModelRoute, Provider};
use serde_json::{Map, Value};
use std::io;

pub(super) fn convert(
    llm: &mut Map<String, Value>,
    secrets: Option<&crate::storage::Document>,
) -> io::Result<()> {
    if let Some(value) = llm.get("reply_routes").filter(|value| !value.is_null()) {
        let routes: Vec<ModelRoute> = serde_json::from_value(value.clone()).map_err(domain)?;
        crate::notify::config::validate_model_routes(&routes).map_err(domain)?;
    } else {
        let providers: Vec<Provider> = llm
            .get("providers")
            .or_else(|| llm.get("catalogs"))
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(domain)?
            .unwrap_or_default();
        if providers
            .iter()
            .any(|provider| provider.id.trim().is_empty())
        {
            return Err(invalid("assistant_transition_provider_identity"));
        }
        let text = |field: &str| {
            llm.get(field)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
        };
        let model = text("model");
        let provider = text("model_provider");
        let vision = (text("vision_provider"), text("vision_model"));
        let selected = if provider.is_empty() {
            providers
                .iter()
                .flat_map(|entry| entry.models.iter().map(move |model| (entry, model)))
                .find(|(_, item)| item.id == model)
                .or_else(|| {
                    providers
                        .iter()
                        .find_map(|entry| entry.models.first().map(|model| (entry, model)))
                })
        } else {
            providers
                .iter()
                .find(|entry| entry.id == provider)
                .and_then(|entry| {
                    entry
                        .models
                        .iter()
                        .find(|item| item.id == model)
                        .map(|item| (entry, item))
                })
        };
        let same_pick = !model.is_empty()
            && selected
                .is_some_and(|(entry, item)| (entry.id.as_str(), item.id.as_str()) == vision);
        let allowed = |entry: &Provider, item: &crate::notify::config::LlmModel| {
            same_pick
                || vision.0.is_empty()
                || vision.1.is_empty()
                || (entry.id.as_str(), item.id.as_str()) != vision
        };
        let primary = selected.map(|(entry, _)| entry.id.as_str());
        let credentials: Vec<crate::notify::store::LlmProvider> = secrets
            .and_then(|document| document.value.pointer("/llm/providers"))
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(domain)?
            .unwrap_or_default();
        let ordered = selected.map(|(entry, _)| entry).into_iter().chain(
            providers
                .iter()
                .filter(|entry| Some(entry.id.as_str()) != primary),
        );
        let routes = ordered
            .filter_map(|entry| {
                credentials.iter().find(|secret| {
                    secret.id == entry.id
                        && secret.is_set()
                        && crate::notify::config::llm_base_url_allowed(&secret.base_url)
                })?;
                let item = if Some(entry.id.as_str()) == primary {
                    selected
                        .map(|(_, item)| item)
                        .filter(|item| allowed(entry, item))
                        .or_else(|| entry.models.iter().find(|item| allowed(entry, item)))
                } else if entry.id == provider {
                    None
                } else {
                    entry
                        .models
                        .iter()
                        .find(|item| item.id == model && allowed(entry, item))
                        .or_else(|| entry.models.iter().find(|item| allowed(entry, item)))
                }?;
                Some(ModelRoute {
                    provider_id: entry.id.clone(),
                    model_id: item.id.clone(),
                })
            })
            .take(2)
            .collect::<Vec<_>>();
        llm.insert(
            "reply_routes".into(),
            serde_json::to_value(routes).map_err(domain)?,
        );
        if llm.get("providers").is_none() {
            llm.insert(
                "providers".into(),
                serde_json::to_value(providers).map_err(domain)?,
            );
        }
    }
    for key in ["model", "model_provider", "catalogs", "episodic"] {
        llm.remove(key);
    }
    if let Some(talk) = llm.get_mut("talk") {
        match talk {
            Value::Null => *talk = Value::from(50),
            Value::String(value) => {
                *talk = Value::from(match value.trim() {
                    "quiet" => 25,
                    "chatty" => 100,
                    _ => 50,
                })
            }
            _ => {}
        }
    }
    if let Some(memory) = llm.get_mut("memory").and_then(Value::as_object_mut) {
        for key in [
            "episodes_per_group",
            "episodes_total",
            "importance_default",
            "fresh_half_days",
        ] {
            memory.remove(key);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_routes_and_explicit_empty_are_preserved() {
        for routes in [
            json!([]),
            json!([{"provider_id":"missing","model_id":"missing"}]),
        ] {
            let mut value = json!({"reply_routes":routes,"model":"old","model_provider":"old"});
            convert(value.as_object_mut().unwrap(), None).unwrap();
            assert_eq!(value["reply_routes"], routes);
            assert!(value.get("model").is_none());
            assert!(value.get("model_provider").is_none());
        }
    }

    #[test]
    fn implicit_selection_is_materialized_and_vision_keeps_its_role() {
        let mut value = json!({"model":"text","vision_provider":"eyes","vision_model":"vision",
            "providers":[{"id":"eyes","models":[{"id":"vision"}]},{"id":"reply","models":[{"id":"text"}]}],
            "episodic":true,"memory":{"room_lines":20,"episodes_total":200}});
        let secrets = crate::storage::Document {
            revision: 1,
            updated_at: 1,
            value: json!({"llm":{"providers":[{"id":"reply","base_url":"https://relay.example.com","api_key":"SYNTHETIC_ROUTE_KEY"}]}}),
        };
        convert(value.as_object_mut().unwrap(), Some(&secrets)).unwrap();
        assert_eq!(
            value["reply_routes"],
            json!([{"provider_id":"reply","model_id":"text"}])
        );
        assert_eq!(value["memory"], json!({"room_lines":20}));
        assert!(value.get("episodic").is_none());
    }
}
