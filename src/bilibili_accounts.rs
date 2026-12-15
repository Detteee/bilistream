//! Local, encrypted Bilibili account registry used by the management panel.
//!
//! The registry is an internal Store document. It is deliberately omitted
//! from portable backups and cluster settings exports. Only the selected bot
//! account continues through the existing authenticated bot failover record.

use crate::config::Credentials;
use crate::danmaku_bot::account as bot_account;
use crate::plugins::bilibili::LoginInfo;
use crate::storage::{Document, Store, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

mod login;
#[cfg(test)]
mod tests;
pub(crate) use login::{begin_login, cancel_login, commit_login, poll_login, ready_login};

pub(crate) const RECORD: &str = "bilibili-accounts-v1";
const MAX_ACCOUNTS: usize = 32;
const MAX_NAME_CHARS: usize = 128;
pub(crate) type AdmissionCheck = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Health {
    Valid,
    Invalid,
    #[default]
    Unknown,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Roles {
    restream: Option<String>,
    upload: Option<String>,
    bot: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SavedAccount {
    id: String,
    uid: u64,
    name: String,
    #[serde(default)]
    login: Option<LoginInfo>,
    #[serde(default)]
    upload_credentials: Option<Credentials>,
    #[serde(default)]
    health: Health,
    #[serde(default)]
    saved_at: u64,
}

impl std::fmt::Debug for SavedAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedAccount")
            .field("id", &self.id)
            .field("uid", &self.uid)
            .field("name", &self.name)
            .field("has_full_login", &self.login.is_some())
            .field("has_upload_credentials", &self.upload_credentials.is_some())
            .field("health", &self.health)
            .finish()
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    accounts: BTreeMap<String, SavedAccount>,
    roles: Roles,
}

impl Registry {
    fn validate(&self) -> io::Result<()> {
        if self.accounts.len() > MAX_ACCOUNTS {
            return Err(invalid("保存的账号数量超出限制"));
        }
        for (key, account) in &self.accounts {
            if account.uid == 0
                || account.id != key.as_str()
                || account.id != account.uid.to_string()
                || account.name.trim().is_empty()
                || account.name.chars().count() > MAX_NAME_CHARS
                || account.name.chars().any(char::is_control)
            {
                return Err(invalid("Bilibili 账号记录无效"));
            }
            if let Some(login) = &account.login {
                let credentials = crate::plugins::bilibili::login_credentials(login)
                    .map_err(|_| invalid("Bilibili 账号登录信息无效"))?;
                if bot_account::positive_uid(&credentials.dede_user_id) != Some(account.uid)
                    || login.token_info.mid != account.uid
                {
                    return Err(invalid("Bilibili 账号身份不一致"));
                }
            }
            if let Some(credentials) = &account.upload_credentials {
                validate_credentials(credentials, account.uid)?;
            }
            if account.login.is_none() && account.upload_credentials.is_none() {
                return Err(invalid("Bilibili 账号缺少登录信息"));
            }
        }
        for (role, id) in [
            ("restream", self.roles.restream.as_deref()),
            ("upload", self.roles.upload.as_deref()),
            ("bot", self.roles.bot.as_deref()),
        ] {
            if let Some(id) = id {
                let account = self
                    .accounts
                    .get(id)
                    .ok_or_else(|| invalid("账号用途指向不存在的账号"))?;
                let capable = match role {
                    "upload" => account.upload_credentials.is_some() || account.login.is_some(),
                    _ => account.login.is_some(),
                };
                if !capable {
                    return Err(invalid("所选账号缺少该用途需要的登录信息"));
                }
            }
        }
        Ok(())
    }

    fn account_for(&self, id: &str) -> io::Result<&SavedAccount> {
        self.accounts
            .get(id)
            .ok_or_else(|| invalid("所选 Bilibili 账号不存在"))
    }

    fn role(&self, role: Role) -> &Option<String> {
        match role {
            Role::Restream => &self.roles.restream,
            Role::Upload => &self.roles.upload,
            Role::Bot => &self.roles.bot,
        }
    }

    fn role_mut(&mut self, role: Role) -> &mut Option<String> {
        match role {
            Role::Restream => &mut self.roles.restream,
            Role::Upload => &mut self.roles.upload,
            Role::Bot => &mut self.roles.bot,
        }
    }

    fn role_json(&self) -> Value {
        json!({
            "restream": self.roles.restream,
            "upload": self.roles.upload,
            "bot": self.roles.bot,
        })
    }

    fn public_json(&self, revision: u64, restream_uid: Option<u64>) -> Value {
        let accounts = self
            .accounts
            .values()
            .map(|account| {
                json!({
                    "id": account.id,
                    "uid": account.uid,
                    "name": account.name,
                    "health": account.health,
                    "capabilities": {
                        "restream": account.login.is_some() && account.health != Health::Invalid,
                        "upload": account.upload_credentials.is_some()
                            || (account.login.is_some() && account.health != Health::Invalid),
                        "bot": account.login.is_some()
                            && account.health != Health::Invalid
                            && Some(account.uid) != restream_uid,
                    }
                })
            })
            .collect::<Vec<_>>();
        json!({
            "revision": revision,
            "accounts": accounts,
            "roles": self.role_json(),
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Role {
    Restream,
    Upload,
    Bot,
}

impl Role {
    pub(crate) fn parse(value: &str) -> io::Result<Self> {
        match value {
            "restream" => Ok(Self::Restream),
            "upload" => Ok(Self::Upload),
            "bot" => Ok(Self::Bot),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "未知的 Bilibili 账号用途",
            )),
        }
    }
}

#[derive(Clone)]
pub(crate) struct NewAccount {
    pub uid: u64,
    pub name: String,
    pub login: LoginInfo,
}

impl std::fmt::Debug for NewAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewAccount")
            .field("uid", &self.uid)
            .field("name", &self.name)
            .field("login", &"[redacted]")
            .finish()
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn conflict() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "账号设置已变化，请刷新后重试")
}

fn validate_credentials(credentials: &Credentials, expected_uid: u64) -> io::Result<()> {
    if credentials.sessdata.is_empty()
        || credentials.bili_jct.is_empty()
        || bot_account::positive_uid(&credentials.dede_user_id) != Some(expected_uid)
    {
        return Err(invalid("Bilibili 投稿登录信息无效"));
    }
    Ok(())
}

fn account_from_login(login: LoginInfo, name: String, saved_at: u64) -> io::Result<SavedAccount> {
    let credentials = crate::plugins::bilibili::login_credentials(&login)
        .map_err(|_| invalid("Bilibili 账号登录信息无效"))?;
    let uid = bot_account::positive_uid(&credentials.dede_user_id)
        .ok_or_else(|| invalid("Bilibili 账号身份无效"))?;
    if login.token_info.mid != uid {
        return Err(invalid("Bilibili 账号身份不一致"));
    }
    let name = normalize_name(name, uid);
    Ok(SavedAccount {
        id: uid.to_string(),
        uid,
        name,
        login: Some(login),
        upload_credentials: None,
        health: Health::Valid,
        saved_at,
    })
}

fn account_from_upload(credentials: Credentials, saved_at: u64) -> io::Result<SavedAccount> {
    let uid = bot_account::positive_uid(&credentials.dede_user_id)
        .ok_or_else(|| invalid("Bilibili 投稿账号身份无效"))?;
    validate_credentials(&credentials, uid)?;
    Ok(SavedAccount {
        id: uid.to_string(),
        uid,
        name: format!("Bilibili 账号 {uid}"),
        login: None,
        upload_credentials: Some(credentials),
        health: Health::Unknown,
        saved_at,
    })
}

fn upsert_login_account(
    registry: &mut Registry,
    login: LoginInfo,
    name_hint: Option<String>,
    saved_at: u64,
    preserve_upload_credentials: bool,
) -> io::Result<String> {
    let uid = login.token_info.mid;
    let id = uid.to_string();
    let name = name_hint
        .or_else(|| {
            registry
                .accounts
                .get(&id)
                .map(|account| account.name.clone())
        })
        .unwrap_or_else(|| format!("Bilibili 账号 {uid}"));
    let mut account = account_from_login(login, name, saved_at)?;
    if preserve_upload_credentials {
        if let Some(existing) = registry.accounts.get(&id) {
            if serde_json::to_value(&existing.login).map_err(io::Error::other)?
                == serde_json::to_value(&account.login).map_err(io::Error::other)?
            {
                account.upload_credentials = existing.upload_credentials.clone();
            }
        }
    }
    registry.accounts.insert(id.clone(), account);
    Ok(id)
}

/// Keep the account manager aligned when an existing role-specific QR flow is
/// still used elsewhere in the application.
pub(crate) fn sync_role_login_tx(
    tx: &mut Transaction<'_>,
    role: Role,
    login: LoginInfo,
    name_hint: Option<String>,
    bot_update: Option<(bot_account::WriterGuard, u64)>,
) -> io::Result<bool> {
    let Some(document) = tx.read(RECORD)? else {
        return Ok(false);
    };
    let (mut registry, _) = parse_document(Some(document))?;
    if !matches!(role, Role::Bot)
        && registry.roles.bot.as_deref() == Some(login.token_info.mid.to_string().as_str())
    {
        let (guard, bot_revision) = bot_update.ok_or_else(conflict)?;
        let identity = registry.account_for(&login.token_info.mid.to_string())?;
        bot_account::assign_saved_tx(
            tx,
            bot_revision,
            guard,
            login.clone(),
            bot_account::Identity {
                uid: identity.uid,
                name: identity.name.clone(),
            },
            true,
        )?;
    }
    let id = upsert_login_account(
        &mut registry,
        login,
        name_hint,
        crate::storage::now(),
        !matches!(role, Role::Upload),
    )?;
    *registry.role_mut(role) = Some(id);
    registry.validate()?;
    let documents = role_documents(tx)?;
    validate_effective_roles(&registry, &documents)?;
    tx.write(
        RECORD,
        serde_json::to_value(registry).map_err(io::Error::other)?,
    )?;
    Ok(true)
}

pub(crate) fn sync_bot_record_tx(
    tx: &mut Transaction<'_>,
    record: &bot_account::Record,
) -> io::Result<bool> {
    let Some(document) = tx.read(RECORD)? else {
        return Ok(false);
    };
    let (mut registry, _) = parse_document(Some(document))?;
    match (&record.login, &record.identity) {
        (Some(login), Some(identity)) => {
            let id = identity.uid.to_string();
            // A standby can use this UID for its node-local restream login.
            // The synchronized bot record retains the dedicated session.
            if registry.roles.restream.as_deref() != Some(id.as_str()) {
                upsert_login_account(
                    &mut registry,
                    login.clone(),
                    Some(identity.name.clone()),
                    record.refreshed_at,
                    true,
                )?;
                let account = registry.accounts.get_mut(&id).ok_or_else(conflict)?;
                account.health = match record.health {
                    bot_account::Health::Valid => Health::Valid,
                    bot_account::Health::Invalid => Health::Invalid,
                    bot_account::Health::Unknown => Health::Unknown,
                };
            }
            registry.roles.bot = Some(id);
        }
        (None, None) => registry.roles.bot = None,
        _ => return Err(invalid("直播间助手账号记录无效")),
    }
    registry.validate()?;
    tx.write(
        RECORD,
        serde_json::to_value(registry).map_err(io::Error::other)?,
    )?;
    Ok(true)
}

pub(crate) fn clear_bot_tx(tx: &mut Transaction<'_>) -> io::Result<bool> {
    let Some(document) = tx.read(RECORD)? else {
        return Ok(false);
    };
    let (mut registry, _) = parse_document(Some(document))?;
    if registry.roles.bot.take().is_none() {
        return Ok(false);
    }
    registry.validate()?;
    tx.write(
        RECORD,
        serde_json::to_value(registry).map_err(io::Error::other)?,
    )?;
    Ok(true)
}

fn normalize_name(name: String, uid: u64) -> String {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return format!("Bilibili 账号 {uid}");
    }
    name.chars().take(MAX_NAME_CHARS).collect()
}

fn parse_document(document: Option<Document>) -> io::Result<(Registry, u64)> {
    match document {
        None => Ok((Registry::default(), 0)),
        Some(document) if document.value.is_null() => Ok((Registry::default(), document.revision)),
        Some(document) => {
            let registry: Registry = serde_json::from_value(document.value)
                .map_err(|_| invalid("Bilibili 账号列表格式无效"))?;
            registry.validate()?;
            Ok((registry, document.revision))
        }
    }
}

fn load(store: &Store) -> io::Result<(Registry, u64)> {
    parse_document(store.read(RECORD)?)
}

/// On first opening the manager, seed it from accounts already held in the
/// legacy role stores. Later reads never overwrite account-manager choices.
pub(crate) fn initialize(
    store: &Store,
    upload_credentials: Option<Credentials>,
) -> io::Result<u64> {
    store.transaction(move |tx| {
        if let Some(document) = tx.read(RECORD)? {
            let (_, revision) = parse_document(Some(document))?;
            return Ok(revision);
        }

        let mut registry = Registry::default();
        let now = crate::storage::now();
        if let Some(document) = tx.read("cookies.json")? {
            if let Ok(login) = serde_json::from_value::<LoginInfo>(document.value) {
                if let Ok(mut account) =
                    account_from_login(login, String::new(), document.updated_at)
                {
                    account.health = Health::Unknown;
                    registry.roles.restream = Some(account.id.clone());
                    registry.accounts.insert(account.id.clone(), account);
                }
            }
        }
        if let Some(document) = tx.read(bot_account::RECORD)? {
            if let Ok((record, _)) = bot_account::parse(Some(document)) {
                if let (Some(login), Some(identity)) = (record.login, record.identity) {
                    if let Ok(account) = account_from_login(login, identity.name, now) {
                        let mut account = account;
                        account.health = match record.health {
                            bot_account::Health::Valid => Health::Valid,
                            bot_account::Health::Invalid => Health::Invalid,
                            bot_account::Health::Unknown => Health::Unknown,
                        };
                        account.saved_at = record.refreshed_at;
                        registry.roles.bot = Some(account.id.clone());
                        registry
                            .accounts
                            .entry(account.id.clone())
                            .or_insert(account);
                    }
                }
            }
        }
        if let Some(credentials) = upload_credentials {
            if let Ok(account) = account_from_upload(credentials, now) {
                registry.roles.upload = Some(account.id.clone());
                registry
                    .accounts
                    .entry(account.id.clone())
                    .and_modify(|existing| {
                        existing.upload_credentials = account.upload_credentials.clone();
                    })
                    .or_insert(account);
            }
        }
        registry.validate()?;
        tx.write(
            RECORD,
            serde_json::to_value(registry).map_err(io::Error::other)?,
        )
    })
}

pub(crate) fn restream_credentials_from_value(value: &Value) -> io::Result<Option<Credentials>> {
    let (registry, _) = parse_document(Some(Document {
        value: value.clone(),
        revision: 0,
        updated_at: 0,
        predecessor: None,
    }))?;
    let Some(id) = registry.roles.restream.as_deref() else {
        return Ok(None);
    };
    let account = registry.account_for(id)?;
    let login = account
        .login
        .as_ref()
        .ok_or_else(|| invalid("转播账号缺少完整登录信息"))?;
    crate::plugins::bilibili::login_credentials(login)
        .map(Some)
        .map_err(|_| invalid("转播账号登录信息无效"))
}

pub(crate) fn restream_login(store: &Store) -> io::Result<Option<(u64, String, LoginInfo, u64)>> {
    let Some(document) = store.read(RECORD)? else {
        return Ok(None);
    };
    let (registry, revision) = parse_document(Some(document.clone()))?;
    let Some(id) = registry.roles.restream.as_deref() else {
        return Ok(None);
    };
    let account = registry.account_for(id)?;
    let Some(login) = account.login.clone() else {
        return Err(invalid("转播账号缺少完整登录信息"));
    };
    Ok(Some((revision, id.to_owned(), login, account.saved_at)))
}

pub(crate) fn credentials_for_role(store: &Store, role: Role) -> io::Result<Option<Credentials>> {
    let Some(document) = store.read(RECORD)? else {
        return Ok(None);
    };
    let (registry, _) = parse_document(Some(document))?;
    let Some(id) = registry.role(role).as_deref() else {
        return Ok(None);
    };
    let account = registry.account_for(id)?;
    if matches!(role, Role::Upload) {
        if let Some(credentials) = &account.upload_credentials {
            return Ok(Some(credentials.clone()));
        }
    }
    if account.health == Health::Invalid {
        return Err(invalid("Bilibili 账号登录已失效，请重新登录"));
    }
    if let Some(login) = &account.login {
        return crate::plugins::bilibili::login_credentials(login)
            .map(Some)
            .map_err(|_| invalid("Bilibili 账号登录信息无效"));
    }
    account
        .upload_credentials
        .clone()
        .map(Some)
        .ok_or_else(|| invalid("所选 Bilibili 账号缺少登录信息"))
}

pub(crate) fn restream_updated_at(store: &Store) -> io::Result<Option<u64>> {
    let Some(document) = store.read(RECORD)? else {
        return Ok(None);
    };
    let (registry, _) = parse_document(Some(document.clone()))?;
    let Some(id) = registry.roles.restream.as_deref() else {
        return Ok(None);
    };
    let account = registry.account_for(id)?;
    Ok(Some(account.saved_at))
}

pub(crate) fn is_role_assigned(store: &Store, role: Role) -> io::Result<bool> {
    Ok(load(store)?.0.role(role).is_some())
}

pub(crate) fn bot_is_selected(store: &Store, uid: u64) -> io::Result<bool> {
    let (registry, _) = load(store)?;
    Ok(registry.roles.bot.as_deref() == Some(uid.to_string().as_str()))
}

pub(crate) fn public_snapshot(store: &Store) -> io::Result<Value> {
    let docs = store.read_many(&[RECORD, "cookies.json", bot_account::RECORD])?;
    let registry_doc = docs.get(RECORD).cloned();
    let (registry, revision) = parse_document(registry_doc)?;
    let restream_uid = effective_restream_uid(&registry, &docs)?;
    Ok(registry.public_json(revision, restream_uid))
}

fn effective_restream_uid(
    registry: &Registry,
    documents: &std::collections::HashMap<String, Document>,
) -> io::Result<Option<u64>> {
    if let Some(id) = registry.roles.restream.as_deref() {
        return Ok(Some(registry.account_for(id)?.uid));
    }
    let Some(document) = documents.get("cookies.json") else {
        return Ok(None);
    };
    let login: LoginInfo = match serde_json::from_value(document.value.clone()) {
        Ok(login) => login,
        Err(_) => return Ok(None),
    };
    let credentials = crate::plugins::bilibili::login_credentials(&login)
        .map_err(|_| invalid("本节点现有转播账号无效"))?;
    Ok(bot_account::positive_uid(&credentials.dede_user_id))
}

fn role_documents(tx: &Transaction<'_>) -> io::Result<std::collections::HashMap<String, Document>> {
    let mut documents = std::collections::HashMap::new();
    for name in ["cookies.json", bot_account::RECORD] {
        if let Some(document) = tx.read(name)? {
            documents.insert(name.to_owned(), document);
        }
    }
    Ok(documents)
}

fn effective_bot_uid(
    registry: &Registry,
    documents: &std::collections::HashMap<String, Document>,
) -> io::Result<Option<u64>> {
    if let Some(id) = registry.roles.bot.as_deref() {
        return Ok(Some(registry.account_for(id)?.uid));
    }
    let Some(document) = documents.get(bot_account::RECORD).cloned() else {
        return Ok(None);
    };
    let (record, _) = bot_account::parse(Some(document))?;
    Ok(record.identity.map(|identity| identity.uid))
}

fn validate_effective_roles(
    registry: &Registry,
    documents: &std::collections::HashMap<String, Document>,
) -> io::Result<()> {
    if effective_restream_uid(registry, documents)?
        .zip(effective_bot_uid(registry, documents)?)
        .is_some_and(|(restream, bot)| restream == bot)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "直播间助手账号须与当前转播账号使用不同的 Bilibili UID",
        ));
    }
    Ok(())
}

fn save_account(
    store: &Store,
    expected_revision: u64,
    new_account: NewAccount,
    bot_update: Option<(bot_account::WriterGuard, u64)>,
    admission: AdmissionCheck,
) -> io::Result<u64> {
    let account = account_from_login(new_account.login, new_account.name, crate::storage::now())?;
    if account.uid != new_account.uid {
        return Err(invalid("扫码账号身份不一致"));
    }
    store.transaction(move |tx| {
        if !admission() {
            return Err(conflict());
        }
        let (mut registry, revision) = parse_document(tx.read(RECORD)?)?;
        if revision != expected_revision {
            return Err(conflict());
        }
        let id = account.id.clone();
        let bot_selected = registry.roles.bot.as_deref() == Some(id.as_str());
        registry.accounts.insert(id.clone(), account.clone());
        registry.validate()?;
        if bot_selected {
            let (guard, bot_revision) = bot_update.ok_or_else(conflict)?;
            bot_account::assign_saved_tx(
                tx,
                bot_revision,
                guard,
                account
                    .login
                    .clone()
                    .ok_or_else(|| invalid("直播间助手需要完整登录信息"))?,
                bot_account::Identity {
                    uid: account.uid,
                    name: account.name.clone(),
                },
                true,
            )?;
        }
        tx.write(
            RECORD,
            serde_json::to_value(registry).map_err(io::Error::other)?,
        )
    })
}

pub(crate) fn assign_role(
    store: &Store,
    expected_revision: u64,
    role: Role,
    account_id: Option<String>,
    cfg: Option<crate::config::Config>,
    admission: AdmissionCheck,
) -> io::Result<u64> {
    let bot_guard = if matches!(role, Role::Bot) {
        let cfg = cfg
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "请先完成转播账号设置"))?;
        Some(bot_account::WriterGuard::capture(store, cfg)?.with_admission(admission.clone()))
    } else {
        None
    };
    let bot_revision = matches!(role, Role::Bot)
        .then(|| store.revision(bot_account::RECORD))
        .transpose()?
        .flatten()
        .unwrap_or(0);

    store.transaction(move |tx| {
        if !admission() {
            return Err(conflict());
        }
        let (mut registry, revision) = parse_document(tx.read(RECORD)?)?;
        if revision != expected_revision {
            return Err(conflict());
        }
        let selected = account_id
            .as_deref()
            .map(|id| registry.account_for(id).cloned())
            .transpose()?;
        if let Some(account) = &selected {
            let capable = match role {
                Role::Upload => {
                    account.upload_credentials.is_some()
                        || (account.login.is_some() && account.health != Health::Invalid)
                }
                _ => account.login.is_some() && account.health != Health::Invalid,
            };
            if !capable {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "所选账号缺少该用途需要的登录信息",
                ));
            }
        }
        *registry.role_mut(role) = account_id;
        registry.validate()?;
        if !matches!(role, Role::Bot) || selected.is_some() {
            validate_effective_roles(&registry, &role_documents(tx)?)?;
        }

        if matches!(role, Role::Bot) {
            let guard = bot_guard.ok_or_else(conflict)?;
            match selected {
                Some(account) => {
                    let login = account
                        .login
                        .ok_or_else(|| invalid("直播间助手需要完整的 Bilibili 登录信息"))?;
                    let identity = bot_account::Identity {
                        uid: account.uid,
                        name: account.name,
                    };
                    bot_account::assign_saved_tx(
                        tx,
                        bot_revision,
                        guard,
                        login,
                        identity,
                        account.health == Health::Valid,
                    )?;
                }
                None => {
                    bot_account::clear_tx(tx, bot_revision, guard)?;
                }
            }
        }
        tx.write(
            RECORD,
            serde_json::to_value(registry).map_err(io::Error::other)?,
        )
    })
}

pub(crate) fn remove_account(
    store: &Store,
    expected_revision: u64,
    account_id: String,
    admission: AdmissionCheck,
) -> io::Result<u64> {
    store.transaction(move |tx| {
        if !admission() {
            return Err(conflict());
        }
        let (mut registry, revision) = parse_document(tx.read(RECORD)?)?;
        if revision != expected_revision {
            return Err(conflict());
        }
        if registry.roles.restream.as_deref() == Some(&account_id)
            || registry.roles.upload.as_deref() == Some(&account_id)
            || registry.roles.bot.as_deref() == Some(&account_id)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "请先解除此账号的所有用途，再移除账号",
            ));
        }
        if registry.accounts.remove(&account_id).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Bilibili 账号不存在",
            ));
        }
        registry.validate()?;
        tx.write(
            RECORD,
            serde_json::to_value(registry).map_err(io::Error::other)?,
        )
    })
}

pub(crate) fn update_login(
    store: &Store,
    expected_revision: u64,
    account_id: String,
    login: LoginInfo,
) -> io::Result<u64> {
    store.transaction(move |tx| {
        let (mut registry, revision) = parse_document(tx.read(RECORD)?)?;
        if revision != expected_revision {
            return Err(conflict());
        }
        let account = registry
            .accounts
            .get_mut(&account_id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Bilibili 账号不存在"))?;
        if login.token_info.mid != account.uid {
            return Err(invalid("Bilibili 登录身份与已保存账号不一致"));
        }
        account.login = Some(login);
        account.health = Health::Valid;
        account.saved_at = crate::storage::now();
        registry.validate()?;
        tx.write(
            RECORD,
            serde_json::to_value(registry).map_err(io::Error::other)?,
        )
    })
}
