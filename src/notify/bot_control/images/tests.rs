use super::*;
use super::super::tests::{copy, fixture, put};
use std::sync::Arc;

#[test]
fn paid_reservations_survive_periodic_checkpoint_config_edit_and_duplicate() {
    let fixture = fixture();
    let mut meta: bot_profile::Meta =
        serde_json::from_value(fixture.1.read(bot_profile::RECORD).unwrap().unwrap().value)
            .unwrap();
    meta.schema = bot_profile::ROUTE_GROUP_SCHEMA;
    fixture
        .1
        .write(bot_profile::RECORD, serde_json::to_value(&meta).unwrap())
        .unwrap();
    let mut initial = copy("a", 1000, 1);
    initial.images = image_checkpoint("a", None, meta.schema, 1000);
    assert!(put(&fixture.1, &initial, 1000).unwrap());
    assert_eq!(
        reserve_image(
            &fixture.1,
            "a",
            1,
            &"a".repeat(64),
            1,
            1000,
            Arc::new(|| true)
        )
        .unwrap(),
        ImageAdmission::Admitted
    );
    assert_eq!(
        reserve_image(
            &fixture.1,
            "a",
            1,
            &"a".repeat(64),
            1,
            1000,
            Arc::new(|| true)
        )
        .unwrap(),
        ImageAdmission::Duplicate
    );
    assert_eq!(
        reserve_image(
            &fixture.1,
            "a",
            1,
            &"b".repeat(64),
            1,
            1000,
            Arc::new(|| true)
        )
        .unwrap(),
        ImageAdmission::Limited
    );
    let mut periodic = copy("a", 1010, 10);
    periodic.images = Some(ImageControl::default());
    assert!(put(&fixture.1, &periodic, 1010).unwrap());
    assert_eq!(
        export(&fixture.1).unwrap().unwrap().images.unwrap().groups[&1].len(),
        1
    );
    let mut next = meta.clone();
    next.send_revision += 1;
    fixture
        .1
        .transaction(move |transaction| {
            reassociate_tx(transaction, &meta, &next, None)?;
            transaction.write(bot_profile::RECORD, serde_json::to_value(&next).unwrap())?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        reserve_image(
            &fixture.1,
            "a",
            1,
            &"b".repeat(64),
            1,
            1011,
            Arc::new(|| true)
        )
        .unwrap(),
        ImageAdmission::Limited
    );
    assert_eq!(
        reserve_image(
            &fixture.1,
            "a",
            1,
            &"b".repeat(64),
            1,
            4600,
            Arc::new(|| true)
        )
        .unwrap(),
        ImageAdmission::Admitted
    );
}

#[test]
fn old_capability_and_takeover_cannot_start_with_empty_paid_budget() {
    let initial = copy("a", 1000, 1);
    assert!(image_checkpoint("a", Some(&initial), 5, 1010).is_none());
    let legacy = image_checkpoint("a", Some(&initial), 6, 1010).unwrap();
    assert_eq!(legacy.unknown_until, 4600);
    let mut known = initial;
    known.images = Some(ImageControl {
        unknown_until: 0,
        groups: BTreeMap::from([(
            1,
            vec![Asked {
                hash: "a".repeat(64),
                at: 1000,
            }],
        )]),
    });
    let takeover = image_checkpoint("b", Some(&known), 6, 1010).unwrap();
    assert_eq!(takeover.unknown_until, 4610);
    assert_eq!(takeover.groups[&1].len(), 1);
    let mut second = copy("b", 1010, 1);
    second.images = Some(takeover.clone());
    assert_eq!(
        image_checkpoint("b", Some(&second), 6, 1020).unwrap(),
        takeover
    );
}

#[test]
fn revoked_reservation_performs_no_debit() {
    let fixture = fixture();
    let mut meta: bot_profile::Meta =
        serde_json::from_value(fixture.1.read(bot_profile::RECORD).unwrap().unwrap().value)
            .unwrap();
    meta.schema = bot_profile::ROUTE_GROUP_SCHEMA;
    fixture
        .1
        .write(bot_profile::RECORD, serde_json::to_value(meta).unwrap())
        .unwrap();
    let mut initial = copy("a", 1000, 1);
    initial.images = Some(ImageControl::default());
    assert!(put(&fixture.1, &initial, 1000).unwrap());
    let revision = fixture.1.revision(RECORD).unwrap();
    assert_eq!(
        reserve_image(
            &fixture.1,
            "a",
            1,
            &"a".repeat(64),
            1,
            1001,
            Arc::new(|| false)
        )
        .unwrap(),
        ImageAdmission::Unknown
    );
    assert_eq!(fixture.1.revision(RECORD).unwrap(), revision);
}

#[test]
fn proven_first_activation_seeds_empty_budget_while_missing_v6_remains_unknown() {
    for prior_schema in [
        bot_profile::CHARACTER_SCHEMA,
        bot_profile::ROUTE_GROUP_SCHEMA,
    ] {
        let fixture = fixture();
        let mut previous: bot_profile::Meta =
            serde_json::from_value(fixture.1.read(bot_profile::RECORD).unwrap().unwrap().value)
                .unwrap();
        previous.schema = prior_schema;
        fixture
            .1
            .write(
                bot_profile::RECORD,
                serde_json::to_value(&previous).unwrap(),
            )
            .unwrap();
        let initial = copy("a", 1000, 1);
        assert!(put(&fixture.1, &initial, 1000).unwrap());
        let mut next = previous.clone();
        next.schema = bot_profile::ROUTE_GROUP_SCHEMA;
        next.send_revision += 1;
        fixture
            .1
            .transaction(move |transaction| {
                reassociate_tx(transaction, &previous, &next, None)?;
                transaction.write(bot_profile::RECORD, serde_json::to_value(&next).unwrap())?;
                Ok(())
            })
            .unwrap();
        let activated = export(&fixture.1).unwrap().unwrap();
        let same_writer =
            image_checkpoint("a", Some(&activated), bot_profile::ROUTE_GROUP_SCHEMA, 1010).unwrap();
        if prior_schema < bot_profile::ROUTE_GROUP_SCHEMA {
            assert_eq!(same_writer.unknown_until, 0);
            assert_eq!(
                reserve_image(
                    &fixture.1,
                    "a",
                    1,
                    &"a".repeat(64),
                    1,
                    1010,
                    Arc::new(|| true)
                )
                .unwrap(),
                ImageAdmission::Admitted
            );
        } else {
            assert_eq!(same_writer.unknown_until, 4600);
            assert_eq!(
                reserve_image(
                    &fixture.1,
                    "a",
                    1,
                    &"a".repeat(64),
                    1,
                    1010,
                    Arc::new(|| true)
                )
                .unwrap(),
                ImageAdmission::Unknown
            );
        }
        let takeover =
            image_checkpoint("b", Some(&activated), bot_profile::ROUTE_GROUP_SCHEMA, 1010).unwrap();
        assert_eq!(takeover.unknown_until, 4610);
    }
}
