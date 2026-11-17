//! Pure one-time conversion. Only the fenced transition persists its result.

use super::*;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LegacyBinding {
    pub persona_id: String,
    /// None records an explicit unbound/retired intent. An absent binding row
    /// is different and may qualify for the old effective builtin association.
    pub depiction: Option<PersonaDepiction>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Prepared {
    pub document: PersonaDoc,
    pub orphan_bindings: Vec<LegacyBinding>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct LegacyDoc {
    revision: u64,
    #[serde(rename = "updated_by")]
    _updated_by: String,
    #[serde(rename = "updated_at")]
    _updated_at: u64,
    default_id: String,
    cards: Vec<LegacyCard>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct LegacyCard {
    id: String,
    name: String,
    content: String,
    updated_at: u64,
}

pub(crate) fn prepare(
    previous: Option<Document>,
    aliases: &[String],
    bindings: &[LegacyBinding],
    implicit_builtin: Option<PersonaDepiction>,
    writer: &str,
    at: u64,
) -> io::Result<Prepared> {
    let old: LegacyDoc = previous
        .map(|document| serde_json::from_value(document.value))
        .transpose()
        .map_err(|_| invalid("旧人格内容无法转换"))?
        .unwrap_or_default();
    let selected = if old.cards.iter().any(|card| card.id == old.default_id) {
        old.default_id
    } else {
        BUILTIN_CARD_ID.to_string()
    };
    let mut cards: Vec<PersonaCard> = old
        .cards
        .into_iter()
        .map(|card| PersonaCard {
            id: card.id,
            name: card.name,
            // The old prompt path substituted the shipped text for blank cards.
            // Materialize that effective text once; future blank text stays blank.
            content: if card.content.trim().is_empty() {
                super::super::llm::prompt::DEFAULT_PERSONA.to_string()
            } else {
                card.content
            },
            aliases: Vec::new(),
            depiction: None,
            updated_at: card.updated_at,
        })
        .collect();
    if !cards.iter().any(|card| card.id == BUILTIN_CARD_ID) {
        cards.push(PersonaCard {
            id: BUILTIN_CARD_ID.to_string(),
            name: "大肥鱼".to_string(),
            content: super::super::llm::prompt::DEFAULT_PERSONA.to_string(),
            aliases: Vec::new(),
            depiction: None,
            updated_at: at,
        });
    }
    let mut seen = HashSet::new();
    for binding in bindings {
        if !valid_id(&binding.persona_id) || !seen.insert(&binding.persona_id) {
            return Err(invalid("旧人格形象绑定无效或重复"));
        }
    }
    for card in &mut cards {
        if card.id == selected {
            card.aliases = aliases.to_vec();
        }
        card.depiction = match bindings
            .iter()
            .find(|binding| binding.persona_id == card.id)
        {
            Some(binding) => binding.depiction.clone(),
            None if card.id == BUILTIN_CARD_ID => implicit_builtin.clone(),
            None => None,
        };
    }
    let orphan_bindings = bindings
        .iter()
        .filter(|binding| !cards.iter().any(|card| card.id == binding.persona_id))
        .cloned()
        .collect();
    let document = PersonaDoc {
        schema: SCHEMA,
        revision: old
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("人格版本已耗尽"))?,
        updated_by: writer.to_string(),
        updated_at: at,
        default_id: selected,
        cards,
    };
    validate_persona_copy(&document)?;
    Ok(Prepared {
        document,
        orphan_bindings,
    })
}
