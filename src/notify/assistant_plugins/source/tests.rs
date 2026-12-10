use super::adapters::bluedafeiyu::{RAW_ORIGIN, SITE_ORIGIN};
use super::*;
use serde_json::{json, Value};

pub(super) fn descriptor() -> SourceDescriptor {
    SourceDescriptor {
        id: "test-archive".into(),
        kind: "bluedafeiyu_archive_v1".into(),
        base_url: format!("{SITE_ORIGIN}/"),
        catalogue_url: format!("{SITE_ORIGIN}/archive-data.json"),
        allowed_media_origins: vec![SITE_ORIGIN.into(), RAW_ORIGIN.into()],
        character_mappings: vec![
            CharacterMapping {
                source_character_id: "deepseek".into(),
                character_id: "deepseek.whale".into(),
                work_slugs: vec![],
            },
            CharacterMapping {
                source_character_id: "gpt".into(),
                character_id: "gpt.dragon".into(),
                work_slugs: vec![],
            },
            CharacterMapping {
                source_character_id: "git".into(),
                character_id: "git.github".into(),
                work_slugs: vec!["github-work".into()],
            },
            CharacterMapping {
                source_character_id: "git".into(),
                character_id: "git.gitlab".into(),
                work_slugs: vec!["gitlab-work".into()],
            },
        ],
    }
}

pub(super) fn fixture(count: usize) -> Value {
    json!({
        "characters":[{"id":"deepseek","name":"DeepSeek娘"},{"id":"gpt","name":"GPT娘"},{"id":"git","name":"Git三姐妹"}],
        "types":[{"id":"meme","name":"梗图"},{"id":"standing","name":"立绘"}],
        "topics":[],
        "works":(0..count).map(|index| json!({
            "id":format!("work-{index}"), "slug":format!("work-{index}"), "n":format!("作品 {index}"),
            "d":format!("有具体动作和姿态的描述 {index}"),"cid":"gpt","cids":["gpt","deepseek"],"k":["meme"],
            "tg":["快乐"],"sa":"原作者","a":"投稿者","rights":{"type":"unknown","creator":"原作者"},
            "lk":"unknown","ls":"授权未明","ln":"作者未公开许可", "i":format!("/previews/{index}.webp"),
            "l":format!("/large/{index}.webp"),"o":format!("{RAW_ORIGIN}/lmy414/ai-girl-stickers/main/originals/{index}.gif"),
            "su":"https://example.com/original", "f":"GIF","bytes":200,"w":40,"h":50,"at":index,
            "cm":"第一人称编辑评论，不能作为角色事实"
        })).collect::<Vec<_>>()
    })
}

fn parsed(value: &Value) -> Catalogue {
    parse_catalogue(&descriptor(), &serde_json::to_vec(value).unwrap(), 1234).unwrap()
}

fn query() -> ArtworkQuery {
    ArtworkQuery {
        character_id: Some("deepseek.whale".into()),
        types: vec!["meme".into()],
        ..Default::default()
    }
}

#[test]
fn adapter_refactor_preserves_current_descriptor_work_and_catalogue_digests() {
    let catalogue = parsed(&fixture(1));
    assert_eq!(
        descriptor().digest(),
        "6807636d16c2b31676db70fb876ddfa017377d6d0271cb2ba974dbc5fbf93226"
    );
    assert_eq!(
        catalogue.works[0].work_digest,
        "516a260c43eecbd3771c67fbefab5310b41bc93d071c91063e2228f06409ccbe"
    );
    assert_eq!(
        catalogue.stamp,
        "b34477768da8996eac312a741909b03964e1379bffa86cfe21c9dbadbf812990"
    );
    let roundtrip: Catalogue =
        serde_json::from_slice(&serde_json::to_vec(&catalogue).unwrap()).unwrap();
    assert_eq!(
        serde_json::to_vec(&roundtrip).unwrap(),
        serde_json::to_vec(&catalogue).unwrap()
    );
    let mut extended = fixture(1);
    extended["characters"][0]["color"] = json!("ignored taxonomy decoration");
    extended["types"][0]["icon"] = json!("ignored taxonomy decoration");
    assert_eq!(
        serde_json::to_vec(&parsed(&extended)).unwrap(),
        serde_json::to_vec(&catalogue).unwrap()
    );
}

#[test]
fn source_kind_and_origin_declarations_cannot_expand_the_adapter_policy() {
    let mut source = descriptor();
    source.kind = "unreviewed_archive_v1".into();
    assert!(source.validate().is_err());
    assert!(source.media_url("/previews/0.webp").is_err());
    assert!(parse_catalogue(&source, &serde_json::to_vec(&fixture(1)).unwrap(), 0).is_err());
    source = descriptor();
    source.allowed_media_origins = vec![RAW_ORIGIN.into()];
    assert!(source.media_url("/previews/0.webp").is_err());
    for raw in [
        "https://127.0.0.1/image.png",
        "https://fixture@raw.githubusercontent.com/lmy414/ai-girl-stickers/image.png",
        "https://raw.githubusercontent.com/lmy414/ai-girl-stickers-evil/image.png",
        "https://raw.githubusercontent.com/lmy414/ai-girl-stickers/../private/image.png",
        "https://raw.githubusercontent.com/lmy414/ai-girl-stickers/image.png#fragment",
    ] {
        assert!(source.media_url(raw).is_err(), "{raw}");
        assert!(retained_media_url(raw).is_err(), "{raw}");
    }
}

#[test]
fn normalized_catalogue_queries_do_not_depend_on_a_specific_site_layout() {
    struct FixtureAdapter;
    impl adapters::SourceAdapter for FixtureAdapter {
        fn kind(&self) -> &'static str {
            "fixture_v1"
        }
        fn validate_descriptor(&self, source: &SourceDescriptor) -> Result<(), Error> {
            (source.base_url == "https://example.org/")
                .then_some(())
                .ok_or(Error::Invalid("fixture"))
        }
        fn permits_media(&self, url: &reqwest::Url) -> bool {
            url.origin().ascii_serialization() == "https://example.org"
                && url.path().starts_with("/images/")
        }
        fn work_path(&self, slug: &str) -> String {
            format!("art/{slug}")
        }
        fn decode(&self, bytes: &[u8]) -> Result<adapters::DecodedCatalogue, Error> {
            let works = serde_json::from_slice(bytes).map_err(|_| Error::Invalid("fixture"))?;
            Ok(adapters::DecodedCatalogue {
                works,
                types: vec![Facet {
                    id: "meme".into(),
                    name: "Image".into(),
                }],
                characters: vec![
                    Facet {
                        id: "gpt".into(),
                        name: "First".into(),
                    },
                    Facet {
                        id: "deepseek".into(),
                        name: "Second".into(),
                    },
                ],
            })
        }
    }
    let mut descriptor = descriptor();
    descriptor.kind = "fixture_v1".into();
    descriptor.base_url = "https://example.org/".into();
    descriptor.catalogue_url = "https://example.org/collection".into();
    descriptor.allowed_media_origins = vec!["https://example.org".into()];
    let source = ValidatedSource {
        descriptor: &descriptor,
        adapter: &FixtureAdapter,
        base: parse_url(&descriptor.base_url).unwrap(),
        media_origins: vec![parse_url("https://example.org").unwrap()],
    };
    source.adapter.validate_descriptor(&descriptor).unwrap();
    let mut work = parsed(&fixture(1)).works.remove(0);
    work.preview_url = "/images/preview.webp".into();
    work.large_url = "/images/large.webp".into();
    work.original_url = "/images/original.gif".into();
    let bytes = serde_json::to_vec(&vec![work.clone()]).unwrap();
    let decoded = source.adapter.decode(&bytes).unwrap();
    let catalogue = normalize_catalogue(&source, decoded, 5).unwrap();
    assert_eq!(
        catalogue.works[0].work_url,
        "https://example.org/art/work-0"
    );
    assert_eq!(
        catalogue.works[0].original_url,
        "https://example.org/images/original.gif"
    );
    let page = page(&catalogue, &query(), "writer", SourceHealth::default()).unwrap();
    assert_eq!(page.total, 1);
    work.original_url = "https://example.com/unrelated.gif".into();
    let decoded = source
        .adapter
        .decode(&serde_json::to_vec(&vec![work]).unwrap())
        .unwrap();
    assert!(normalize_catalogue(&source, decoded, 6).is_err());
    assert!(descriptor.validate().is_err());
}

#[test]
fn complete_catalogue_filter_search_and_pages_include_late_and_codepicted_works() {
    let catalogue = parsed(&fixture(2001));
    let mut request = query();
    let first = page(&catalogue, &request, "writer-a", SourceHealth::default()).unwrap();
    assert_eq!(first.total, 2001);
    assert_eq!(first.items.len(), 25);
    assert_eq!(first.items[0].id, "work-2000");
    assert!(first.items[0]
        .character_ids
        .contains(&"deepseek.whale".into()));
    request.query = "描述 0".into();
    request.tags = vec!["快乐".into()];
    request.author = Some("原作者".into());
    let result = page(&catalogue, &request, "writer-a", SourceHealth::default()).unwrap();
    assert_eq!(result.total, 1);
    assert_eq!(result.items[0].id, "work-0");
    assert_eq!(result.items[0].format, "GIF");
    assert!(result.items[0].original_url.ends_with(".gif"));
    assert_eq!(result.items[0].submission_credit, "投稿者");
    assert!(!serde_json::to_string(&result.items[0])
        .unwrap()
        .contains("第一人称编辑评论"));

    // Exercise all pages on a small catalogue; the large case above guards
    // full-catalogue filtering without rescanning 2001 works for every page.
    let catalogue = parsed(&fixture(53));
    let mut request = query();
    let mut found = BTreeSet::new();
    loop {
        let result = page(&catalogue, &request, "writer-a", SourceHealth::default()).unwrap();
        for work in result.items {
            assert!(found.insert(work.id));
        }
        match result.next_cursor {
            Some(cursor) => request.cursor = Some(cursor),
            None => break,
        }
    }
    assert_eq!(found.len(), 53);
    assert!(found.contains("work-0"));
    assert!(found.contains("work-52"));
}

#[test]
fn cursors_bind_complete_query_namespace_and_catalogue_not_page_position_only() {
    let catalogue = parsed(&fixture(60));
    let mut request = query();
    request.cursor = page(&catalogue, &request, "writer-a", SourceHealth::default())
        .unwrap()
        .next_cursor;
    assert!(matches!(
        page(&catalogue, &request, "writer-b", SourceHealth::default()),
        Err(Error::Changed)
    ));
    let changed = parsed(&fixture(61));
    assert!(matches!(
        page(&changed, &request, "writer-a", SourceHealth::default()),
        Err(Error::Changed)
    ));
    request.sort = Sort::Oldest;
    assert!(matches!(
        page(&catalogue, &request, "writer-a", SourceHealth::default()),
        Err(Error::Changed)
    ));
    request.cursor = None;
    request.limit = Some(51);
    assert!(matches!(
        page(&catalogue, &request, "writer-a", SourceHealth::default()),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn git_individual_mapping_does_not_assign_entire_collection_to_every_sister() {
    let mut value = fixture(3);
    for (index, slug) in ["github-work", "gitlab-work", "unclassified-git"]
        .iter()
        .enumerate()
    {
        value["works"][index]["slug"] = json!(slug);
        value["works"][index]["cids"] = json!(["git"]);
    }
    let catalogue = parsed(&value);
    assert_eq!(catalogue.works[0].character_ids, vec!["git.github"]);
    assert_eq!(catalogue.works[1].character_ids, vec!["git.gitlab"]);
    assert!(catalogue.works[2].character_ids.is_empty());
    let request = ArtworkQuery {
        source_character_id: Some("git".into()),
        ..Default::default()
    };
    assert_eq!(
        page(&catalogue, &request, "writer", SourceHealth::default())
            .unwrap()
            .total,
        3
    );
}

#[test]
fn actual_array_types_and_complete_source_validation_reject_partial_or_unsafe_catalogues() {
    let descriptor = descriptor();
    let mut value = fixture(2);
    value["works"][0]["k"] = json!("meme");
    assert!(parse_catalogue(&descriptor, &serde_json::to_vec(&value).unwrap(), 0).is_err());
    value = fixture(2);
    value["works"][1]["id"] = json!("work-0");
    assert!(parse_catalogue(&descriptor, &serde_json::to_vec(&value).unwrap(), 0).is_err());
    value = fixture(2);
    value["works"][0]["o"] = json!("https://127.0.0.1/private.png");
    assert!(parse_catalogue(&descriptor, &serde_json::to_vec(&value).unwrap(), 0).is_err());
    value["works"][0]["o"] =
        json!("https://raw.githubusercontent.com/other/private/main/image.png");
    assert!(parse_catalogue(&descriptor, &serde_json::to_vec(&value).unwrap(), 0).is_err());
    value = fixture(1);
    value["works"][0]["cids"] = json!(["unknown"]);
    assert!(parse_catalogue(&descriptor, &serde_json::to_vec(&value).unwrap(), 0).is_err());
    let mut oversized = vec![b' '; MAX_CATALOGUE_BYTES + 1];
    oversized[0] = b'{';
    assert!(matches!(
        parse_catalogue(&descriptor, &oversized, 0),
        Err(Error::Capacity(_))
    ));
    assert!(parse_catalogue(&descriptor, b"{\"works\":[", 0).is_err());
}

#[test]
fn source_descriptor_cannot_turn_declared_source_into_an_arbitrary_proxy() {
    let mut value = descriptor();
    value.catalogue_url = "https://example.com/archive-data.json".into();
    assert!(value.validate().is_err());
    value = descriptor();
    value.allowed_media_origins.push("https://127.0.0.1".into());
    assert!(value.validate().is_err());
    value = descriptor();
    value
        .character_mappings
        .push(value.character_mappings[0].clone());
    assert!(value.validate().is_err());
}

#[test]
fn retained_blue_fish_originals_keep_exact_reviewed_repository_path_boundary() {
    let descriptor = descriptor();
    let original =
        "https://raw.githubusercontent.com/EDMOK/blue-fish-archive/main/media/orphan-browser.png";
    let mut value = fixture(1);
    value["works"][0]["o"] = json!(original);
    let catalogue = parsed(&value);
    assert_eq!(catalogue.works[0].original_url, original);
    assert_eq!(descriptor.media_url(original).unwrap(), original);
    assert_eq!(retained_media_url(original).unwrap(), original);
    for unrelated in [
        "https://raw.githubusercontent.com/EDMOK/blue-fish-archive-other/main/media/file.png",
        "https://raw.githubusercontent.com/EDMOK/blue-fish-archive/main/private/file.png",
        "https://raw.githubusercontent.com/EDMOK/blue-fish-archive/main/media/../private/file.png",
        "https://raw.githubusercontent.com/EDMOK/blue-fish-archive/other/media/file.png",
        "https://raw.githubusercontent.com/other/blue-fish-archive/main/media/file.png",
        "https://example.com/EDMOK/blue-fish-archive/main/media/file.png",
    ] {
        assert!(descriptor.media_url(unrelated).is_err(), "{unrelated}");
        assert!(retained_media_url(unrelated).is_err(), "{unrelated}");
    }
}

#[test]
#[ignore = "set BILISTREAM_ARTWORK_CATALOGUE to a reviewed public JSON snapshot"]
fn reviewed_public_catalogue_has_complete_deepseek_meme_membership() {
    let file = std::env::var("BILISTREAM_ARTWORK_CATALOGUE").unwrap();
    let catalogue = parse_catalogue(&descriptor(), &std::fs::read(file).unwrap(), 0).unwrap();
    let result = page(&catalogue, &query(), "review", SourceHealth::default()).unwrap();
    assert!(result.total > 500);
    let work = catalogue
        .works
        .iter()
        .find(|work| work.id == "sticker_b15e9beabc8fdd631e3f2e9d")
        .unwrap();
    assert!(work.character_ids.contains(&"deepseek.whale".into()));
    assert!(work.types.contains(&"meme".into()));
}
