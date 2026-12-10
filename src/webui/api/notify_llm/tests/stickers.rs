#[test]
fn the_sticker_view_lists_files_tags_and_never_paths_or_hashes() {
    let store = TestStore::new("llm-api-stickers");
    let png = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0d\x49\x44\x41\x54\x78\x9c\x63\xf8\xcf\xc0\xf0\x1f\x00\x05\x00\x01\xff\x89\x99\x3d\x1d\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";
    let item = crate::notify::stickers::add_with_tags(
        &store.1,
        "开心",
        &["标签甲".to_string(), "标签乙".to_string()],
        png,
    )
    .expect("存一张");
    let view = stickers_view(&store.1);
    let rows = view["items"].as_array().expect("items");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "开心");
    assert_eq!(rows[0]["file"], item.file);
    assert_eq!(rows[0]["bytes"], png.len() as u64);
    assert_eq!(rows[0]["tags"], json!(["标签甲", "标签乙"]));
    assert!(
        rows[0].get("sha256").is_none(),
        "对外只给清单，不给哈希字段"
    );
    crate::notify::stickers::remove(&store.1, &item.file).expect("删一张");
    assert_eq!(
        stickers_view(&store.1)["items"].as_array().unwrap().len(),
        0
    );
}

#[test]
fn sticker_upload_tags_are_split_on_commas_ideographic_commas_and_spaces() {
    assert_eq!(
        parse_sticker_tags(" 开心, 猫猫、无语 ， 鼓励  "),
        vec!["开心", "猫猫", "无语", "鼓励"]
    );
    assert!(parse_sticker_tags("").is_empty());
    assert!(parse_sticker_tags("  \t ").is_empty());
}

#[test]
fn a_tag_edit_updates_the_view_and_rejects_an_invalid_tag() {
    let store = TestStore::new("llm-api-sticker-tags");
    let png = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0d\x49\x44\x41\x54\x78\x9c\x63\xf8\xcf\xc0\xf0\x1f\x00\x05\x00\x01\xff\x89\x99\x3d\x1d\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";
    let item = crate::notify::stickers::add(&store.1, "无语", png).expect("存一张");
    let update: StickerTagsUpdate =
        serde_json::from_str(r#"{"id":"picture-a"}"#).expect("缺省字段");
    assert_eq!(update.id, "picture-a");
    assert!(update.tags.is_empty());

    let updated = crate::notify::stickers::set_item_tags(
        &store.1,
        &item.id,
        &["鼓励".to_string(), "开心".to_string()],
    )
    .expect("改标签")
    .expect("存在");
    assert_eq!(updated.tags, vec!["鼓励", "开心"]);
    let rows = stickers_view(&store.1);
    assert_eq!(rows["items"][0]["tags"], json!(["鼓励", "开心"]));

    // 空列表 = 清空标签。
    crate::notify::stickers::set_item_tags(&store.1, &item.id, &[]).expect("清空");
    assert_eq!(stickers_view(&store.1)["items"][0]["tags"], json!([]));

    let error = crate::notify::stickers::set_item_tags(
        &store.1,
        &item.id,
        &["一二三四五六七八九".to_string()],
    )
    .expect_err("标签太长要拒绝");
    assert_eq!(error.code(), "invalid_tag");
    crate::notify::stickers::remove(&store.1, &item.file).expect("删一张");
}
