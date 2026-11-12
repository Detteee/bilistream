use super::protocol::Selection;
use super::*;
use serde::{Deserialize, Serialize};

pub(super) fn selection(
    store: &Store,
    selected: &Selection,
) -> Result<plugins::AdoptedArtwork, learning::Error> {
    let descriptor = descriptor(store, &selected.plugin_id, &selected.source_id)?;
    let work = plugins::source::cached_work(
        store,
        &descriptor,
        &selected.work_id,
        &selected.catalogue_stamp,
        &selected.work_digest,
    )
    .map_err(|_| learning::Error::CatalogueChanged)?;
    let roles = if selected.roles.is_empty() {
        work.character_ids
            .iter()
            .map(|id| plugins::ArtworkRole {
                character_id: id.clone(),
                variant: String::new(),
            })
            .collect()
    } else {
        selected.roles.clone()
    };
    if roles
        .iter()
        .any(|role| !work.character_ids.contains(&role.character_id))
    {
        return Err(learning::Error::Invalid("plugin_selection_character"));
    }
    Ok(plugins::AdoptedArtwork {
        id: plugins::artwork_id(&descriptor.id, &work.id),
        source_id: descriptor.id,
        work_id: work.id,
        slug: work.slug,
        catalogue_stamp: selected.catalogue_stamp.clone(),
        content_digest: work.work_digest,
        revision: 0,
        generation: 0,
        updated_at: 0,
        plugin_id: Some(selected.plugin_id.clone()),
        enabled: true,
        deleted: false,
        roles,
        name: work.title,
        description: work.description,
        types: work.types,
        tags: work.tags,
        author: work.author,
        submission_credit: work.submission_credit,
        rights: work.rights,
        work_url: work.work_url,
        original_source_url: work.source_url.unwrap_or_default(),
        preview_url: work.preview_url,
        original_url: work.original_url,
        license: work.license_kind,
        license_note: work.license_note,
        reference: None,
        reference_owned: false,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MarketIndex {
    version: u32,
    plugins: Vec<MarketPlugin>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct MarketPlugin {
    id: String,
    name: String,
    version: String,
    description: String,
    author: String,
    homepage: String,
    download_url: String,
    sha256: String,
}

pub(super) fn https_url(raw: &str) -> bool {
    raw.len() <= 2048
        && !raw.chars().any(char::is_control)
        && reqwest::Url::parse(raw).is_ok_and(|url| {
            url.scheme() == "https"
                && url.domain().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        })
}

fn parse_market(bytes: &[u8]) -> Result<Vec<Value>, learning::Error> {
    let index: MarketIndex = serde_json::from_slice(bytes)
        .map_err(|_| learning::Error::Invalid("plugin_market_format"))?;
    if index.version != 1 || index.plugins.len() > 256 {
        return Err(learning::Error::Invalid(
            "plugin_market_version_or_capacity",
        ));
    }
    let mut ids = std::collections::BTreeSet::new();
    index
        .plugins
        .into_iter()
        .map(|plugin| {
            if !crate::notify::llm::characters::profiles::valid_id(&plugin.id)
                || plugin.id == plugins::IMAGE_PLUGIN
                || !ids.insert(plugin.id.clone())
                || plugin.name.trim().is_empty()
                || plugin.version.trim().is_empty()
                || [&plugin.name, &plugin.version, &plugin.author]
                    .iter()
                    .any(|text| text.len() > 512 || text.chars().any(char::is_control))
                || plugin.description.len() > 4096
                || !https_url(&plugin.download_url)
                || !https_url(&plugin.homepage)
                || plugin.sha256.len() != 64
                || !plugin.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(learning::Error::Invalid("plugin_market_entry"));
            }
            let mut value = serde_json::to_value(plugin)
                .map_err(|_| learning::Error::Invalid("plugin_market_entry"))?;
            value["kind"] = json!("characters");
            value["origin"] = json!("external");
            value["installed"] = json!(false);
            Ok(value)
        })
        .collect()
}

pub(super) async fn market(permit: ResourceReadPermit, auth: Mutation, url: String) -> Response {
    if !https_url(&url) {
        return learning_error(learning::Error::Invalid("plugin_market_url"));
    }
    let client = match crate::plugins::http::public_media_client() {
        Ok(client) => client,
        Err(_) => return learning_error(learning::Error::Invalid("plugin_market_network")),
    };
    let result = async {
        let response = client.get(url).send().await.map_err(|_| ())?;
        if !response.status().is_success() {
            return Err(());
        }
        crate::plugins::http::response_bytes_limited(response, 1024 * 1024)
            .await
            .map_err(|_| ())
    }
    .await;
    permit.reply(move || {
        if !auth.current() { return learning_error(learning::Error::Revoked); }
        match result {
            Ok(bytes) => match parse_market(&bytes) {
                Ok(market) => reply(StatusCode::OK, Some(json!({"market":market,"source_health":{"configured":true,"ok":true,"note":"已读取来源索引；安装前仍会校验插件包。"}})), ""),
                Err(problem) => learning_error(problem),
            },
            Err(()) => reply(StatusCode::BAD_GATEWAY, Some(json!({"code":"plugin_market_unavailable","outcome":"not_sent","source_health":{"configured":true,"ok":false}})), "无法读取插件索引；已安装插件与现有设置仍可管理"),
        }
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn market_rejects_false_system_entries_duplicate_ids_and_unsafe_urls() {
        let item = json!({"id":"source-characters","name":"角色库","version":"1","description":"资料","author":"作者","homepage":"https://example.org/plugin","download_url":"https://example.org/plugin.zip","sha256":"a".repeat(64)});
        let valid = json!({"version":1,"plugins":[item.clone()]});
        let result = parse_market(&serde_json::to_vec(&valid).unwrap()).unwrap();
        assert_eq!(result[0]["origin"], "external");
        assert_eq!(result[0]["installed"], false);
        for field in ["homepage", "download_url"] {
            let mut bad = valid.clone();
            bad["plugins"][0][field] = json!("http://example.org/plugin");
            assert!(parse_market(&serde_json::to_vec(&bad).unwrap()).is_err());
        }
        let mut system = valid.clone();
        system["plugins"][0]["id"] = json!(plugins::IMAGE_PLUGIN);
        assert!(parse_market(&serde_json::to_vec(&system).unwrap()).is_err());
        assert!(parse_market(
            &serde_json::to_vec(&json!({"version":1,"plugins":[item.clone(),item]})).unwrap()
        )
        .is_err());
        assert!(
            parse_market(&serde_json::to_vec(&json!({"version":2,"plugins":[]})).unwrap()).is_err()
        );
        for url in [
            "https://127.0.0.1/private.zip",
            "https://[::1]/private.zip",
            "https://2130706433/private.zip",
            "https://user@example.org/plugin.zip",
            "https://example.org/plugin.zip#fragment",
        ] {
            assert!(!https_url(url), "{url}");
        }
        assert!(https_url("https://example.org/plugin.zip?version=1"));
    }
}
