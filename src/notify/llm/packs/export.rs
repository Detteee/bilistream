use std::collections::BTreeSet;
use std::io::{Cursor, Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{Error, PackFile, PackManifest};
use crate::notify::assistant_operations as operations;
use crate::notify::llm::knowledge::{self, lineage, DocKind};
use crate::storage::Store;

const MAX_FILES: usize = 16;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 1024 * 1024;
const PROVENANCE: &str = "publication.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Extension {
    pub schema: u8,
    pub provenance_path: String,
    pub provenance_sha256: String,
    pub minimum_reader: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentRef {
    pub id: String,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub documents: Vec<DocumentRef>,
    pub id: String,
    pub title: String,
    pub version: String,
    pub license: String,
    pub attribution: String,
    pub public_confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PublishedBlock {
    id: String,
    start: usize,
    end: usize,
    text_sha256: String,
    roots: Vec<lineage::RootOrigin>,
    valid_from: Option<u64>,
    valid_until: Option<u64>,
}

impl PublishedBlock {
    pub(super) fn local(&self) -> lineage::Block {
        lineage::Block {
            id: self.id.clone(),
            start: self.start,
            end: self.end,
            text_sha256: self.text_sha256.clone(),
            origin: lineage::Origin::PublishedSnapshot {
                roots: self.roots.clone(),
            },
            public_reviewed: true,
            valid_from: self.valid_from,
            valid_until: self.valid_until,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PublishedFile {
    pub path: String,
    content_sha256: String,
    origin_document_reference: String,
    document_revision: u64,
    pub blocks: Vec<PublishedBlock>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Provenance {
    schema: u8,
    public_publisher_id: String,
    pub files: Vec<PublishedFile>,
}

fn bad(message: &str) -> Error {
    Error::BadManifest(message.into())
}

fn root_hash(files: &[PackFile]) -> String {
    let mut digests = files
        .iter()
        .map(|file| (&file.path, &file.content_sha256))
        .collect::<Vec<_>>();
    digests.sort_unstable();
    operations::hash_json(&(1u8, digests))
}

fn read_file(directory: &Path, relative: &str, maximum: usize) -> Result<Vec<u8>, Error> {
    if relative.contains(['\\', ':'])
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(Error::BadPath);
    }
    let relative = super::safe_rel_path(relative)?;
    let mut path = directory.to_path_buf();
    for component in relative.components() {
        path.push(component);
        if std::fs::symlink_metadata(&path)
            .map_err(|error| Error::Io(error.to_string()))?
            .file_type()
            .is_symlink()
        {
            return Err(Error::BadPath);
        }
    }
    let mut body = Vec::new();
    std::fs::File::open(path)
        .map_err(|error| Error::Io(error.to_string()))?
        .take(maximum as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|error| Error::Io(error.to_string()))?;
    if body.len() > maximum {
        return Err(Error::Capacity("publication_file"));
    }
    Ok(body)
}

pub(super) fn validate_directory(
    directory: &Path,
    manifest: &PackManifest,
) -> Result<Option<Provenance>, Error> {
    let Some(extension) = &manifest.publication else {
        return Ok(None);
    };
    if extension.schema != 1
        || extension.minimum_reader != 3
        || extension.provenance_path != PROVENANCE
    {
        return Err(bad("不支持此出版来源格式"));
    }
    if manifest.files.len() > MAX_FILES + 1 || manifest.content_sha256 != root_hash(&manifest.files)
    {
        return Err(bad("出版清单摘要不匹配"));
    }
    let encoded = serde_json::to_vec(manifest).map_err(|error| bad(&error.to_string()))?;
    let raw = read_file(directory, PROVENANCE, MAX_METADATA_BYTES)?;
    if raw.len() + encoded.len() > MAX_METADATA_BYTES
        || lineage::digest(&raw) != extension.provenance_sha256
    {
        return Err(bad("出版来源摘要不匹配"));
    }
    let provenance: Provenance =
        serde_json::from_slice(&raw).map_err(|error| bad(&error.to_string()))?;
    if provenance.schema != 1
        || provenance.files.is_empty()
        || provenance.files.len() > MAX_FILES
        || provenance.public_publisher_id.len() != 32
        || !provenance
            .public_publisher_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(bad("出版来源格式无效"));
    }
    let mut paths = BTreeSet::new();
    let mut total = 0;
    for file in &manifest.files {
        if !paths.insert(file.path.to_lowercase()) {
            return Err(bad("出版文件路径重复"));
        }
        let body = read_file(
            directory,
            &file.path,
            knowledge::MAX_DOC_BYTES.max(MAX_METADATA_BYTES),
        )?;
        if file.bytes != body.len() as u64 || lineage::digest(&body) != file.content_sha256 {
            return Err(bad("出版文件摘要不匹配"));
        }
        if file.path == PROVENANCE {
            if file.uploadable {
                return Err(bad("出版来源不能作为正文导入"));
            }
            continue;
        }
        total += body.len();
        if total > MAX_BODY_BYTES || body.len() > knowledge::MAX_DOC_BYTES || !file.uploadable {
            return Err(Error::Capacity("publication_body"));
        }
        let published = provenance
            .files
            .iter()
            .find(|published| published.path == file.path)
            .ok_or_else(|| bad("缺少文件出版来源"))?;
        if published.content_sha256 != file.content_sha256
            || !lineage::valid_id(&published.origin_document_reference)
            || published.document_revision == 0
        {
            return Err(bad("出版文件版本无效"));
        }
        let body = std::str::from_utf8(&body).map_err(|_| bad("正文不是 UTF-8"))?;
        let publication = lineage::DocumentPublication {
            document_id: published.origin_document_reference.clone(),
            document_revision: published.document_revision,
            body_sha256: published.content_sha256.clone(),
            metadata_revision: 1,
            blocks: published.blocks.iter().map(PublishedBlock::local).collect(),
            routes: Vec::new(),
        };
        publication
            .validate_body(body)
            .map_err(|error| bad(&error.to_string()))?;
        if publication.blocks.iter().any(|block| {
            block
                .origin
                .roots()
                .iter()
                .any(|root| root.source_text_sha256 != block.text_sha256)
        }) {
            return Err(bad("出版快照正文不能改写原来源块"));
        }
    }
    if !paths.contains(PROVENANCE)
        || manifest.files.len() != provenance.files.len() + 1
        || provenance
            .files
            .iter()
            .map(|file| &file.path)
            .collect::<BTreeSet<_>>()
            .len()
            != provenance.files.len()
    {
        return Err(bad("出版文件集合不匹配"));
    }
    Ok(Some(provenance))
}

pub(crate) fn build(store: &Store, request: &Request) -> Result<Vec<u8>, Error> {
    if !request.public_confirmed
        || !lineage::valid_id(&request.id)
        || request.documents.is_empty()
        || request.documents.len() > MAX_FILES
        || [&request.title, &request.version, &request.license]
            .iter()
            .any(|text| text.trim().is_empty() || text.chars().count() > 160)
        || request.attribution.chars().count() > 1024
    {
        return Err(bad("请确认公开正文、版本、许可和所选文件"));
    }
    let mut conn = knowledge::open(store).map_err(|error| bad(&error.to_string()))?;
    let tx = conn
        .transaction()
        .map_err(|error| bad(&error.to_string()))?;
    let publisher =
        knowledge::publication::origin_in(&tx).map_err(|error| bad(&error.to_string()))?;
    let mut documents = Vec::new();
    let mut files = Vec::new();
    let mut published = Vec::new();
    let mut ids = BTreeSet::new();
    let mut bytes = 0usize;
    let mut uses = Vec::new();
    for reference in &request.documents {
        if !lineage::valid_id(&reference.id) || !ids.insert(&reference.id) {
            return Err(bad("所选文档重复或无效"));
        }
        let document = knowledge::read_document_in(&tx, &reference.id)
            .map_err(|error| bad(&error.to_string()))?
            .ok_or_else(|| bad("文档已不存在"))?;
        if document.meta.revision != reference.revision
            || document.meta.kind != DocKind::Document
            || !document.meta.scope.visible_to(None)
        {
            return Err(bad("文档版本或公开范围已变化"));
        }
        let publication = lineage::load_for_doc(&tx, &document.meta, &document.body)
            .map_err(|error| bad(&error.to_string()))?;
        let mut blocks = Vec::new();
        if let Some(publication) = publication {
            for block in publication.blocks {
                if !lineage::block_current(store, &tx, &block, knowledge::now_secs())
                    .map_err(|error| bad(&error.to_string()))?
                {
                    return Err(bad("存在已失效来源块，请先重新整理"));
                }
                uses.push(lineage::DocumentUse {
                    document_id: document.meta.id.clone(),
                    document_revision: document.meta.revision,
                    block_id: Some(block.id.clone()),
                    text_sha256: block.text_sha256.clone(),
                });
                blocks.push(PublishedBlock {
                    id: block.id,
                    start: block.start,
                    end: block.end,
                    text_sha256: block.text_sha256,
                    roots: block.origin.roots().to_vec(),
                    valid_from: block.valid_from,
                    valid_until: block.valid_until,
                });
            }
        }
        bytes += document.body.len();
        if bytes > MAX_BODY_BYTES {
            return Err(Error::Capacity("publication_body"));
        }
        let path = format!("{}.md", document.meta.id);
        let sha256 = lineage::digest(document.body.as_bytes());
        files.push(PackFile {
            path: path.clone(),
            title: document.meta.title,
            bytes: document.body.len() as u64,
            uploadable: true,
            priority: 0,
            suggested_scope: Some("all_assistant_groups".into()),
            content_sha256: sha256.clone(),
        });
        published.push(PublishedFile {
            path: path.clone(),
            content_sha256: sha256,
            origin_document_reference: document.meta.id,
            document_revision: document.meta.revision,
            blocks,
        });
        documents.push((path, document.body.into_bytes()));
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    published.sort_by(|left, right| left.path.cmp(&right.path));
    let provenance = serde_json::to_vec_pretty(&Provenance {
        schema: 1,
        public_publisher_id: publisher,
        files: published,
    })
    .map_err(|error| bad(&error.to_string()))?;
    let provenance_sha256 = lineage::digest(&provenance);
    files.push(PackFile {
        path: PROVENANCE.into(),
        title: "公开出版来源".into(),
        bytes: provenance.len() as u64,
        uploadable: false,
        priority: 0,
        suggested_scope: None,
        content_sha256: provenance_sha256.clone(),
    });
    let manifest = PackManifest {
        id: request.id.clone(),
        name: String::new(),
        title: request.title.clone(),
        version: request.version.clone(),
        description: "明确选择并确认的公开资料；派生段保留原始出版来源，外部副本不承诺实时撤回。"
            .into(),
        tags: Vec::new(),
        suggested_scope: "all_assistant_groups".into(),
        license: request.license.clone(),
        attribution: request.attribution.clone(),
        content_sha256: root_hash(&files),
        max_upload_bytes: knowledge::MAX_DOC_BYTES as u64,
        files,
        publication: Some(Extension {
            schema: 1,
            provenance_path: PROVENANCE.into(),
            provenance_sha256,
            minimum_reader: 3,
        }),
    };
    let manifest = serde_json::to_vec_pretty(&manifest).map_err(|error| bad(&error.to_string()))?;
    if manifest.len() + provenance.len() > MAX_METADATA_BYTES {
        return Err(Error::Capacity("publication_metadata"));
    }
    documents.push((super::MANIFEST.into(), manifest));
    documents.push((PROVENANCE.into(), provenance));
    documents.sort_by(|left, right| left.0.cmp(&right.0));
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (path, body) in documents {
        zip.start_file(
            path,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )
        .map_err(|error| bad(&error.to_string()))?;
        zip.write_all(&body)
            .map_err(|error| Error::Io(error.to_string()))?;
    }
    let archive = zip
        .finish()
        .map_err(|error| bad(&error.to_string()))?
        .into_inner();
    let current = knowledge::open(store).map_err(|error| bad(&error.to_string()))?;
    for reference in &request.documents {
        if knowledge::read_document_in(&current, &reference.id)
            .map_err(|error| bad(&error.to_string()))?
            .is_none_or(|doc| doc.meta.revision != reference.revision)
        {
            return Err(bad("导出期间文档版本已变化"));
        }
    }
    if !lineage::uses_current(store, &uses) {
        return Err(bad("导出期间来源已失效"));
    }
    Ok(archive)
}

#[cfg(test)]
mod tests;
