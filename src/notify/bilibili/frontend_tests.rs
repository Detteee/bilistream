use super::*;
use crate::danmaku_bot::account::WriterGuard;
use crate::notify::groups;
use crate::notify::llm::{learning::Domain, memory};
use crate::notify::test_support::TestStore;

#[test]
fn preview_and_memory_view_follow_the_same_saved_group_link() {
    let temporary = TestStore::new("bili-preview-memory-domain");
    let store = &temporary.1;
    let mut config = crate::test_support::config("preview-test", 1);
    config.cluster.enabled = false;
    config.bililive.room = 77;
    store
        .write("config.json", serde_json::to_value(&config).unwrap())
        .unwrap();
    let mut notify = crate::notify::config::NotifyConfig {
        enabled: true,
        ..Default::default()
    };
    notify.llm.enabled = true;
    notify.qq.app_id = "123456789".into();
    store::save_config(store, &notify, None).unwrap();
    for identity in ["group-one", "group-two"] {
        groups::discovered(store, identity, now(), "preview-test").unwrap();
    }
    let roster = groups::load(store).unwrap();
    groups::save_changes(
        store,
        roster.revision,
        groups::RosterEdit {
            enabled: &[(1, true), (2, true)],
            assistant: &[(1, true), (2, true)],
            rename: None,
        },
        "preview-test",
        now(),
    )
    .unwrap();
    memory::save_episodes(
        store,
        &[
            memory::Episode {
                local_id: 1,
                text: "APEX 共享社区举办了比赛".into(),
                at: now(),
                ..Default::default()
            },
            memory::Episode {
                local_id: 2,
                text: "APEX 另一社区的独立经历".into(),
                at: now(),
                ..Default::default()
            },
        ],
    )
    .unwrap();
    let (mut policy, revision) = policy::load(store).unwrap();
    policy.episodic = true;
    let settings = store::load_settings(store).unwrap();
    let group = settings
        .groups
        .groups
        .iter()
        .find(|group| group.local_id == 1)
        .unwrap();
    policy.memory_link = Some(policy::MemoryLink {
        room_id: 77,
        group_local_id: 1,
        group_binding: llm::memory_binding::group_binding(&settings.config.0, group).unwrap(),
    });
    policy::save(
        store,
        revision,
        policy.clone(),
        WriterGuard::capture(store, &config).unwrap(),
    )
    .unwrap();
    let view = memory_view(store, 77).unwrap();
    assert_eq!(view["shared_with_qq"], true);
    assert_eq!(view["domain"]["local_id"], 1);
    let result = preview(store, 77, "APEX").unwrap();
    let recalled = result["memory"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row.as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(recalled.contains("共享社区举办了比赛"));
    assert!(!recalled.contains("另一社区"));
    let (_, revision) = policy::load(store).unwrap();
    policy.memory_link = None;
    policy::save(
        store,
        revision,
        policy,
        WriterGuard::capture(store, &config).unwrap(),
    )
    .unwrap();
    assert_eq!(
        memory_view(store, 77).unwrap()["domain"],
        serde_json::to_value(Domain::BiliRoom { room_id: 77 }).unwrap()
    );
    assert!(preview(store, 77, "APEX").unwrap()["memory"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(memory::load_episodes(store).unwrap().len(), 2);
}
