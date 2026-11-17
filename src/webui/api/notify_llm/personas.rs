//! One authoritative identity save: text, call names and depiction together.

use super::*;
use crate::notify::persona::{self, PersonaCard, PersonaDepiction, Personas};

pub(crate) fn personas_view(store: &crate::storage::Store) -> Value {
    match persona::load_personas(store) {
        Ok((personas, revision)) => persona_table_view(&personas, revision),
        Err(error) => {
            tracing::debug!("LLM 助手：人格卡读取失败：{error}");
            json!({"available":false,"code":"identity_unavailable","cards":[]})
        }
    }
}

pub(super) fn persona_table_view(personas: &Personas, revision: Option<u64>) -> Value {
    json!({
        "available": true,
        "revision": revision.unwrap_or(0),
        "default_id": personas.default_id,
        "cards": personas.cards,
    })
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CardUpdate {
    #[serde(default)]
    id: String,
    name: String,
    content: String,
    aliases: Vec<String>,
    depiction: Option<PersonaDepiction>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonasUpdate {
    expected_revision: u64,
    default_id: String,
    cards: Vec<CardUpdate>,
}

pub(crate) async fn update_llm_personas(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(update): Json<PersonasUpdate>,
) -> Response {
    personas_authorized(
        Mutation::browser(auth, generation.map(|Extension(value)| value), headers),
        update,
    )
    .await
}

pub(crate) async fn personas_authorized(auth: Mutation, update: PersonasUpdate) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    match apply_personas_checked(&auth.store(), update, auth.guard()) {
        Ok(view) => reply(StatusCode::OK, Some(view), ""),
        Err(error) => error.into_response(),
    }
}

fn apply_personas_checked(
    store: &crate::storage::Store,
    update: PersonasUpdate,
    current: crate::notify::bot_profile::MutationCheck,
) -> Result<Value, RelayError> {
    let (before, revision) = persona::load_personas(store).map_err(relay_store_error)?;
    if revision != Some(update.expected_revision) {
        return Err(RelayError::Refused(Refusal::revision_conflict(
            revision.unwrap_or(0),
        )));
    }
    if update.default_id.is_empty() {
        return Err(RelayError::Invalid(
            "llm.personas.default_id",
            "请选择默认人格卡".into(),
        ));
    }
    let mut cards = Vec::with_capacity(update.cards.len());
    for submitted in update.cards {
        let card = PersonaCard {
            id: submitted.id,
            name: submitted.name.trim().to_string(),
            content: submitted.content,
            aliases: submitted.aliases,
            depiction: submitted.depiction,
            updated_at: 0,
        };
        persona::validate_card(&card)
            .map_err(|error| RelayError::Invalid("llm.personas.cards", error.to_string()))?;
        if let Some(depiction) = card.depiction.as_ref().filter(|value| value.enabled) {
            let unchanged = before
                .card(&card.id)
                .is_some_and(|old| old.depiction.as_ref() == Some(depiction));
            if !unchanged {
                let profile = crate::notify::llm::characters::profiles::lookup(
                    store,
                    &depiction.character_id,
                )
                .map_err(|_| {
                    RelayError::Invalid("llm.personas.cards", "角色资料当前不可用".into())
                })?;
                if !profile.is_some_and(|record| record.usable) {
                    return Err(RelayError::Invalid(
                        "llm.personas.cards",
                        "请选择可用的角色资料".into(),
                    ));
                }
            }
        }
        cards.push(card);
    }
    if !cards.iter().any(|card| card.id == update.default_id) {
        return Err(RelayError::Invalid(
            "llm.personas.default_id",
            "删除当前人格前，请明确选择一张保留的人格卡".into(),
        ));
    }
    let personas = Personas {
        default_id: Some(update.default_id),
        cards,
    };
    let saved = persona::save_personas_checked(
        store,
        &personas,
        Some(update.expected_revision),
        "panel",
        crate::storage::now(),
        current,
    )
    .map_err(relay_store_error)?;
    saved_personas(store, saved)
}

fn saved_personas(store: &crate::storage::Store, saved: u64) -> Result<Value, RelayError> {
    let (personas, revision) =
        persona::load_personas(store).map_err(|error| relay_store_error(error).committed())?;
    if revision != Some(saved) {
        return Err(
            RelayError::Refused(Refusal::revision_conflict(revision.unwrap_or(0))).committed(),
        );
    }
    Ok(persona_table_view(&personas, revision))
}

#[cfg(test)]
#[path = "personas_tests.rs"]
mod tests;
