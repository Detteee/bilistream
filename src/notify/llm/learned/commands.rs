use super::*;
use rusqlite::Transaction;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Create {
    pub operation: operations::OperationKey,
    #[serde(flatten)]
    pub content: Content,
    pub audience: Audience,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Decision {
    Accept,
    Disable,
    Reject,
    MarkSeen,
    Edit,
    SetExpiry,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Command {
    pub operation: operations::OperationKey,
    pub id: String,
    pub expected_revision: u64,
    pub action: Decision,
    pub content: Option<serde_json::Value>,
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Proposal {
    pub content: Content,
    pub audience: Audience,
    pub evidence: Vec<Evidence>,
    pub replaces: Option<Target>,
    pub expires_at: Option<u64>,
}

#[derive(Serialize)]
pub(crate) struct Correction {
    pub operation: operations::OperationKey,
    pub content: Content,
    pub audience: Audience,
    pub principal: String,
    pub excerpt: String,
}

/// An authenticated administrator explicitly replaces the statement for this
/// exact subject and community. Automatic proposals never use this command.
pub(crate) fn correct(
    store: &Store,
    request: &Correction,
    current: &dyn Fn() -> bool,
) -> Result<operations::OperationReceipt, Error> {
    if !matches!(request.audience, Audience::Community { .. }) || !allowed(store, &request.audience)
    {
        return Err(Error::Revoked);
    }
    request.content.validate()?;
    let subject = match &request.content {
        Content::Fact { subject, .. } => subject,
        Content::Term { term, .. } => term,
        Content::Expression { .. } => return Err(Error::Invalid("correction_kind")),
    };
    let id = format!(
        "li_{}",
        operations::hash_json(&(
            "administrator_correction",
            &request.audience,
            request.content.kind(),
            knowledge::retrieval::normalize(subject),
        ))
    );
    operations::ensure_operation_capacity(store, &request.operation, current)?;
    knowledge::replication::edit_with_guarded(store, current, |tx| {
        if let Some(receipt) =
            operations::operation_begin_in(tx, &request.operation, "learned_correction", request)?
        {
            return Ok(receipt);
        }
        if !allowed(store, &request.audience) || storage::denied_in(tx, &id)? {
            return Err(Error::Revoked);
        }
        let now = crate::storage::now();
        let before = storage::item_in(tx, &id)?;
        let mut item = before.clone().unwrap_or_else(|| Item {
            id: id.clone(),
            revision: 0,
            content: request.content.clone(),
            audience: request.audience.clone(),
            state: State::Enabled,
            seen_at: Some(now),
            created_at: now,
            updated_at: now,
            expires_at: None,
            evidence: vec![],
            replaces: None,
            prior: vec![],
        });
        if before.is_some() {
            retain_prior(&mut item);
        }
        item.revision = advance(item.revision)?;
        item.content = request.content.clone();
        item.state = State::Enabled;
        item.updated_at = now;
        item.evidence = vec![Evidence {
            source: Source::Operator {
                principal: request.principal.clone(),
                operation_id: request.operation.id.clone(),
            },
            audience: request.audience.clone(),
            observed_at: now,
            excerpt: request.excerpt.clone(),
            context: None,
        }];
        storage::write_in(tx, &item)?;
        operations::operation_finish_in(
            tx,
            &request.operation,
            "learned_correction",
            request,
            version(&item),
        )
    })
}

fn version(item: &Item) -> operations::OperationResult {
    operations::OperationResult::Entries {
        entries: vec![operations::EntryVersion {
            id: item.id.clone(),
            revision: item.revision,
        }],
    }
}
fn authored(audience: &Audience, operation: &operations::OperationKey, at: u64) -> Vec<Evidence> {
    vec![Evidence {
        source: Source::Operator {
            principal: "webui_operator".into(),
            operation_id: operation.id.clone(),
        },
        audience: audience.clone(),
        observed_at: at,
        excerpt: "管理员编写此内容；该署名不构成事实核验".into(),
        context: None,
    }]
}
fn allowed(store: &Store, audience: &Audience) -> bool {
    scopes(store).is_ok_and(|choices| choices.iter().any(|choice| &choice.audience == audience))
}

pub(crate) fn create(
    store: &Store,
    request: &Create,
    current: &dyn Fn() -> bool,
) -> Result<operations::OperationReceipt, Error> {
    if !allowed(store, &request.audience) {
        return Err(Error::Revoked);
    }
    request.content.validate()?;
    operations::ensure_operation_capacity(store, &request.operation, current)?;
    knowledge::replication::edit_with_guarded(store, current, |tx| {
        if let Some(receipt) =
            operations::operation_begin_in(tx, &request.operation, "learned_create", request)?
        {
            return Ok(receipt);
        }
        if !allowed(store, &request.audience) {
            return Err(Error::Revoked);
        }
        let at = crate::storage::now();
        let item = Item {
            id: format!("li_{}", operations::hash_json(&request.operation)),
            revision: 1,
            content: request.content.clone(),
            audience: request.audience.clone(),
            state: State::Enabled,
            seen_at: Some(at),
            created_at: at,
            updated_at: at,
            expires_at: None,
            evidence: authored(&request.audience, &request.operation, at),
            replaces: None,
            prior: vec![],
        };
        storage::write_in(tx, &item)?;
        operations::operation_finish_in(
            tx,
            &request.operation,
            "learned_create",
            request,
            version(&item),
        )
    })
}

pub(crate) fn command(
    store: &Store,
    request: &Command,
    current: &dyn Fn() -> bool,
) -> Result<operations::OperationReceipt, Error> {
    operations::ensure_operation_capacity(store, &request.operation, current)?;
    knowledge::replication::edit_with_guarded(store, current, |tx| {
        if let Some(receipt) =
            operations::operation_begin_in(tx, &request.operation, "learned_command", request)?
        {
            return Ok(receipt);
        }
        let mut item = storage::item_in(tx, &request.id)?.ok_or(Error::NotFound)?;
        if item.revision != request.expected_revision {
            return Err(Error::Conflict(item.revision));
        }
        if !allowed(store, &item.audience) {
            return Err(Error::Revoked);
        }
        let at = crate::storage::now();
        if !matches!(request.action, Decision::Edit | Decision::SetExpiry)
            && request.content.is_some()
        {
            return Err(Error::Invalid("learned_command_content"));
        }
        match request.action {
            Decision::MarkSeen => item.seen_at = Some(at),
            Decision::Reject => {
                storage::deny_in(tx, &item, at)?;
                item.revision = advance(item.revision)?;
                return operations::operation_finish_in(
                    tx,
                    &request.operation,
                    "learned_command",
                    request,
                    version(&item),
                );
            }
            Decision::Edit => {
                let review_again = item.is_chat_fact();
                let content = Content::from_payload(
                    item.content.kind(),
                    request
                        .content
                        .clone()
                        .ok_or(Error::Invalid("learned_content"))?,
                )?;
                retain_prior(&mut item);
                item.content = content;
                if review_again {
                    item.state = State::Pending;
                } else {
                    item.evidence = authored(&item.audience, &request.operation, at);
                }
                item.revision = advance(item.revision)?;
                item.updated_at = at;
            }
            Decision::SetExpiry => {
                if item.content.kind() != Kind::Fact {
                    return Err(Error::Invalid("learned_expiry_kind"));
                }
                let value = request
                    .content
                    .as_ref()
                    .and_then(serde_json::Value::as_object)
                    .filter(|fields| fields.len() == 1)
                    .and_then(|fields| fields.get("expires_at"))
                    .ok_or(Error::Invalid("learned_expiry"))?;
                let expiry = match value {
                    serde_json::Value::Null => None,
                    value => Some(
                        value
                            .as_u64()
                            .filter(|when| {
                                *when > at.max(item.created_at) && *when <= i64::MAX as u64
                            })
                            .ok_or(Error::Invalid("learned_expiry"))?,
                    ),
                };
                item.expires_at = expiry;
                item.revision = advance(item.revision)?;
                item.updated_at = at;
            }
            Decision::Disable => {
                item.state = State::Disabled;
                item.revision = advance(item.revision)?;
                item.updated_at = at;
            }
            Decision::Accept => {
                if !super::sources_current_for_publication(store, &item)
                    || item.expires_at.is_some_and(|expires| expires <= at)
                {
                    return Err(Error::Revoked);
                }
                if let Some(target) = &item.replaces {
                    let old = storage::item_in(tx, &target.id)?.ok_or(Error::NotFound)?;
                    if old.revision != target.revision {
                        return Err(Error::Conflict(old.revision));
                    }
                    if old.audience != item.audience
                        || old.content.kind() != item.content.kind()
                        || old.state != State::Enabled
                    {
                        return Err(Error::Invalid("learned_replacement"));
                    }
                    storage::deny_in(tx, &item, at)?;
                    item.prior = old.prior.clone();
                    item.prior.push(PriorRevision {
                        revision: old.revision,
                        content: old.content,
                        evidence: old.evidence,
                        updated_at: old.updated_at,
                    });
                    if item.prior.len() > 4 {
                        item.prior.remove(0);
                    }
                    item.id = old.id;
                    item.created_at = old.created_at;
                    item.revision = advance(old.revision)?;
                    item.replaces = None;
                } else {
                    item.revision = advance(item.revision)?;
                }
                item.state = State::Enabled;
                item.updated_at = at;
                item.seen_at = Some(at);
            }
        }
        storage::write_in(tx, &item)?;
        if matches!(request.action, Decision::Accept) {
            crate::notify::llm::learner::storage::accepted_in(tx, &request.id, &item.id)?;
        }
        operations::operation_finish_in(
            tx,
            &request.operation,
            "learned_command",
            request,
            version(&item),
        )
    })
}

#[derive(Debug)]
pub(crate) enum ProposalWrite {
    Created(Box<Item>),
    Existing,
    Duplicate,
    Denied,
}

#[cfg(test)]
impl ProposalWrite {
    pub(crate) fn created(self) -> Option<Item> {
        match self {
            Self::Created(item) => Some(*item),
            _ => None,
        }
    }
}

/// Called within the learner's reserved output transaction. Proposals remain
/// pending until an explicit decision; item validation is independent per result.
pub(crate) fn propose_in(
    store: &Store,
    tx: &Transaction<'_>,
    proposal: &Proposal,
    at: u64,
) -> Result<ProposalWrite, Error> {
    let item = proposal_item(proposal, at);
    validate(&item)?;
    if storage::denied_in(tx, &item.id)? {
        return Ok(ProposalWrite::Denied);
    }
    if storage::item_in(tx, &item.id)?.is_some() {
        return Ok(ProposalWrite::Existing);
    }
    if item.is_chat_fact() && storage::duplicate_fact_in(store, tx, &item, at)? {
        return Ok(ProposalWrite::Duplicate);
    }
    storage::capacity_in(tx, 1, encode(&item)?.len() + 128)?;
    storage::write_in(tx, &item)?;
    Ok(ProposalWrite::Created(Box::new(item)))
}

pub(crate) fn item_for_receipt(
    store: &Store,
    receipt: &operations::OperationReceipt,
) -> Result<Option<Item>, Error> {
    let operations::OperationResult::Entries { entries } = &receipt.result else {
        return Ok(None);
    };
    let Some(version) = entries.first() else {
        return Ok(None);
    };
    let item = storage::item_in(&knowledge::open(store)?, &version.id)?;
    Ok(item.filter(|item| item.revision == version.revision))
}

fn retain_prior(item: &mut Item) {
    item.prior.push(PriorRevision {
        revision: item.revision,
        content: item.content.clone(),
        evidence: item.evidence.clone(),
        updated_at: item.updated_at,
    });
    if item.prior.len() > 4 {
        item.prior.remove(0);
    }
}

/// Validate each producer result before the reserved commit. Invalid neighbors
/// cannot discard an otherwise supported proposal.
pub(crate) fn validate_proposal(proposal: &Proposal, at: u64) -> Result<(), Error> {
    validate(&proposal_item(proposal, at))
}
fn proposal_item(proposal: &Proposal, at: u64) -> Item {
    Item {
        id: format!("li_{}", operations::hash_json(proposal)),
        revision: 1,
        content: proposal.content.clone(),
        audience: proposal.audience.clone(),
        state: State::Pending,
        seen_at: None,
        created_at: at,
        updated_at: at,
        expires_at: proposal.expires_at,
        evidence: proposal.evidence.clone(),
        replaces: proposal.replaces.clone(),
        prior: vec![],
    }
}
pub(crate) fn proposal_current_for_publication(store: &Store, proposal: &Proposal) -> bool {
    super::sources_current_for_publication(store, &proposal_item(proposal, crate::storage::now()))
}
