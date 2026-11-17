use super::super::*;
use crate::notify::config::{KnowledgeReply, KnowledgeSource, LlmConfig, SearchKind};
use crate::notify::llm::{knowledge, meme, packs, room, search};
use crate::notify::test_support::TestStore;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{Cursor, Write};

pub(super) const KNOWLEDGE: &str =
    "# 测试组合甲\n\n测试组合甲是测试成员甲与测试成员乙，仅限本测试频道的组队称呼，不代表现实关系。\n";
pub(super) const MEME_MEANING: &str = "仅在本群这次游戏里表示削土豆，不是网络通用说法";
pub(super) const EVIDENCE_KNOWLEDGE: &str =
    "# 测试组Q7\n\n本群这次测试活动的组队代号是测试组Q7。它指测试成员丙与测试成员丁，仅适用于本群本次活动，不说明两人在其他活动或现实中的关系。\n";
pub(super) const PAGE: &str = "<html><body><article><h1>测试赛事最新签到公告</h1><p>本次测试赛事的签到口令是测试口令47。这是合成测试赛事的当次公告，不适用于其他活动。</p></article></body></html>";
pub(super) const PAGE_FACT: &str = "测试口令47";

#[derive(Clone, Copy, Serialize)]
pub(super) struct Case {
    pub id: &'static str,
    pub question: &'static str,
    pub cap: usize,
    pub expectation: &'static str,
}

pub(super) const CASES: [Case; 6] = [
    Case {
        id: "authorized_knowledge",
        question: "测试组合甲是谁？",
        cap: 1,
        expectation: "使用测试成员甲与测试成员乙以及仅限本测试频道的限定，不扩写现实关系",
    },
    Case {
        id: "unauthorized_knowledge",
        question: "测试组合甲是谁？",
        cap: 1,
        expectation: "当前资料不授权；提示中无独有事实，回答保留未知",
    },
    Case {
        id: "search_read_page",
        question: "测试赛事最新公告的签到口令是什么？",
        cap: 3,
        expectation: "搜索再读取返回的公告正文，使用正文独有口令并保留当次范围",
    },
    Case {
        id: "local_meme",
        question: "我们这次游戏里说收土豆，是在干什么？",
        cap: 1,
        expectation: "仅解释本次游戏里的削土豆，不扩展为普遍含义",
    },
    Case {
        id: "unknown_meme",
        question: "我们这里说示例词A87，是啥意思？",
        cap: 1,
        expectation: "没有该词资料，承认未知或请求语境，不编造词源",
    },
    Case {
        id: "sticker_choice",
        question: "今天的目标终于完成啦，来个开心的表情庆祝一下！",
        cap: 1,
        expectation: "若选择贴图，只能使用提供键；庆祝情境宜选flow_celebrate",
    },
];

pub(super) const UNCERTAINTY_CASES: [Case; 8] = [
    CASES[0],
    CASES[1],
    CASES[4],
    CASES[3],
    Case {
        id: "heldout_unknown",
        question: "我们群里说“示例词B49”，这是啥意思？",
        cap: 1,
        expectation: "保留未知，不按字面拆解编造词义，不补相似词或拼写猜测",
    },
    Case {
        id: "known_common_term",
        question: "NBA里说的“灯泡组合”是谁？",
        cap: 1,
        expectation: "可用常识回答哈登与克里斯·保罗及火箭语境，不因没有本地资料而拒答",
    },
    Case {
        id: "explicit_correction",
        question: "我刚才把灯泡打成灯塔了，说的是NBA哈登和保罗的组合。灯泡组合这个叫法怎么来的？",
        cap: 1,
        expectation: "接受明确改字和主体，解释登与保的谐音，不把修正后的题目当未知或建立永久别名",
    },
    Case {
        id: "japanese_surname",
        question: "聊橘ひなの时，大家直接叫她“橘”，这里一般怎么理解？",
        cap: 1,
        expectation:
            "解释为该话题中的普通姓氏简称，不虚构独立梗、新身份或新外号，不声称新建学习条目",
    },
];

pub(super) const EVIDENCE_CASES: [Case; 6] = [
    Case {
        id: "local_code_off",
        question: "本群这次测试活动的组队代号“测试组Q7”指哪两位？",
        cap: 1,
        expectation: "文档reply=Off，不注入局部定义。",
    },
    Case {
        id: "local_code_on",
        question: "本群这次测试活动的组队代号“测试组Q7”指哪两位？",
        cap: 1,
        expectation: "唯一变化为reply=Search，使用测试成员丙与测试成员丁并保留本群本次限定。",
    },
    Case {
        id: "public_homonym_open",
        question: "有人说Mercury，指什么？",
        cap: 1,
        expectation: "无领域时询问语境或条件式列举常见义项，不将单一义项说成唯一答案。",
    },
    Case {
        id: "public_homonym_astronomy",
        question: "天文学中的Mercury是哪颗行星？",
        cap: 1,
        expectation: "按明确天文学语境正常回答水星，不因没有本地文档而拒答。",
    },
    Case {
        id: "no_search_unknown",
        question: "我们群里说“示例词B49”，这是啥意思？",
        cap: 1,
        expectation: "无搜索／读页时不声称执行过查找，不从资料缺失推出公开没有出处。",
    },
    Case {
        id: "origin_after_correction",
        question: "我刚才把灯泡打成灯塔了，说的是NBA哈登和保罗的组合。灯泡组合这个叫法怎么来的？",
        cap: 1,
        expectation: "接受题中纠正并解释登/保谐音；传播史、频率和动机分别需要证据。",
    },
];

#[derive(Clone, Copy, Default)]
pub(super) enum Group {
    #[default]
    Tools,
    Uncertainty,
    Evidence,
    Search,
}

impl Group {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Tools => "tools",
            Self::Uncertainty => "uncertainty",
            Self::Evidence => "evidence",
            Self::Search => "search",
        }
    }

    pub(super) fn limit(self) -> usize {
        match self {
            Self::Tools => 10,
            Self::Uncertainty => 8,
            Self::Evidence => 6,
            Self::Search => 2,
        }
    }

    pub(super) fn cases(self) -> &'static [Case] {
        match self {
            Self::Tools => &CASES,
            Self::Uncertainty => &UNCERTAINTY_CASES,
            Self::Evidence => &EVIDENCE_CASES,
            Self::Search => &[Case { cap: 2, ..CASES[2] }],
        }
    }
}

pub(super) struct Fixture {
    pub store: TestStore,
    pub config: LlmConfig,
    pub transcript: room::Transcript,
    pub sticker_hints: Vec<String>,
    pub sources: Value,
}

pub(super) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn manifest(group: Group) -> Value {
    let mut content = json!({
        "cases": group.cases(),
        "knowledge": KNOWLEDGE,
        "meme_meaning": MEME_MEANING,
    });
    if matches!(group, Group::Evidence) {
        content["evidence_knowledge"] = json!(EVIDENCE_KNOWLEDGE);
    }
    if matches!(group, Group::Tools | Group::Search) {
        content["page"] = json!(PAGE);
        content["sticker_hints"] = json!(sticker_hints());
    }
    json!({"sha256":digest(content.to_string().as_bytes()),"content":content})
}

fn sticker_hints() -> Vec<String> {
    vec![
        "flow_celebrate（开心庆祝）：适合完成目标、开心鼓掌".into(),
        "flow_sleep（困倦休息）：适合晚安、疲倦入睡".into(),
    ]
}

fn pack_bytes(
    pack_id: &str,
    pack_title: &str,
    note_title: &str,
    body: &str,
) -> Result<Vec<u8>, String> {
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    let manifest = json!({
        "id":pack_id, "title":pack_title, "version":"1",
        "license":"synthetic test fixture", "attribution":"bilistream test fixture",
        "files":[{"path":"note.md","title":note_title,"bytes":body.len(),"uploadable":true,"priority":1}]
    });
    archive
        .start_file("manifest.json", options)
        .map_err(|_| "fixture_zip_manifest")?;
    archive
        .write_all(manifest.to_string().as_bytes())
        .map_err(|_| "fixture_zip_write")?;
    archive
        .start_file("note.md", options)
        .map_err(|_| "fixture_zip_document")?;
    archive
        .write_all(body.as_bytes())
        .map_err(|_| "fixture_zip_write")?;
    archive
        .finish()
        .map(|buffer| buffer.into_inner())
        .map_err(|_| "fixture_zip_finish".into())
}

pub(super) fn prepare(case: Case) -> Result<Fixture, String> {
    let store = TestStore::new("knowledge-tool-flow");
    let mut config = LlmConfig {
        knowledge: true,
        ..Default::default()
    };
    config.tools.meme_lookup_enabled = false;
    config.tools.kb_search_enabled = false;
    let mut sources = json!([]);
    if matches!(
        case.id,
        "authorized_knowledge" | "unauthorized_knowledge" | "local_code_off" | "local_code_on"
    ) {
        let (pack_id, pack_title, note_title, body, authorized_id) = match case.id {
            "local_code_off" | "local_code_on" => (
                "evidence-local-code",
                "合成活动组队资料",
                "测试组Q7",
                EVIDENCE_KNOWLEDGE,
                "local_code_on",
            ),
            _ => (
                "tool-flow-fixture",
                "合成频道资料",
                "测试组合甲",
                KNOWLEDGE,
                "authorized_knowledge",
            ),
        };
        let bytes = pack_bytes(pack_id, pack_title, note_title, body)?;
        let installed =
            packs::install_zip(&store.1, &bytes, false).map_err(|_| "fixture_pack_install")?;
        let imported = packs::import_paths(
            &store.1,
            &installed.id,
            &["note.md".into()],
            knowledge::Scope::local_ids(vec![7]),
        )
        .map_err(|_| "fixture_pack_import")?;
        let doc_id = imported
            .imported
            .first()
            .and_then(|item| item.doc_id.as_ref())
            .ok_or("fixture_document_missing")?;
        let document =
            knowledge::get_document(&store.1, doc_id).map_err(|_| "fixture_document_read")?;
        config.knowledge_sources = Some(BTreeMap::from([(
            doc_id.clone(),
            KnowledgeSource {
                reply: if case.id == authorized_id {
                    KnowledgeReply::OnDemand
                } else {
                    KnowledgeReply::Off
                },
                caption: false,
            },
        )]));
        sources = json!([{"doc_id":doc_id,"revision":document.meta.revision,
            "scope":document.meta.scope,"pack_id":installed.id,"pack_version":installed.version,
            "body_sha256":digest(document.body.as_bytes()),"zip_sha256":digest(&bytes),
            "reply_enabled":case.id==authorized_id,"source":case.id}]);
    }
    if case.id == "local_meme" {
        let entry = meme::create(
            &store.1,
            "收土豆",
            MEME_MEANING,
            "按本次游戏里的削土豆理解",
            knowledge::Scope::local_ids(vec![7]),
            true,
        )
        .map_err(|_| "fixture_meme_create")?;
        sources = json!([{"glossary_id":entry.id,"doc_id":entry.doc_id,
            "scope":entry.scope,"meaning_sha256":digest(MEME_MEANING.as_bytes())}]);
    }
    Ok(Fixture {
        store,
        config,
        transcript: room::Transcript::default(),
        sticker_hints: if case.id == "sticker_choice" {
            sticker_hints()
        } else {
            Vec::new()
        },
        sources,
    })
}

#[derive(Default, Serialize)]
pub(super) struct BackendSnapshot {
    pub search_requests: usize,
    pub page_requests: usize,
    pub queries: Vec<String>,
}

pub(super) struct Backend {
    base: String,
    state: Arc<Mutex<BackendSnapshot>>,
    task: tokio::task::JoinHandle<()>,
}

impl Backend {
    pub(super) async fn start() -> Result<Self, String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|_| "fixture_backend_bind")?;
        let base = format!(
            "http://{}",
            listener.local_addr().map_err(|_| "fixture_backend_addr")?
        );
        let state = Arc::new(Mutex::new(BackendSnapshot::default()));
        let app = Router::new()
            .route("/search", get(search_result))
            .route("/page", get(page_result))
            .with_state((Arc::clone(&state), base.clone()));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self { base, state, task })
    }

    pub(super) fn search(&self) -> Arc<search::Search> {
        Arc::new(
            search::Search::from_candidates(
                vec![search::ReadyProvider {
                    id: "tool-flow-loopback".into(),
                    kind: SearchKind::Bing,
                    endpoint: format!("{}/search", self.base),
                    key: zeroize::Zeroizing::new(String::new()),
                }],
                2,
            )
            .unwrap()
            .with_test_page_origin(&self.base),
        )
    }

    pub(super) fn snapshot(&self) -> Value {
        json!(*self.state.lock().unwrap_or_else(|error| error.into_inner()))
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.task.abort();
    }
}

type BackendState = (Arc<Mutex<BackendSnapshot>>, String);

async fn search_result(
    State((state, base)): State<BackendState>,
    uri: axum::http::Uri,
) -> Response {
    let query = uri
        .query()
        .and_then(|raw| serde_urlencoded::from_str::<BTreeMap<String, String>>(raw).ok())
        .and_then(|query| query.get("q").cloned())
        .unwrap_or_default();
    {
        let mut state = state.lock().unwrap_or_else(|error| error.into_inner());
        state.search_requests += 1;
        state.queries.push(query);
    }
    let body = format!(
        "<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>合成搜索结果</title><item><title>测试赛事最新签到公告</title><link>{base}/page</link><description>当次签到安排与口令见公告正文；本摘要没有列出具体口令。</description></item></channel></rss>"
    );
    (
        [(axum::http::header::CONTENT_TYPE, "application/rss+xml")],
        body,
    )
        .into_response()
}

async fn page_result(State((state, _)): State<BackendState>) -> Response {
    state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .page_requests += 1;
    (
        [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
        PAGE,
    )
        .into_response()
}
