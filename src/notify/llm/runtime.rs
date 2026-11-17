use std::{sync::Arc, time::Duration};

use super::live;
use crate::{config::Config, notify::runtime_facts, storage::Store};

pub(crate) struct Runtime {
    store: Arc<Store>,
    config: Config,
}

impl Runtime {
    pub(crate) fn from_store(store: &Arc<Store>) -> Option<Self> {
        let config = serde_json::from_value(store.read("config.json").ok()??.value).ok()?;
        Some(Self {
            store: Arc::clone(store),
            config,
        })
    }

    fn selection(&self, query: &str) -> Result<runtime_facts::Selection, &'static str> {
        if query.chars().count() > 128 {
            return Err("请只给节点名称和运行问题");
        }
        let query = query.to_lowercase();
        let nodes = std::iter::once(self.config.cluster.node_id.as_str())
            .chain(
                self.config
                    .cluster
                    .peers
                    .iter()
                    .map(|peer| peer.node_id.as_str()),
            )
            .filter(|node| !node.is_empty() && mentions_node(&query, node))
            .take(8)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        runtime_facts::Selection::from_config(&self.config, &nodes)
    }

    pub(crate) async fn read(
        &self,
        query: &str,
    ) -> Result<(String, live::Guard), &'static str> {
        let selection = self.selection(query)?;
        let facts = runtime_facts::snapshot(&self.config, &selection)?;
        let adopted = facts.adopt();
        let store = Arc::clone(&self.store);
        let captured = selection.clone();
        let current: live::Guard = Arc::new(move || {
            store
                .read("config.json")
                .ok()
                .flatten()
                .and_then(|document| serde_json::from_value::<Config>(document.value).ok())
                .is_some_and(|config| adopted.is_current(&config, &captured))
        });
        let now = crate::storage::now();
        let mut projection = serde_json::json!({"current":serde_json::from_str::<serde_json::Value>(&facts.json()).unwrap_or_default(),
            "meaning":"active=选定推流节点，holder=助手节点，restream=实际推流节点；发送记录才证明通知发送者；聊天夸张不能作为硬件根因。",
            "history":null,"partial":false});
        let history_needed = [
            "故障", "失联", "切换", "接任", "刚才", "之前", "通知", "恢复",
        ]
        .iter()
        .any(|term| query.contains(term));
        if history_needed {
            let mut window = runtime_facts::Window::recent(now as i64);
            window.include_delivery = query.contains("通知") || query.contains("发送");
            match runtime_facts::recent(
                &self.config,
                &selection,
                window,
                tokio::time::Instant::now() + Duration::from_secs(3),
            )
            .await
            {
                Ok(history) => {
                    projection["history"] =
                        serde_json::from_str(&history.json()).unwrap_or_default();
                }
                Err(_) => {
                    projection["partial"] = true.into();
                    projection["history"] = "unavailable".into();
                }
            }
        }
        if !current() {
            return Err("运行来源在读取期间已改变");
        }
        Ok((bounded(projection), current))
    }
}

fn mentions_node(query: &str, node: &str) -> bool {
    let node = node.to_lowercase();
    query.match_indices(&node).any(|(start, matched)| {
        let identifier =
            |character: char| character.is_ascii_alphanumeric() || matches!(character, '_' | '-');
        query[..start]
            .chars()
            .next_back()
            .is_none_or(|character| !identifier(character))
            && query[start + matched.len()..]
                .chars()
                .next()
                .is_none_or(|character| !identifier(character))
    })
}

fn bounded(mut value: serde_json::Value) -> String {
    loop {
        let text = value.to_string();
        if text.len() <= 2048 {
            return text;
        }
        value["partial"] = true.into();
        let mut removed = false;
        for pointer in ["/history/rows", "/current/nodes", "/current/restream"] {
            if let Some(rows) = value
                .pointer_mut(pointer)
                .and_then(serde_json::Value::as_array_mut)
            {
                if rows.len() > 1 {
                    rows.pop();
                    removed = true;
                    break;
                }
            }
        }
        if !removed {
            if value["history"].is_object() {
                value["history"] = "truncated".into();
            } else {
                return "{\"partial\":true,\"reason\":\"runtime_output_limit\"}".into();
            }
        }
    }
}

pub(crate) fn schema() -> serde_json::Value {
    serde_json::json!({"name":"runtime_status","description":"按需读已配置节点的当前运行事实及相关近期记录。区分实际转播节点、聊天助手节点和通知发送节点；不能操作节点。节点故障、切换、恢复相关问题才用，一轮最多一次。缺失或旧记录不能推断当前根因。","parameters":{"type":"object","properties":{"query":{"type":"string","maxLength":128}},"required":["query"],"additionalProperties":false}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_node_names_require_identifier_boundaries() {
        assert!(mentions_node("jp故障刚从jp切到ca", "JP"));
        assert!(mentions_node("现在是 ca 在转播", "ca"));
        assert!(!mentions_node("character reference", "ca"));
        assert!(!mentions_node("jpy和us-east", "jp"));
        assert!(!mentions_node("us-east", "us"));
    }

    #[test]
    fn combined_runtime_projection_drops_whole_rows_with_byte_budget() {
        let rows = (0..8)
            .map(|index| serde_json::json!({"id":index,"text":"故障状态".repeat(100)}))
            .collect::<Vec<_>>();
        let text = bounded(
            serde_json::json!({"current":{"nodes":rows.clone()},"history":{"rows":rows},"partial":false}),
        );
        assert!(text.len() <= 2048);
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["partial"], true);
    }
}
