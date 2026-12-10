use super::*;
use crate::notify::relay_context::RelayContext;
use rusqlite::Connection;
use std::collections::HashSet;

mod projection;

pub(crate) const MAX_WINDOW_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceReference {
    pub version: u8,
    pub window_id: String,
    pub cited_message_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MessageRole {
    Earlier,
    New,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceMessage {
    pub message_id: String,
    pub reply_to: Option<String>,
    pub observed_at: u64,
    pub speaker: String,
    pub display_name: Option<String>,
    pub role: MessageRole,
    pub text: String,
    pub context: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceWindow {
    pub version: u8,
    pub domain: Domain,
    pub origin: Origin,
    pub audience: Audience,
    pub epoch: u64,
    pub generation: u64,
    pub link_generation: u64,
    pub contexts: Vec<RelayContext>,
    pub messages: Vec<SourceMessage>,
}

impl SourceWindow {
    pub(crate) fn id(&self) -> String {
        format!("sw_{}", operations::hash_json(self))
    }

    pub(crate) fn validate(&self) -> Result<(), Error> {
        let mut ids = HashSet::new();
        let earlier = self
            .messages
            .iter()
            .filter(|message| message.role == MessageRole::Earlier)
            .count();
        let new = self.messages.len().saturating_sub(earlier);
        if self.version != 1
            || self.epoch == 0
            || !self.domain.valid()
            || !self.origin.valid()
            || self.audience
                != (Audience::Community {
                    domain: self.domain.clone(),
                })
            || matches!(self.origin, Origin::Direct { .. })
            || self.epoch > i64::MAX as u64
            || self.generation > i64::MAX as u64
            || self.link_generation > i64::MAX as u64
            || earlier > 8
            || new == 0
            || new > 64
            || self.contexts.len() > self.messages.len()
            || encode(self)?.len() > MAX_WINDOW_BYTES
            || self
                .messages
                .iter()
                .filter(|message| message.role == MessageRole::New)
                .map(|message| message.text.chars().count())
                .sum::<usize>()
                > 8000
            || self
                .messages
                .iter()
                .filter(|message| message.role == MessageRole::Earlier)
                .map(|message| message.text.chars().count())
                .sum::<usize>()
                > 1600
        {
            return Err(Error::Invalid("learned_source_window"));
        }
        for (index, message) in self.messages.iter().enumerate() {
            if !valid_message_id(&message.message_id)
                || !ids.insert(&message.message_id)
                || message
                    .reply_to
                    .as_ref()
                    .is_some_and(|id| !valid_message_id(id) || id == &message.message_id)
                || message.observed_at == 0
                || message.observed_at > i64::MAX as u64
                || message.speaker.trim().is_empty()
                || message.speaker.len() > 512
                || message.speaker.chars().any(char::is_control)
                || message
                    .display_name
                    .as_ref()
                    .is_some_and(|name| name.len() > 512 || name.chars().any(char::is_control))
                || message.text.trim().is_empty()
                || message.text.chars().any(|character| {
                    character.is_control() && !matches!(character, '\n' | '\t' | '\r')
                })
                || (index < earlier) != (message.role == MessageRole::Earlier)
            {
                return Err(Error::Invalid("learned_source_message"));
            }
            if let Some(context) = message.context {
                let context = self
                    .contexts
                    .get(context)
                    .ok_or(Error::Invalid("learned_source_context"))?;
                if !matches!(self.origin, Origin::BiliRoom { room_id, .. } if context.valid_for(room_id, message.observed_at))
                {
                    return Err(Error::Invalid("learned_source_context"));
                }
            }
        }
        if self.contexts.iter().enumerate().any(|(index, context)| {
            self.contexts[..index].contains(context)
                || !self
                    .messages
                    .iter()
                    .any(|message| message.context == Some(index))
        }) {
            return Err(Error::Invalid("learned_source_context"));
        }
        Ok(())
    }

    pub(crate) fn current(&self, store: &Store, publication: bool) -> bool {
        let Ok(conn) = knowledge::read(store) else {
            return false;
        };
        self.current_in(store, &conn, publication)
    }

    pub(crate) fn current_in(&self, store: &Store, conn: &Connection, publication: bool) -> bool {
        let binding = if publication {
            crate::notify::scope::source_binding_current_for_publication(
                store,
                &self.origin,
                &self.domain,
                self.link_generation,
            )
        } else {
            crate::notify::scope::source_binding_current(
                store,
                &self.origin,
                &self.domain,
                self.link_generation,
            )
        };
        binding
            && crate::notify::scope::audience_current(store, &self.audience)
            && super::super::memory::community::generation(store, &self.domain)
                .is_ok_and(|generation| generation == self.generation)
            && super::super::learner::storage::epoch_in(conn).is_ok_and(|epoch| epoch == self.epoch)
    }

    pub(crate) fn validate_item(
        &self,
        item: &Item,
        reference: &SourceReference,
    ) -> Result<(), Error> {
        self.validate()?;
        if reference.version != 1
            || reference.window_id != self.id()
            || item.audience != self.audience
            || reference.cited_message_ids.len() != item.evidence.len()
            || reference.cited_message_ids.is_empty()
            || reference
                .cited_message_ids
                .iter()
                .collect::<HashSet<_>>()
                .len()
                != reference.cited_message_ids.len()
        {
            return Err(Error::Invalid("learned_source_reference"));
        }
        let mut new_evidence = false;
        for (id, evidence) in reference.cited_message_ids.iter().zip(&item.evidence) {
            let message = self
                .messages
                .iter()
                .find(|message| &message.message_id == id)
                .ok_or(Error::Invalid("learned_source_reference"))?;
            let expected = Source::Message {
                domain: self.domain.clone(),
                origin: self.origin.clone(),
                generation: self.generation,
                link_generation: self.link_generation,
                message_id: id.clone(),
                reply_to: message.reply_to.clone(),
            };
            if evidence.source != expected
                || evidence.audience != self.audience
                || evidence.observed_at != message.observed_at
                || !message.text.contains(&evidence.excerpt)
                || evidence.context.as_ref()
                    != message.context.and_then(|index| self.contexts.get(index))
            {
                return Err(Error::Invalid("learned_source_evidence"));
            }
            new_evidence |= message.role == MessageRole::New;
        }
        if !new_evidence {
            return Err(Error::Invalid("learned_source_new_evidence"));
        }
        Ok(())
    }

    pub(crate) fn render(&self) -> String {
        projection::render(self)
    }
}

pub(crate) fn reference(content: &Content) -> Option<&SourceReference> {
    match content {
        Content::Fact { source_record, .. } => source_record.as_ref(),
        _ => None,
    }
}

pub(crate) fn window_in(conn: &Connection, item: &Item) -> Result<Option<SourceWindow>, Error> {
    let Some(reference) = reference(&item.content) else {
        return Ok(None);
    };
    let window = storage::source_window_in(conn, &reference.window_id)?
        .ok_or(Error::Invalid("learned_source_missing"))?;
    window.validate_item(item, reference)?;
    Ok(Some(window))
}

#[cfg(test)]
fn render_in(conn: &Connection, item: &Item) -> Result<Option<String>, Error> {
    match window_in(conn, item)? {
        Some(window) => Ok(Some(window.render())),
        None if item.is_chat_fact() => Ok(None),
        None => Ok(Some(item.content.text())),
    }
}

pub(super) fn require_reviewable_in(conn: &Connection, item: &Item) -> Result<(), Error> {
    if item.is_chat_fact()
        && window_in(conn, item)?.is_none_or(|window| window.render().trim().is_empty())
    {
        return Err(Error::Invalid("learned_source_review_required"));
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct SelectionCache {
    windows: std::collections::HashMap<String, (SourceWindow, String)>,
}

impl SelectionCache {
    pub(crate) fn render(
        &mut self,
        conn: &Connection,
        item: &Item,
    ) -> Result<Option<String>, Error> {
        let Some(reference) = reference(&item.content) else {
            return Ok((!item.is_chat_fact()).then(|| item.content.text()));
        };
        if !self.windows.contains_key(&reference.window_id) {
            let window = window_in(conn, item)?.ok_or(Error::Invalid("learned_source_missing"))?;
            let text = window.render();
            if self.windows.len() >= 32 {
                self.windows.clear();
            }
            self.windows
                .insert(reference.window_id.clone(), (window, text));
        }
        let (window, text) = self
            .windows
            .get(&reference.window_id)
            .ok_or(Error::Invalid("learned_source_missing"))?;
        window.validate_item(item, reference)?;
        Ok(Some(text.clone()))
    }

    pub(crate) fn current(&self, store: &Store, conn: &Connection, item: &Item) -> bool {
        match reference(&item.content) {
            Some(reference) => self
                .windows
                .get(&reference.window_id)
                .is_some_and(|(window, _)| window.current_in(store, conn, false)),
            None => super::sources_current_in(store, conn, item, false),
        }
    }
}

pub(crate) fn review_in(conn: &Connection, item: &Item) -> Result<serde_json::Value, Error> {
    let window = window_in(conn, item)?;
    let text = match &window {
        Some(window) => Some(window.render()),
        None if item.is_chat_fact() => None,
        None => Some(item.content.text()),
    };
    let capacity = window
        .as_ref()
        .and(text.as_ref())
        .map(|text| knowledge::presentation::source_capacity(item, text));
    let accept_allowed = !item.is_chat_fact()
        || window.is_some() && text.as_ref().is_some_and(|text| !text.trim().is_empty());
    let kind = if window.is_some() {
        "quoted_window"
    } else if item.is_chat_fact() {
        "historical_chat"
    } else {
        "authored"
    };
    Ok(serde_json::json!({
        "kind": kind,
        "window": window,
        "text": text,
        "capacity": capacity,
        "accept_allowed": accept_allowed,
    }))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod projection_tests;
