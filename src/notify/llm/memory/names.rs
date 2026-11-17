use serde::{Deserialize, Serialize};

pub(super) const MAX_BYTES: usize = 32 * 1024;
const CURRENT_BYTES: usize = 192;
const CURRENT_CHARS: usize = 64;
const ALIAS_BYTES: usize = 128;
const ALIASES: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NameSource {
    QqCard,
    QqNickname,
    QqUsername,
    QqName,
    Bilibili,
    Manual,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedName {
    pub value: String,
    pub source: NameSource,
    pub at: u64,
}

impl ObservedName {
    pub(crate) fn new(value: &str, source: NameSource, at: u64) -> Option<Self> {
        let value = clean(value);
        (!value.is_empty()).then_some(Self { value, source, at })
    }

    fn valid(&self) -> bool {
        !self.value.is_empty() && self.value == clean(&self.value)
    }
}

pub(crate) fn clean(value: &str) -> String {
    let flat: String = value
        .chars()
        .filter(|character| {
            !character.is_control()
                && !matches!(*character, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
        .collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut value = String::new();
    for character in flat.chars().take(CURRENT_CHARS) {
        if value.len() + character.len_utf8() > CURRENT_BYTES {
            break;
        }
        value.push(character);
    }
    if super::is_rejected(&value) {
        String::new()
    } else {
        value
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct MemberNames {
    pub observed: Option<ObservedName>,
    pub aliases: Vec<ObservedName>,
    pub preferred: Option<ObservedName>,
    pub revision: u64,
}

impl MemberNames {
    pub(crate) fn display(&self, learned: &str, key: &str) -> String {
        self.preferred
            .as_ref()
            .map(|name| name.value.clone())
            .or_else(|| (!learned.trim().is_empty()).then(|| learned.to_owned()))
            .or_else(|| self.observed.as_ref().map(|name| name.value.clone()))
            .unwrap_or_else(|| format!("成员#{key}"))
    }

    pub(crate) fn observe(&mut self, name: ObservedName) -> bool {
        if name.source == NameSource::Manual
            || !name.valid()
            || self.observed.as_ref().is_some_and(|held| {
                held.at >= name.at || (held.value == name.value && held.source == name.source)
            })
        {
            return false;
        }
        self.aliases.retain(|alias| alias.value != name.value);
        if let Some(previous) = self.observed.replace(name) {
            if self
                .observed
                .as_ref()
                .is_none_or(|name| name.value != previous.value)
            {
                self.aliases.retain(|alias| alias.value != previous.value);
                self.aliases.push(previous);
            }
        }
        while self.aliases.len() > ALIASES
            || self
                .aliases
                .iter()
                .map(|alias| alias.value.len())
                .sum::<usize>()
                > ALIAS_BYTES
        {
            self.aliases.remove(0);
        }
        self.revision = self.revision.saturating_add(1);
        true
    }

    pub(crate) fn set_preferred(&mut self, value: &str, at: u64) -> std::io::Result<()> {
        let preferred = if value.trim().is_empty() {
            None
        } else {
            Some(
                ObservedName::new(value, NameSource::Manual, at)
                    .filter(|name| name.value == value.trim())
                    .ok_or_else(|| super::invalid("称呼需为不超过64字、192字节的普通文本"))?,
            )
        };
        self.preferred = preferred;
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| super::invalid("称呼版本已用尽"))?;
        Ok(())
    }

    pub(super) fn valid(&self) -> bool {
        self.observed
            .as_ref()
            .is_none_or(|name| name.valid() && name.source != NameSource::Manual)
            && self
                .preferred
                .as_ref()
                .is_none_or(|name| name.valid() && name.source == NameSource::Manual)
            && self.aliases.len() <= ALIASES
            && self
                .aliases
                .iter()
                .map(|alias| alias.value.len())
                .sum::<usize>()
                <= ALIAS_BYTES
            && self
                .aliases
                .iter()
                .all(|name| name.valid() && name.source != NameSource::Manual)
    }

    pub(super) fn bytes(&self) -> usize {
        if self == &Self::default() {
            return 0;
        }
        serde_json::to_vec(self).map_or(usize::MAX, |value| value.len())
    }
}

#[cfg(test)]
pub(crate) fn display_for_audience(
    store: &crate::storage::Store,
    audience: &crate::notify::scope::Audience,
) -> Option<String> {
    use crate::notify::llm::memory_binding;
    use crate::notify::scope::{Audience, Domain, Origin};
    let Audience::Member {
        domain,
        origin,
        key,
    } = audience
    else {
        return None;
    };
    let scope = match domain {
        Domain::QqGroup { local_id, .. } => super::Scope::Group(*local_id),
        Domain::BiliRoom { room_id } => super::Scope::Bilibili(*room_id),
    };
    let expected = memory_binding::origin_for_scope(store, scope).ok();
    let found = match domain {
        Domain::QqGroup { local_id, binding } => {
            let domain_origin = Origin::QqGroup {
                local_id: *local_id,
                binding: binding.clone(),
            };
            if expected.as_ref() != Some(&domain_origin) {
                None
            } else {
                super::load_members(store).ok().and_then(|members| {
                    members
                        .into_iter()
                        .find(|member| {
                            member.local_id == *local_id
                                && member.key == *key
                                && member.origin.as_ref() == Some(origin)
                        })
                        .map(|member| display_for_origin(&member.names, &member.label, key, origin))
                })
            }
        }
        Domain::BiliRoom { room_id } if expected.as_ref() == Some(origin) => {
            super::bilibili::member_display(store, *room_id, key)
                .ok()
                .flatten()
        }
        Domain::BiliRoom { .. } => None,
    };
    Some(found.unwrap_or_else(|| anonymous(key, origin)))
}

pub(super) fn display_for_origin(
    names: &MemberNames,
    learned: &str,
    key: &str,
    origin: &crate::notify::scope::Origin,
) -> String {
    names
        .preferred
        .as_ref()
        .map(|name| name.value.clone())
        .or_else(|| {
            (!learned.trim().is_empty() && !anonymous_label(learned)).then(|| learned.to_owned())
        })
        .or_else(|| names.observed.as_ref().map(|name| name.value.clone()))
        .unwrap_or_else(|| anonymous(key, origin))
}

fn anonymous_label(label: &str) -> bool {
    ["成员#", "观众#", "群友#"].iter().any(|prefix| {
        label.strip_prefix(prefix).is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix.len() <= 16
                && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    })
}

fn anonymous(key: &str, origin: &crate::notify::scope::Origin) -> String {
    let role = if matches!(origin, crate::notify::scope::Origin::BiliRoom { .. }) {
        "观众"
    } else {
        "成员"
    };
    format!("{role}#{}", key.chars().take(8).collect::<String>())
}

pub(super) fn trim_aliases<'a>(names: impl Iterator<Item = &'a mut MemberNames>) -> bool {
    let mut names: Vec<_> = names.collect();
    loop {
        if names.iter().map(|entry| entry.bytes()).sum::<usize>() <= MAX_BYTES {
            return true;
        }
        let oldest = names
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| entry.aliases.first().map(|alias| (index, alias.at)))
            .min_by_key(|(_, at)| *at);
        let Some((index, _)) = oldest else {
            return false;
        };
        names[index].aliases.remove(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::llm::memory::*;
    use crate::notify::test_support::TestStore;
    use serde_json::json;
    use std::sync::Arc;

    fn observed(value: &str, at: u64) -> ObservedName {
        ObservedName::new(value, NameSource::QqNickname, at).unwrap()
    }

    #[test]
    fn member_display_resolves_exact_bilibili_origin_and_keeps_preferred_name() {
        use crate::notify::llm::memory_binding;
        use crate::notify::scope::{Audience, Domain, Origin};
        let temporary = TestStore::new("display-bili-exact-origin");
        bilibili::observe_member(
            &temporary.1,
            42,
            "synthetic-private-id",
            ObservedName::new("实际观众名", NameSource::Bilibili, 10).unwrap(),
            "holder",
            Arc::new(|| true),
        )
        .unwrap();
        let projected = bilibili::view(&temporary.1, 42).unwrap();
        let key = projected["members"][0]["key"].as_str().unwrap().to_owned();
        let origin = memory_binding::origin_for_scope(&temporary.1, Scope::Bilibili(42)).unwrap();
        assert_eq!(projected["members"][0]["origin"], json!(&origin));
        let audience = Audience::Member {
            domain: Domain::BiliRoom { room_id: 42 },
            origin: origin.clone(),
            key: key.clone(),
        };
        assert_eq!(
            display_for_audience(&temporary.1, &audience).as_deref(),
            Some("实际观众名")
        );
        let before = serde_json::to_value(temporary.1.read(bilibili::RECORD).unwrap()).unwrap();
        for wrong in [
            Audience::Member {
                domain: Domain::BiliRoom { room_id: 43 },
                origin: origin.clone(),
                key: key.clone(),
            },
            Audience::Member {
                domain: Domain::BiliRoom { room_id: 42 },
                origin: Origin::BiliRoom {
                    room_id: 42,
                    binding: "old-binding".into(),
                },
                key: key.clone(),
            },
            Audience::Member {
                domain: Domain::BiliRoom { room_id: 42 },
                origin: origin.clone(),
                key: "other-key".into(),
            },
        ] {
            let label = display_for_audience(&temporary.1, &wrong).unwrap();
            assert!(label.starts_with("观众#"));
            assert_ne!(label, "实际观众名");
        }
        assert_eq!(
            serde_json::to_value(temporary.1.read(bilibili::RECORD).unwrap()).unwrap(),
            before
        );
        bilibili::set_member_name(
            &temporary.1,
            42,
            &key,
            1,
            "人工称呼",
            "holder",
            Arc::new(|| true),
        )
        .unwrap();
        assert_eq!(
            display_for_audience(&temporary.1, &audience).as_deref(),
            Some("人工称呼")
        );
        let names = MemberNames {
            observed: Some(ObservedName::new("平台名", NameSource::Bilibili, 10).unwrap()),
            ..Default::default()
        };
        assert_eq!(
            display_for_origin(&names, "成员#abc", &key, &origin),
            "平台名"
        );
        assert_eq!(
            display_for_origin(&names, "群友#0c8", &key, &origin),
            "平台名"
        );
        assert_eq!(
            display_for_origin(&names, "成员#真正昵称", &key, &origin),
            "成员#真正昵称"
        );
        assert_eq!(
            display_for_origin(&names, "真实旧称呼", &key, &origin),
            "真实旧称呼"
        );
    }

    #[test]
    fn member_display_keeps_linked_bilibili_names_separate_from_qq_binding() {
        use crate::notify::llm::memory_binding;
        use crate::notify::scope::{Audience, Domain, Origin};
        let temporary = TestStore::new("display-linked-origin");
        let mut config = crate::notify::config::NotifyConfig::default();
        config.qq.app_id = "123456789".into();
        crate::notify::store::save_config(&temporary.1, &config, None).unwrap();
        crate::notify::groups::discovered(&temporary.1, "private-group-id", 1, "writer").unwrap();
        let qq = memory_binding::origin_for_scope(&temporary.1, Scope::Group(1)).unwrap();
        let Origin::QqGroup { binding, .. } = &qq else {
            panic!("group");
        };
        let domain = Domain::QqGroup {
            local_id: 1,
            binding: binding.clone(),
        };
        let origin = memory_binding::origin_for_scope(&temporary.1, Scope::Bilibili(42)).unwrap();
        observe_member_from(
            &temporary.1,
            1,
            Scope::Bilibili(42),
            "synthetic-private-id",
            ObservedName::new("关联观众名", NameSource::Bilibili, 10).unwrap(),
            Arc::new(|| true),
        )
        .unwrap();
        observe_member_from(
            &temporary.1,
            1,
            Scope::Group(1),
            "synthetic-private-id",
            observed("群友名", 11),
            Arc::new(|| true),
        )
        .unwrap();
        let rows = load_members(&temporary.1).unwrap();
        let bili = rows
            .iter()
            .find(|member| member.origin.as_ref() == Some(&origin))
            .unwrap();
        let audience = Audience::Member {
            domain: domain.clone(),
            origin: origin.clone(),
            key: bili.key.clone(),
        };
        assert_eq!(
            display_for_audience(&temporary.1, &audience).as_deref(),
            Some("关联观众名")
        );
        let wrong_origin = Audience::Member {
            domain,
            origin: qq,
            key: bili.key.clone(),
        };
        assert!(display_for_audience(&temporary.1, &wrong_origin)
            .unwrap()
            .starts_with("成员#"));
        let wrong_binding = Audience::Member {
            domain: Domain::QqGroup {
                local_id: 1,
                binding: "old-binding".into(),
            },
            origin,
            key: bili.key.clone(),
        };
        assert!(display_for_audience(&temporary.1, &wrong_binding)
            .unwrap()
            .starts_with("观众#"));
        assert_eq!(display_for_audience(&temporary.1, &Audience::Global), None);
    }

    #[test]
    fn unbound_legacy_name_does_not_acquire_the_current_qq_origin() {
        use crate::notify::llm::memory_binding;
        use crate::notify::scope::{Audience, Domain, Origin};
        let temporary = TestStore::new("display-unproven-legacy-origin");
        let mut config = crate::notify::config::NotifyConfig::default();
        config.qq.app_id = "123456789".into();
        crate::notify::store::save_config(&temporary.1, &config, None).unwrap();
        crate::notify::groups::discovered(&temporary.1, "synthetic-current-group", 1, "writer")
            .unwrap();
        observe_member_from(
            &temporary.1,
            1,
            Scope::Group(1),
            "synthetic-person",
            observed("当前明确来源名", 10),
            Arc::new(|| true),
        )
        .unwrap();
        let row = load_members(&temporary.1).unwrap().remove(0);
        let origin = memory_binding::origin_for_scope(&temporary.1, Scope::Group(1)).unwrap();
        let Origin::QqGroup { binding, .. } = &origin else {
            panic!("group");
        };
        let audience = Audience::Member {
            domain: Domain::QqGroup {
                local_id: 1,
                binding: binding.clone(),
            },
            origin: origin.clone(),
            key: row.key.clone(),
        };
        assert_eq!(
            display_for_audience(&temporary.1, &audience).as_deref(),
            Some("当前明确来源名")
        );
        for legacy in [
            None,
            Some(Origin::QqGroup {
                local_id: 1,
                binding: "0".repeat(64),
            }),
        ] {
            let mut record = temporary.1.read(MEMORY_RECORD).unwrap().unwrap().value;
            record["members"][0]["origin"] = json!(legacy);
            temporary.1.write(MEMORY_RECORD, record.clone()).unwrap();
            assert!(display_for_audience(&temporary.1, &audience)
                .unwrap()
                .starts_with("成员#"));
            assert_eq!(
                temporary.1.read(MEMORY_RECORD).unwrap().unwrap().value,
                record
            );
        }
    }

    #[test]
    fn observed_rename_preserves_identity_salt_and_retained_label() {
        let store = TestStore::new("member-name-migration");
        let salt = "ab".repeat(32);
        let key = member_key(&salt, Scope::Group(7), "real-outer-author").unwrap();
        let mut original = empty_copy();
        original["revision"] = json!(4);
        original["updated_at"] = json!(12);
        original["salt"] = json!(salt);
        original["members"] = json!([{"local_id":7,"key":key,"label":"保留称呼","at":10,"names":MemberNames::default(),"origin":null}]);
        store.1.write(MEMORY_RECORD, original.clone()).unwrap();
        assert_eq!(
            store.1.read(MEMORY_RECORD).unwrap().unwrap().value,
            original
        );
        assert!(observe_member(
            &store.1,
            7,
            "real-outer-author",
            observed("当前昵称", 20),
            Arc::new(|| true)
        )
        .unwrap());
        assert!(observe_member(
            &store.1,
            7,
            "real-outer-author",
            observed("新昵称", 30),
            Arc::new(|| true)
        )
        .unwrap());
        assert!(!observe_member(
            &store.1,
            7,
            "real-outer-author",
            observed("迟到旧昵称", 25),
            Arc::new(|| true)
        )
        .unwrap());
        let rows = load_members(&store.1).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, key);
        assert_eq!(rows[0].label, "保留称呼");
        assert_eq!(rows[0].at, 10);
        assert_eq!(rows[0].names.observed.as_ref().unwrap().value, "新昵称");
        assert_eq!(rows[0].names.aliases[0].value, "当前昵称");
        let persisted = store.1.read(MEMORY_RECORD).unwrap().unwrap().value;
        assert_eq!(persisted["schema"], 4);
        assert_eq!(persisted["salt"], salt);
        assert!(!persisted.to_string().contains("real-outer-author"));
        validate_copy(&persisted).unwrap();
        assert_eq!(persisted["members"][0].get("facts"), None);
    }

    #[test]
    fn name_only_profiles_keep_same_name_people_and_manual_preference_separate() {
        let store = TestStore::new("member-name-only");
        for identity in ["author-one", "author-two"] {
            assert!(observe_member(
                &store.1,
                7,
                identity,
                observed("相同昵称", 10),
                Arc::new(|| true)
            )
            .unwrap());
        }
        let rows = load_members(&store.1).unwrap();
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].key, rows[1].key);
        assert!(rows.iter().all(|row| row.display_name() == "相同昵称"));
        assert!(profile(&store.1, Scope::Group(7), "author-one")
            .unwrap()
            .contains("相同昵称"));
        let key = rows[0].key.clone();
        let version =
            set_member_name(&store.1, 7, &key, rows[0].names.revision, "人工称呼").unwrap();
        assert!(set_member_name(&store.1, 7, &key, version - 1, "旧表单").is_err());
        assert!(set_member_name(&store.1, 8, &key, version, "错误范围").is_err());
        let rows = load_members(&store.1).unwrap();
        assert_eq!(
            rows.iter()
                .find(|row| row.key == key)
                .unwrap()
                .display_name(),
            "人工称呼"
        );
        assert_eq!(
            rows.iter()
                .find(|row| row.key != key)
                .unwrap()
                .display_name(),
            "相同昵称"
        );
        let snapshot = panel_snapshot(&store.1).unwrap();
        let origin = snapshot
            .members
            .iter()
            .find(|row| row.key == key)
            .unwrap()
            .origin
            .clone();
        delete_member_checked(
            &store.1,
            7,
            &key,
            Some((snapshot.revision, snapshot.generation)),
            MemberSelection {
                domain: None,
                origin,
            },
            Arc::new(|| true),
        )
        .unwrap();
        assert!(set_member_name(&store.1, 7, &key, version, "不能复活").is_err());
        let anonymous = Member {
            key: "opaque-a".into(),
            ..Default::default()
        };
        let another = Member {
            key: "opaque-b".into(),
            ..Default::default()
        };
        assert_ne!(anonymous.display_name(), another.display_name());
        assert!(
            !observe_member(&store.1, 7, "", observed("没有身份", 20), Arc::new(|| true)).unwrap()
        );
        assert!(!observe_member(
            &store.1,
            7,
            "revoked",
            observed("不保存", 20),
            Arc::new(|| false)
        )
        .unwrap());
    }

    #[test]
    fn bounded_names_preserve_manual_preference_and_reject_mixed_wire() {
        let mut names = MemberNames::default();
        names.set_preferred("管理员选择", 1).unwrap();
        for index in 1..12 {
            let name = format!("第{index}次{}", "名字".repeat(40));
            names.observe(observed(&name, index));
        }
        assert!(names.observed.as_ref().unwrap().value.len() <= 192);
        assert!(names.observed.as_ref().unwrap().value.chars().count() <= 64);
        assert!(names.aliases.len() <= 4);
        assert!(
            names
                .aliases
                .iter()
                .map(|name| name.value.len())
                .sum::<usize>()
                <= 128
        );
        assert_eq!(names.display("旧学习称呼", "key"), "管理员选择");
        assert_eq!(clean("\u{202e}小\n明\0"), "小明");
        assert!(
            ObservedName::new("https://invalid.example/secret", NameSource::QqName, 1).is_none()
        );
        let store = TestStore::new("member-mixed-schema");
        let mixed = json!({"salt":"ab".repeat(32),"members":[{"local_id":1,"key":"a".repeat(16),"label":"旧称呼","facts":"事实","at":1,"names":{}}]});
        store.1.write(MEMORY_RECORD, mixed.clone()).unwrap();
        assert!(load_members(&store.1).is_err());
        assert!(observe_member(
            &store.1,
            1,
            "author",
            observed("新称呼", 2),
            Arc::new(|| true)
        )
        .is_err());
        assert_eq!(store.1.read(MEMORY_RECORD).unwrap().unwrap().value, mixed);
    }

    #[test]
    fn name_metadata_total_stops_new_observations_without_deleting_manual_names() {
        let store = TestStore::new("member-total-name-budget");
        observe_member(
            &store.1,
            1,
            "important",
            observed("保留称呼", 1),
            Arc::new(|| true),
        )
        .unwrap();
        let original = load_members(&store.1).unwrap().remove(0);
        set_member_name(
            &store.1,
            1,
            &original.key,
            original.names.revision,
            "手动名字",
        )
        .unwrap();
        let mut rejected = false;
        for index in 0..180 {
            let accepted = observe_member(
                &store.1,
                1,
                &format!("author-{index}"),
                observed(&format!("名字{index}{}", "界".repeat(60)), 100 + index),
                Arc::new(|| true),
            )
            .unwrap();
            if !accepted {
                rejected = true;
                break;
            }
        }
        assert!(rejected);
        assert!(names_limited(&store.1));
        let rows = load_members(&store.1).unwrap();
        assert!(rows.iter().map(|row| row.names.bytes()).sum::<usize>() <= MAX_BYTES);
        let held = rows.iter().find(|row| row.key == original.key).unwrap();
        assert_eq!(held.key, original.key);
        assert_eq!(held.display_name(), "手动名字");
    }
}
