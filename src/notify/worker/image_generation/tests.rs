use super::*;
use crate::notify::test_support::TestStore;

#[test]
fn admin_requires_current_app_binding_and_exact_outer_openid() {
    let fixture = TestStore::new("image-admin");
    let mut config = NotifyConfig::default();
    config.qq.app_id = "image-fixture-app".into();
    store::save_config(&fixture.1, &config, None).unwrap();
    store::write_openid(
        &fixture.1,
        OpenidWrite {
            change: OpenidChange::Set {
                value: zeroize::Zeroizing::new("C2C_ADMIN".into()),
                via: "manual",
            },
            expected: None,
            writer: "local".into(),
            now: now_secs(),
        },
    )
    .unwrap();
    let mut snapshot = store::load_settings(&fixture.1).unwrap();
    snapshot.credentials.openid_appid = config.qq.app_id.clone();
    assert!(admin_matches(&snapshot, Some("C2C_ADMIN")));
    for actor in [
        None,
        Some(""),
        Some("qq-group-admin"),
        Some("C2C_ADMIN "),
        Some("nested-admin"),
    ] {
        assert!(!admin_matches(&snapshot, actor));
    }
    snapshot.credentials.openid_appid = "another-app".into();
    assert!(!admin_matches(&snapshot, Some("C2C_ADMIN")));
    snapshot.credentials.openid_appid.clear();
    assert!(!admin_matches(&snapshot, Some("C2C_ADMIN")));
}
