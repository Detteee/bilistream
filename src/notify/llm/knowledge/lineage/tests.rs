use super::*;

fn publication(body: &str, text: &str) -> DocumentPublication {
    let start = body.find(text).unwrap();
    DocumentPublication {
        document_id: "document".into(),
        document_revision: 1,
        body_sha256: digest(body.as_bytes()),
        metadata_revision: 1,
        blocks: vec![Block {
            id: "block".into(),
            start,
            end: start + text.len(),
            text_sha256: digest(text.as_bytes()),
            origin: Origin::Local {
                entries: vec![EntryRef {
                    id: "le_source".into(),
                    revision: 1,
                }],
                root: RootOrigin {
                    publisher: "a".repeat(32),
                    publication_reference: "document__block".into(),
                    source_text_sha256: digest(text.as_bytes()),
                },
            },
            public_reviewed: true,
            valid_from: None,
            valid_until: None,
        }],
        routes: Vec::new(),
    }
}

#[test]
fn authored_edits_rebind_utf8_blocks_and_reject_bound_text_changes() {
    let body = "## 紡木こかげ\r\n原人工 🐷\r\n- 小猪是昵称。\r\n末尾人工\r\n";
    let text = "- 小猪是昵称。\r\n";
    let original = publication(body, text);
    let changed = body.replace("原人工 🐷", "更多人工 🐷🐷");
    let moved = original.rebind(body, &changed, 2).unwrap();
    assert_eq!(&changed[moved.blocks[0].range()], text);
    assert_eq!(moved.blocks[0].origin, original.blocks[0].origin);
    assert!(original
        .rebind(body, &body.replace("昵称", "品种"), 2)
        .is_err());
    let chunks =
        super::super::retrieval::index(body, DocKind::Document, &[], Some(&original)).unwrap();
    assert_eq!(
        chunks
            .iter()
            .filter(|chunk| chunk.block_id.is_some())
            .map(|chunk| chunk.text.as_str())
            .collect::<Vec<_>>(),
        [text]
    );
    assert!(chunks
        .iter()
        .filter(|chunk| chunk.block_id.is_none())
        .all(|chunk| !chunk.text.contains("小猪")));
}

#[test]
fn subject_headings_never_replace_a_bound_fact_as_the_first_indexed_chunk() {
    let body = "### 紡木こかげ\n- 小猪是昵称。\n\n### 资料\n";
    let text = "- 小猪是昵称。\n";
    let publication = publication(body, text);
    let indexed =
        super::super::retrieval::index(body, DocKind::Document, &[], Some(&publication)).unwrap();
    assert_eq!(indexed.len(), 1);
    assert_eq!(indexed[0].text, text);
    assert_eq!(indexed[0].block_id.as_deref(), Some("block"));
    let authored = format!("{body}公开来源仍待核实。\n");
    let publication = publication.rebind(body, &authored, 2).unwrap();
    let indexed =
        super::super::retrieval::index(&authored, DocKind::Document, &[], Some(&publication))
            .unwrap();
    assert_eq!(indexed.len(), 2);
    assert!(indexed[1].text.contains("公开来源仍待核实"));
    assert!(indexed[1].block_id.is_none());
}

#[test]
fn invalid_ranges_hashes_root_counts_and_overlap_fail_closed() {
    let body = "人工\n派生🙂\n结束";
    let original = publication(body, "派生🙂\n");
    let mut broken = original.clone();
    broken.blocks[0].start += 1;
    assert!(broken.validate_body(body).is_err());
    let mut broken = original.clone();
    broken.blocks.push(broken.blocks[0].clone());
    assert!(broken.validate_body(body).is_err());
    let mut broken = original.clone();
    broken.blocks[0].text_sha256 = "0".repeat(64);
    assert!(broken.validate_body(body).is_err());
    let mut broken = original;
    broken.blocks[0].origin = Origin::PublishedSnapshot {
        roots: (0..9)
            .map(|index| RootOrigin {
                publisher: format!("{index:032x}"),
                publication_reference: "ref".into(),
                source_text_sha256: digest("派生🙂\n".as_bytes()),
            })
            .collect(),
    };
    assert!(broken.validate_body(body).is_err());
}
