use super::*;
use crate::notify::llm::knowledge::publication::tests as fixture;
use crate::notify::test_support::TestStore;

fn request(id: &str, revision: u64, pack: &str) -> Request {
    Request {
        documents: vec![DocumentRef {
            id: id.into(),
            revision,
        }],
        id: pack.into(),
        title: "公开主播资料".into(),
        version: "1".into(),
        license: "CC-BY-4.0".into(),
        attribution: "管理员审核".into(),
        public_confirmed: true,
    }
}

#[test]
fn actual_zip_install_import_reexport_preserves_roots_and_rejects_retired_return() {
    let original = TestStore::new("publication-pack-origin");
    let other = TestStore::new("publication-pack-other");
    let source = fixture::source(&original.1, "pack_source");
    fixture::activate(&original.1);
    fixture::activate(&other.1);
    let id = fixture::publish(
        &original.1,
        fixture::request(&original.1, &source, "publish_pack"),
    );
    let archive = build(&original.1, &request(&id, 1, "original")).unwrap();
    let installed = super::super::install_zip(&other.1, &archive, false).unwrap();
    let paths = installed
        .files
        .iter()
        .filter(|file| file.uploadable)
        .map(|file| file.path.clone())
        .collect::<Vec<_>>();
    let imported =
        super::super::import_paths(&other.1, &installed.id, &paths, knowledge::Scope::all())
            .unwrap();
    assert!(imported.skipped.is_empty(), "{imported:?}");
    let other_id = imported.imported[0].doc_id.as_ref().unwrap();
    let exported_again = build(&other.1, &request(other_id, 1, "returned")).unwrap();
    let mut zip = zip::ZipArchive::new(Cursor::new(&exported_again)).unwrap();
    let mut sidecar = String::new();
    zip.by_name(PROVENANCE)
        .unwrap()
        .read_to_string(&mut sidecar)
        .unwrap();
    assert!(!sidecar.contains(&source.id));
    assert!(!sidecar.contains("member_test"));
    assert!(!sidecar.contains("local_id"));
    let public: Provenance = serde_json::from_str(&sidecar).unwrap();
    let roots = &public.files[0].blocks[0].roots;
    assert_eq!(roots.len(), 1);
    assert_eq!(
        roots[0].publisher,
        learning::publication_origin_in(&knowledge::open(&original.1).unwrap()).unwrap()
    );
    let return_pack = super::super::install_zip(&original.1, &exported_again, false).unwrap();
    let paths = return_pack
        .files
        .iter()
        .filter(|file| file.uploadable)
        .map(|file| file.path.clone())
        .collect::<Vec<_>>();
    let accepted = super::super::import_paths(
        &original.1,
        &return_pack.id,
        &paths,
        knowledge::Scope::all(),
    )
    .unwrap();
    assert_eq!(accepted.imported.len(), 1);
    fixture::retire(&original.1, &source);
    let rejected = super::super::import_paths(
        &original.1,
        &return_pack.id,
        &paths,
        knowledge::Scope::all(),
    )
    .unwrap();
    assert!(rejected.imported.is_empty());
    assert_eq!(rejected.skipped.len(), 1);
    assert!(build(&original.1, &request(&id, 1, "expired")).is_err());
}

#[test]
fn installed_publication_rejects_missing_or_modified_sidecar_and_body() {
    let temp = TestStore::new("publication-pack-integrity");
    let source = fixture::source(&temp.1, "pack_integrity");
    fixture::activate(&temp.1);
    let id = fixture::publish(&temp.1, fixture::request(&temp.1, &source, "integrity"));
    let bytes = build(&temp.1, &request(&id, 1, "integrity")).unwrap();
    super::super::install_zip(&temp.1, &bytes, false).unwrap();
    let directory = super::super::packs_root(&temp.1).join("integrity");
    let manifest = super::super::load_manifest(&directory, "integrity").unwrap();
    validate_directory(&directory, &manifest).unwrap();
    let source = directory.join(PROVENANCE);
    let original = std::fs::read(&source).unwrap();
    std::fs::write(&source, b"{}").unwrap();
    assert!(validate_directory(&directory, &manifest).is_err());
    std::fs::write(&source, original).unwrap();
    std::fs::write(directory.join(format!("{id}.md")), "tampered").unwrap();
    assert!(validate_directory(&directory, &manifest).is_err());
}
