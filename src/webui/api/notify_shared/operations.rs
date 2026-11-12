use axum::{
    extract::Path, http::StatusCode, response::IntoResponse, response::Response, Extension, Json,
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{Binding, Mutation};
use crate::notify::llm::{knowledge::publication, learning, packs};
use crate::notify::llm::characters::profiles;
use crate::webui::api::notify_learning::profiles as character_api;
use crate::webui::api::notify::llm_api as llm;
use crate::webui::api::notify_resources::{ResourcePermit, ResourceReadPermit};
use crate::webui::api::{
    notify, notify_knowledge, notify_learning, notify_learning_manage, notify_publication,
};

#[derive(Serialize)]
pub(crate) struct Request {
    pub(crate) binding: Option<Binding>,
    #[serde(flatten)]
    pub(crate) operation: Operation,
}

impl<'de> Deserialize<'de> for Request {
    fn deserialize<Deserializer>(deserializer: Deserializer) -> Result<Self, Deserializer::Error>
    where
        Deserializer: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Envelope {
            #[serde(default)]
            binding: Option<Binding>,
            operation: String,
            payload: Value,
        }
        let raw = Envelope::deserialize(deserializer)?;
        let required = match raw.operation.as_str() {
            "providers" | "search" | "decide" => {
                &["expected_revision", "expected_secret_revision"][..]
            }
            "personas" => &["expected_revision"][..],
            _ => &[],
        };
        if required.iter().any(|key| !raw.payload[*key].is_u64()) {
            return Err(serde::de::Error::custom("保存共用设置需要原读取版本"));
        }
        let operation =
            serde_json::from_value(json!({"operation":raw.operation,"payload":raw.payload}))
                .map_err(|_| serde::de::Error::custom("共用设置操作格式无效"))?;
        Ok(Self {
            binding: raw.binding,
            operation,
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(
    tag = "operation",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum Operation {
    Settings(Empty),
    KnowledgeList(Empty),
    KnowledgeDocument(Identifier),
    MemeList(Empty),
    Packs(Empty),
    LearningList(Empty),
    LearningDetail(Identifier),
    LearningDebug(notify_learning::debug::Read),
    LearningExport(Empty),
    LearningCatalogue(learning::CatalogueQuery),
    LearningEntry(notify_learning_manage::EntryRead),
    LearningHistory(learning::HistoryQuery),
    #[serde(rename = "learning_operation")]
    LearningReceipt(learning::OperationKey),
    LearningHistoryPreview(Empty),
    LearningDeletePreview(notify_learning_manage::Targets),
    LearningLifecycle(Empty),
    PublicationPrepare(publication::PrepareRequest),
    PublicationPreview(publication::PreviewRequest),
    Administrators(Empty),
    Characters(Empty),
    CharacterCatalogue(profiles::CatalogueQuery),
    CharacterDetail(character_api::Identifier),
    CharacterInitializePreview(Empty),
    CharacterProfileDeletePreview(profiles::Target),
    PersonaPresets(Empty),
    PersonaPreview(llm::PresetPreviewBody),
    CharacterAsset(Asset),
    CharacterReferenceUploadStatus(character_api::ReferenceUploadStatus),
    CharacterReferenceRead(crate::notify::llm::characters::assets::Handle),
    PluginRead(Box<crate::webui::api::notify_plugins::Read>),
    PluginWrite(crate::webui::api::notify_plugins::Write),
    Config(Config),
    Providers(Box<llm::ProvidersUpdate>),
    Search(Box<llm::SearchUpdate>),
    Decide(Box<llm::DecideUpdate>),
    Personas(Box<llm::PersonasUpdate>),
    PersonaInstall(llm::PresetInstallBody),
    MemberName(llm::MemberNameUpdate),
    MemberDelete(llm::MemberQuery),
    MemoryDelete(llm::MemoryQuery),
    KnowledgeUpload(Upload),
    KnowledgeCreate(notify_knowledge::DocumentBody),
    KnowledgeSave(DocumentSave),
    KnowledgeDelete(Identifier),
    MemeCreate(llm::MemeBody),
    MemeBulk(llm::MemeBulkBody),
    MemeSave(MemeSave),
    MemeDelete(Identifier),
    PackImport(llm::ImportPackBody),
    LearningReview(Identifier),
    LearningRevert(Revert),
    LearningEdit(EntryEdit),
    LearningHistoryClear(learning::ClearRequest),
    LearningEntryDelete(notify_learning_manage::EntryDelete),
    LearningEntryEdit(notify_learning_manage::EntryEdit),
    LearningEntryMerge(notify_learning_manage::EntryMerge),
    LearningChangeRevert(notify_learning_manage::ChangeRevert),
    LearningChangeReview(learning::ReviewRequest),
    LearningDebugDiscard(notify_learning::debug::Discard),
    LearningActivate(Empty),
    PublicationCommit(publication::CommitRequest),
    PublicationExport(packs::export::Request),
    AdministratorSave(notify_learning::AdministratorBody),
    AdministratorDelete(notify_learning::RemoveAdministratorBody),
    CharacterSave(Box<notify_learning::CharacterBody>),
    CharacterInitialize(character_api::Initialize),
    CharacterProfileSave(Box<profiles::SaveRequest>),
    CharacterProfileDelete(profiles::DeleteRequest),
    CharacterReferenceUpload(character_api::ReferenceUpload),
}

impl Operation {
    pub(crate) fn is_read(&self) -> bool {
        matches!(
            self,
            Self::Settings(_)
                | Self::KnowledgeList(_)
                | Self::KnowledgeDocument(_)
                | Self::MemeList(_)
                | Self::Packs(_)
                | Self::LearningList(_)
                | Self::LearningDetail(_)
                | Self::LearningDebug(_)
                | Self::LearningExport(_)
                | Self::LearningCatalogue(_)
                | Self::LearningEntry(_)
                | Self::LearningHistory(_)
                | Self::LearningReceipt(_)
                | Self::LearningHistoryPreview(_)
                | Self::LearningDeletePreview(_)
                | Self::LearningLifecycle(_)
                | Self::PublicationPrepare(_)
                | Self::PublicationPreview(_)
                | Self::Administrators(_)
                | Self::Characters(_)
                | Self::CharacterCatalogue(_)
                | Self::CharacterDetail(_)
                | Self::CharacterInitializePreview(_)
                | Self::CharacterProfileDeletePreview(_)
                | Self::PersonaPresets(_)
                | Self::PersonaPreview(_)
                | Self::CharacterAsset(_)
                | Self::CharacterReferenceUploadStatus(_)
                | Self::CharacterReferenceRead(_)
                | Self::PluginRead(_)
        )
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Empty {}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identifier {
    id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Asset {
    file: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    config: LlmConfig,
    expected_revision: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LlmConfig {
    llm: Value,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Upload {
    query: llm::KnowledgeQuery,
    base64: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentSave {
    id: String,
    body: notify_knowledge::DocumentBody,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemeSave {
    id: String,
    body: llm::MemeBody,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Revert {
    id: String,
    body: notify_learning::RevertBody,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntryEdit {
    id: String,
    body: notify_learning::EditBody,
}

pub(super) enum Permit {
    Read(ResourceReadPermit),
    Write(ResourcePermit),
}

impl Permit {
    pub(super) fn admit(read: bool) -> Result<Self, Box<Response>> {
        if read {
            ResourceReadPermit::shared().map(Self::Read)
        } else {
            ResourcePermit::shared().map(Self::Write)
        }
        .map_err(|error| Box::new(error.into_response()))
    }
}

pub(super) async fn execute(auth: Mutation, operation: Operation, permit: Permit) -> Response {
    if !auth.current() {
        return super::changed();
    }
    let store = auth.store();
    let read_auth = Extension(auth.auth());
    match (operation, permit) {
        (Operation::Settings(_), Permit::Read(permit)) => permit.reply(move || {
            match notify::shared_settings_view(&store) {
                Ok(view) => notify::reply(StatusCode::OK, Some(view), ""),
                Err(error) => notify::store_error_reply(error),
            }
        }).await,
        (Operation::KnowledgeList(_), Permit::Read(permit)) => llm::list_llm_knowledge(permit, read_auth).await,
        (Operation::KnowledgeDocument(body), Permit::Read(permit)) => notify_knowledge::get_document(permit, read_auth, Path(body.id)).await,
        (Operation::MemeList(_), Permit::Read(permit)) => llm::list_llm_meme(permit, read_auth).await,
        (Operation::Packs(_), Permit::Read(permit)) => llm::list_llm_packs(permit, read_auth).await,
        (Operation::LearningList(_), Permit::Read(permit)) => notify_learning::list(permit, read_auth).await,
        (Operation::LearningDetail(body), Permit::Read(permit)) => notify_learning::detail(permit, read_auth, Path(body.id)).await,
        (Operation::LearningDebug(body), Permit::Read(permit)) => notify_learning::debug::read(permit, auth, body).await,
        (Operation::LearningCatalogue(body), Permit::Read(permit)) => notify_learning_manage::catalogue(permit, auth, body).await,
        (Operation::LearningEntry(body), Permit::Read(permit)) => notify_learning_manage::entry(permit, auth, body).await,
        (Operation::LearningHistory(body), Permit::Read(permit)) => notify_learning_manage::history(permit, auth, body).await,
        (Operation::LearningReceipt(body), Permit::Read(permit)) => notify_learning_manage::operation(permit, auth, body).await,
        (Operation::LearningHistoryPreview(_), Permit::Read(permit)) => notify_learning_manage::clear_preview(permit, auth).await,
        (Operation::LearningDeletePreview(body), Permit::Read(permit)) => notify_learning_manage::delete_preview(permit, auth, body).await,
        (Operation::LearningLifecycle(_), Permit::Read(permit)) => notify_learning_manage::lifecycle(permit, auth).await,
        (Operation::PublicationPrepare(body), Permit::Read(permit)) => notify_publication::prepare(permit, read_auth, Json(body)).await,
        (Operation::PublicationPreview(body), Permit::Read(permit)) => notify_publication::preview(permit, read_auth, Json(body)).await,
        (Operation::LearningExport(_), Permit::Read(permit)) => permit.reply(move || {
            match crate::notify::llm::learning::export_public(&store) {
                Ok(text) => notify::reply(StatusCode::OK, Some(json!({"text":text})), ""),
                Err(_) => notify::reply(StatusCode::INTERNAL_SERVER_ERROR, None, "学习记录导出未完成"),
            }
        }).await,
        (Operation::Administrators(_), Permit::Read(permit)) => notify_learning::list_administrators(permit, read_auth).await,
        (Operation::Characters(_), Permit::Read(permit)) => notify_learning::characters(permit, read_auth).await,
        (Operation::CharacterCatalogue(body), Permit::Read(permit)) => character_api::catalogue(permit,auth,body).await,
        (Operation::CharacterDetail(body), Permit::Read(permit)) => character_api::detail(permit,auth,body).await,
        (Operation::CharacterInitializePreview(_), Permit::Read(permit)) => character_api::initialize_preview(permit,auth).await,
        (Operation::CharacterProfileDeletePreview(body), Permit::Read(permit)) => character_api::delete_preview(permit,auth,body).await,
        (Operation::CharacterReferenceUploadStatus(body), Permit::Read(permit)) => character_api::reference_upload_status(permit,auth,body).await,
        (Operation::CharacterReferenceRead(body), Permit::Read(permit)) => character_api::reference_read(permit,auth,body).await,
        (Operation::PluginRead(body), Permit::Read(permit)) => crate::webui::api::notify_plugins::read(permit,auth,*body).await,
        (Operation::PluginWrite(body), Permit::Write(permit)) => crate::webui::api::notify_plugins::write(permit,auth,body).await,
        (Operation::CharacterReferenceUpload(body), Permit::Write(permit)) => character_api::reference_upload(permit,auth,body).await,
        (Operation::PersonaPresets(_), Permit::Read(_permit)) => llm::list_persona_presets().await,
        (Operation::PersonaPreview(body), Permit::Read(_permit)) => llm::preview_persona_preset(Json(body)).await,
        (Operation::CharacterAsset(body), Permit::Read(permit)) => permit.reply(move || {
            let limit = (super::RESPONSE_BYTES - 4096) / 4 * 3;
            let library = crate::notify::stickers::library(&store).ok();
            let allowed = library.as_ref().and_then(|library| library.items.iter().find(|item| item.file == body.file));
            let Some(allowed) = allowed else {
                return notify::reply(StatusCode::NOT_FOUND, None, "没有这张表情包");
            };
            if allowed.bytes > limit as u64 {
                return notify::reply(StatusCode::PAYLOAD_TOO_LARGE, None, "此文件过大，无法作为跨节点预览");
            }
            let Some((bytes, content_type)) = crate::notify::stickers::read(&store, &body.file) else {
                return notify::reply(StatusCode::NOT_FOUND, None, "没有这张表情包");
            };
            if bytes.len() > limit {
                return notify::reply(StatusCode::PAYLOAD_TOO_LARGE, None, "此文件过大，无法作为跨节点预览");
            }
            notify::reply(StatusCode::OK, Some(json!({"content_type":content_type,"base64":base64::engine::general_purpose::STANDARD.encode(bytes)})), "")
        }).await,
        (Operation::Config(body), Permit::Write(permit)) => permit.reply(move || notify::save_shared_config(auth, body.config.llm, body.expected_revision)).await,
        (Operation::Providers(body), Permit::Write(_permit)) => llm::providers_authorized(auth, *body).await,
        (Operation::Search(body), Permit::Write(_permit)) => llm::search_authorized(auth, *body).await,
        (Operation::Decide(body), Permit::Write(_permit)) => llm::decide_authorized(auth, *body).await,
        (Operation::Personas(body), Permit::Write(_permit)) => llm::personas_authorized(auth, *body).await,
        (Operation::PersonaInstall(body), Permit::Write(_permit)) => llm::persona_install_authorized(auth, body).await,
        (Operation::MemberName(body), Permit::Write(_permit)) => llm::member_name_authorized(auth, body).await,
        (Operation::MemberDelete(body), Permit::Write(_permit)) => llm::member_delete_authorized(auth, body).await,
        (Operation::MemoryDelete(body), Permit::Write(_permit)) => llm::memory_delete_authorized(auth, body).await,
        (Operation::KnowledgeUpload(body), Permit::Write(permit)) => {
            let limit = crate::notify::llm::knowledge::MAX_DOC_BYTES;
            if body.base64.len() > limit.div_ceil(3) * 4 {
                return notify::reply(StatusCode::PAYLOAD_TOO_LARGE, None, "知识文档过大");
            }
            let bytes = match base64::engine::general_purpose::STANDARD.decode(body.base64) {
                Ok(bytes) if bytes.len() <= limit => bytes,
                _ => return notify::reply(StatusCode::BAD_REQUEST, None, "知识文档编码无效"),
            };
            llm::knowledge_upload_authorized(permit, auth, body.query, bytes.into()).await
        },
        (Operation::KnowledgeCreate(body), Permit::Write(permit)) => notify_knowledge::create_authorized(permit, auth, body).await,
        (Operation::KnowledgeSave(body), Permit::Write(permit)) => notify_knowledge::save_authorized(permit, auth, body.id, body.body).await,
        (Operation::KnowledgeDelete(body), Permit::Write(permit)) => llm::knowledge_delete_authorized(permit, auth, body.id).await,
        (Operation::MemeCreate(body), Permit::Write(permit)) => llm::meme_create_authorized(permit, auth, body).await,
        (Operation::MemeBulk(body), Permit::Write(permit)) => llm::meme_bulk_authorized(permit, auth, body).await,
        (Operation::MemeSave(body), Permit::Write(permit)) => llm::meme_save_authorized(permit, auth, body.id, body.body).await,
        (Operation::MemeDelete(body), Permit::Write(permit)) => llm::meme_delete_authorized(permit, auth, body.id).await,
        (Operation::PackImport(body), Permit::Write(permit)) => llm::pack_import_authorized(permit, auth, body).await,
        (Operation::LearningReview(body), Permit::Write(permit)) => notify_learning::review_authorized(permit, auth, body.id).await,
        (Operation::LearningRevert(body), Permit::Write(permit)) => notify_learning::revert_authorized(permit, auth, body.id, body.body).await,
        (Operation::LearningEdit(body), Permit::Write(permit)) => notify_learning::edit_authorized(permit, auth, body.id, body.body).await,
        (Operation::LearningHistoryClear(body), Permit::Write(permit)) => notify_learning_manage::clear(permit, auth, body).await,
        (Operation::LearningEntryDelete(body), Permit::Write(permit)) => notify_learning_manage::delete(permit, auth, body).await,
        (Operation::LearningEntryEdit(body), Permit::Write(permit)) => notify_learning_manage::edit(permit, auth, body).await,
        (Operation::LearningEntryMerge(body), Permit::Write(permit)) => notify_learning_manage::merge(permit, auth, body).await,
        (Operation::LearningChangeRevert(body), Permit::Write(permit)) => notify_learning_manage::revert(permit, auth, body).await,
        (Operation::LearningChangeReview(body), Permit::Write(permit)) => notify_learning_manage::review(permit, auth, body).await,
        (Operation::LearningDebugDiscard(body), Permit::Write(permit)) => notify_learning::debug::discard(permit, auth, body).await,
        (Operation::LearningActivate(_), Permit::Write(permit)) => notify_learning_manage::activate(permit, auth).await,
        (Operation::PublicationCommit(body), Permit::Write(permit)) => notify_publication::commit_authorized(permit, auth, body).await,
        (Operation::PublicationExport(body), Permit::Write(permit)) => notify_publication::export_shared_authorized(permit, auth, body).await,
        (Operation::AdministratorSave(body), Permit::Write(permit)) => notify_learning::administrators_authorized(permit, auth, body).await,
        (Operation::AdministratorDelete(body), Permit::Write(permit)) => notify_learning::remove_administrator_authorized(permit, auth, body).await,
        (Operation::CharacterSave(body), Permit::Write(permit)) => notify_learning::save_character_authorized(permit, auth, *body).await,
        (Operation::CharacterInitialize(body), Permit::Write(permit)) => character_api::initialize(permit,auth,body).await,
        (Operation::CharacterProfileSave(body), Permit::Write(permit)) => character_api::save(permit,auth,*body).await,
        (Operation::CharacterProfileDelete(body), Permit::Write(permit)) => character_api::delete(permit,auth,body).await,
        _ => notify::reply(StatusCode::BAD_REQUEST, None, "共用设置操作类型不匹配"),
    }
}
