use super::*;

fn database() -> Connection {
    crate::history::schema::open_rw(std::path::Path::new(":memory:")).unwrap()
}

fn window(from: i64, to: i64, limit: usize) -> Query {
    Query {
        from,
        to,
        limit,
        ..Default::default()
    }
}

fn event(eid: &str, at: i64, kind: &str, severity: &str) -> EventItem {
    EventItem {
        id: eid.into(),
        eid: eid.into(),
        at,
        node: "observer".into(),
        kind: kind.into(),
        session_id: None,
        title: format!("标题：{eid}"),
        detail: format!("详情：{eid}"),
        severity: severity.into(),
        notify: None,
    }
}

fn insert_event(conn: &Connection, event: &EventItem, subject: Option<&str>) {
    conn.execute(
        "INSERT INTO events(eid,at,node,kind,severity,title,detail,subject,session_id)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,(SELECT id FROM sessions WHERE eid=?9))",
        params![
            event.eid,
            event.at,
            event.node,
            event.kind,
            event.severity,
            event.title,
            event.detail,
            subject,
            event.session_id,
        ],
    )
    .unwrap();
}

fn session(conn: &Connection, id: i64, start: i64, end: Option<i64>, reason: Option<&str>) {
    conn.execute(
        "INSERT INTO sessions(id,eid,node,boot_id,seq,platform,channel_id,channel_name,
          title,started_at,last_seen_at,ended_at,end_reason)
         VALUES(?1,?2,?3,1,?1,'YT',?4,?5,?6,?7,coalesce(?8,?7),?8,?9)",
        params![
            id,
            format!("session{id}"),
            format!("node{id}"),
            format!("channel{id}"),
            format!("频道{id}"),
            format!("直播{id}"),
            start,
            end,
            reason,
        ],
    )
    .unwrap();
}

fn run(
    conn: &Connection,
    id: i64,
    session_id: i64,
    start: i64,
    end: Option<i64>,
    counted_failure: Option<i64>,
) {
    conn.execute(
        "INSERT INTO runs(id,eid,session_id,run,started_at,last_seen_at,ended_at,counted_failure)
         VALUES(?1,?2,?3,?1+1000,?4,coalesce(?5,?4),?5,?6)",
        params![
            id,
            format!("physical-run{id}"),
            session_id,
            start,
            end,
            counted_failure
        ],
    )
    .unwrap();
}

fn notify(conn: &Connection, eid: &str, at: i64, ok: bool, code: Option<i64>) -> EventItem {
    let dedup_key = format!("dedup:{eid}");
    let trace_id = format!("trace:{eid}");
    conn.execute(
        "INSERT INTO notify_sends(eid,at,node,event_key,phase,ok,code,dedup_key,mode,trace_id,
          test,suppressed,undelivered)
         VALUES(?1,?2,'observer','notify.test','fire',?3,?4,?5,'active',?6,1,2,3)",
        params![eid, at, ok, code, dedup_key, trace_id],
    )
    .unwrap();
    let mut expected = event(eid, at, "notify.sent", if ok { "info" } else { "warn" });
    expected.title = if ok {
        "QQ 通知已送达：测试通知".into()
    } else {
        format!(
            "QQ 通知未送达：测试通知（错误码 {}）",
            code.map_or("--".into(), |value| value.to_string())
        )
    };
    expected.detail.clear();
    expected.notify = Some(NotifyAttempt {
        event_key: "notify.test".into(),
        dedup_key,
        phase: "fire".into(),
        mode: Some("active".into()),
        ok,
        code,
        trace_id: Some(trace_id),
        test: true,
        suppressed: 2,
        undelivered: 3,
    });
    expected
}

fn evidence(conn: &Connection, session_id: Option<i64>, node: &str, at: i64, kind: &str) {
    conn.execute(
        "INSERT INTO events(eid,at,node,kind,severity,title,detail,session_id)
         VALUES(?1,?2,?3,?4,'warn','','',?5)",
        params![
            format!("evidence:{node}:{at}:{kind}"),
            at,
            node,
            kind,
            session_id
        ],
    )
    .unwrap();
}

fn walk(conn: &Connection, query: &Query) -> Vec<EventItem> {
    let mut next = query.clone();
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    for _ in 0..1000 {
        let candidates = event_candidates(conn, &next).unwrap();
        assert!(candidates.len() <= 5 * (query.limit + 1));
        let page = events(conn, &next).unwrap();
        assert!(page.items.len() <= query.limit);
        assert_eq!(page.more, page.next_cursor.is_some());
        for item in &page.items {
            assert!(seen.insert(item.eid.clone()), "duplicate {}", item.eid);
        }
        match page.next_cursor {
            Some(cursor) => {
                let last = page.items.last().unwrap();
                assert_eq!(cursor, format!("{}~{}", last.at, last.eid));
                next.cursor = Some((last.at, last.eid.clone()));
            }
            None => {
                result.extend(page.items);
                return result;
            }
        }
        result.extend(page.items);
    }
    panic!("event cursor did not terminate");
}

fn matching(mut expected: Vec<EventItem>, query: &Query) -> Vec<EventItem> {
    expected.retain(|event| {
        event.at >= query.from
            && event.at <= query.to
            && kind_matches(&query.kinds, &event.kind)
            && (query.severities.is_empty() || query.severities.contains(&event.severity))
            && group_matches(&query.groups, event)
            && query
                .cursor
                .as_ref()
                .is_none_or(|cursor| (event.at, &event.eid) < (cursor.0, &cursor.1))
    });
    expected.sort_by(|left, right| (right.at, &right.eid).cmp(&(left.at, &left.eid)));
    expected
}

#[test]
fn every_source_is_bounded_and_pages_preserve_complete_event_payloads() {
    let conn = database();
    let mut expected = Vec::new();
    for id in 1..=20 {
        let stored = event(&format!("stored:{id}"), 200, "cluster.node_state", "info");
        insert_event(&conn, &stored, None);
        expected.push(stored);
        expected.push(notify(
            &conn,
            &format!("notify:{id}"),
            200,
            id % 2 == 0,
            Some(42),
        ));
        session(&conn, id, 100, Some(300), Some("source_ended"));
        run(&conn, id, id, 100, Some(200), Some(1));
        for (suffix, at, kind, severity, title, detail) in [
            (
                "start",
                100,
                "stream.started",
                "info",
                format!("开始转播：频道{id}"),
                format!("直播{id}"),
            ),
            (
                "end",
                300,
                "stream.ended",
                "info",
                format!("转播结束：频道{id}"),
                "时长 3 分钟 · 正常结束（源已下播）".into(),
            ),
            (
                "run0",
                200,
                "stream.failed",
                "error",
                format!("转播失败：频道{id}"),
                "ffmpeg 退出".into(),
            ),
        ] {
            let mut derived = event(&format!("session{id}/{suffix}"), at, kind, severity);
            derived.node = format!("node{id}");
            derived.session_id = Some(format!("session{id}"));
            derived.title = title;
            derived.detail = detail;
            expected.push(derived);
        }
    }
    let query = window(100, 300, 3);
    assert_eq!(event_candidates(&conn, &query).unwrap().len(), 5 * 4);
    assert_eq!(walk(&conn, &query), matching(expected.clone(), &query));
    for (kinds, groups, severities) in [
        (vec!["stream"], vec!["normal"], vec![]),
        (vec![], vec!["anomaly", "infra"], vec!["warn", "error"]),
        (
            vec!["stream.failed", "notify"],
            vec!["conn", "infra"],
            vec![],
        ),
        (vec![], vec!["unknown"], vec!["info"]),
    ] {
        let mut query = query.clone();
        query.kinds = kinds.into_iter().map(String::from).collect();
        query.groups = groups.into_iter().map(String::from).collect();
        query.severities = severities.into_iter().map(String::from).collect();
        assert_eq!(walk(&conn, &query), matching(expected.clone(), &query));
    }
}

#[test]
fn literal_kind_prefixes_and_stored_end_label_groups_match_before_paging() {
    let conn = database();
    let kinds = [
        "stream",
        "stream.failed",
        "stream.failed.extra",
        "stream.fail",
        "Stream.failed",
        "ffmpeg",
        "ffmpeg.stuck",
        "ffmpegish",
        "bili",
        "bili.room",
        "bilibili.cut",
        "cluster",
        "cluster.quorum",
        "clustered",
        "notify.sent",
        "notify.sent.extra",
        "stream.ended",
        "stream.ended",
        "stream.ended",
        "odd%_[]*",
        "odd%_[]*.leaf",
        "oddXX.leaf",
        "域.子",
        "nul\0kind",
        "nul\0kind.child",
    ];
    let mut expected = Vec::new();
    for (index, kind) in kinds.iter().enumerate() {
        let mut stored = event(
            &format!("stored:{index}"),
            100 + (index % 2) as i64,
            kind,
            ["info", "warn", "error"][index % 3],
        );
        stored.detail = match index {
            16 => format!("前缀 · {CUT_OFF_END_LABEL}"),
            17 => format!("前缀\0 · {WARNING_STOP_END_LABEL}"),
            18 => format!("{CUT_OFF_END_LABEL} 后缀"),
            _ => stored.detail,
        };
        insert_event(&conn, &stored, None);
        expected.push(stored);
    }
    for kinds in [
        vec![],
        vec!["stream"],
        vec!["stream.fail"],
        vec!["Stream"],
        vec!["ffmpeg", "bili"],
        vec!["odd%_[]*"],
        vec!["域"],
        vec!["nul\0kind"],
    ] {
        for groups in [
            vec![],
            vec!["anomaly"],
            vec!["normal"],
            vec!["bili"],
            vec!["conn"],
            vec!["infra"],
            vec!["unknown"],
            vec!["unknown", "normal", "bili"],
        ] {
            for severities in [vec![], vec!["warn", "error"], vec!["info"], vec!["debug"]] {
                let mut query = window(100, 101, 2);
                query.kinds = kinds.iter().map(|kind| (*kind).into()).collect();
                query.groups = groups.iter().map(|group| (*group).into()).collect();
                query.severities = severities.into_iter().map(String::from).collect();
                assert_eq!(
                    walk(&conn, &query),
                    matching(expected.clone(), &query),
                    "{query:?}",
                );
            }
        }
    }
}

#[test]
fn run_identity_uses_complete_session_order_and_the_true_last_run() {
    let conn = database();
    session(&conn, 1, 0, None, None);
    for ordinal in (0..13).rev() {
        let ended_at = match ordinal {
            0 | 1 => Some(50),
            12 => None,
            _ => Some(150),
        };
        run(
            &conn,
            ordinal + 1,
            1,
            10,
            ended_at,
            (ordinal == 3).then_some(-1),
        );
    }
    session(&conn, 2, 0, Some(300), Some("source_ended"));
    run(&conn, 20, 2, 0, Some(170), Some(0));
    session(&conn, 3, 0, Some(300), Some("aborted"));
    run(&conn, 30, 3, 0, Some(175), Some(1));
    session(&conn, 4, 0, Some(300), Some("aborted"));
    run(&conn, 40, 4, 0, Some(175), Some(1));
    conn.execute("UPDATE sessions SET pruned=1 WHERE id=4", [])
        .unwrap();
    session(&conn, 5, 0, Some(90), Some("aborted"));
    run(&conn, 50, 5, 0, Some(175), Some(1));
    session(&conn, 6, 250, None, None);
    run(&conn, 60, 6, 250, Some(175), Some(1));
    let mut query = window(100, 200, 2);
    query.kinds = vec!["stream.failed".into(), "stream.reconnecting".into()];
    let rows = walk(&conn, &query);
    let ids: Vec<_> = rows.iter().map(|event| event.eid.as_str()).collect();
    assert_eq!(
        ids,
        [
            "session3/run0",
            "session1/run9",
            "session1/run8",
            "session1/run7",
            "session1/run6",
            "session1/run5",
            "session1/run4",
            "session1/run3",
            "session1/run2",
            "session1/run11",
            "session1/run10",
        ],
    );
    let failed = rows
        .iter()
        .find(|event| event.eid == "session1/run3")
        .unwrap();
    assert_eq!(failed.kind, "stream.failed");
    assert_eq!(failed.severity, "error");
    assert_eq!(rows[1].kind, "stream.reconnecting");
    assert_eq!(rows[1].title, "重新连接：频道1");
    assert_eq!(rows[1].detail, "ffmpeg 退出");
    query.cursor = Some((150, "session1/run2".into()));
    assert_eq!(
        walk(&conn, &query)
            .into_iter()
            .map(|event| event.eid)
            .collect::<Vec<_>>(),
        ["session1/run11", "session1/run10"],
    );
}

#[test]
fn derived_end_evidence_keeps_its_session_scope_outside_feed_time_and_cursor() {
    let conn = database();
    for id in 1..=7 {
        session(
            &conn,
            id,
            100,
            Some(1000),
            Some(if id == 6 {
                "source_ended"
            } else {
                "bili_stopped"
            }),
        );
    }
    evidence(&conn, Some(1), "foreign", 0, "bili.cut_off");
    evidence(&conn, Some(1), "foreign", 999, "bili.warning.stop");
    evidence(&conn, Some(2), "foreign", 2000, "bili.warning.stop");
    evidence(&conn, Some(3), "foreign", 399, "bili.warning.stop");
    evidence(&conn, None, "node3", 99, "bili.cut_off");
    evidence(&conn, None, "node4", 400, "bili.warning.stop");
    evidence(&conn, None, "node5", 1001, "bili.cut_off");
    evidence(&conn, Some(6), "foreign", 1000, "bili.cut_off");
    evidence(&conn, Some(7), "foreign", 2001, "bili.cut_off");
    for id in 10..40 {
        session(&conn, id, 100, Some(1005), Some("source_ended"));
    }
    let mut query = window(990, 1010, 1);
    query.kinds = vec!["stream.ended".into()];
    query.groups = vec!["bili".into()];
    let rows = walk(&conn, &query);
    assert_eq!(
        rows.iter()
            .map(|event| (event.eid.as_str(), event.severity.as_str()))
            .collect::<Vec<_>>(),
        [
            ("session7/end", "warn"),
            ("session4/end", "error"),
            ("session2/end", "error"),
            ("session1/end", "warn"),
        ],
    );
    assert!(rows[0].detail.ends_with(CUT_OFF_END_LABEL));
    assert!(rows[1].detail.ends_with(WARNING_STOP_END_LABEL));
    assert!(rows[3].detail.ends_with(CUT_OFF_END_LABEL));
    query.severities = vec!["error".into()];
    assert_eq!(walk(&conn, &query).len(), 2);
    query.severities.clear();
    query.cursor = Some((1000, "session2/end".into()));
    assert_eq!(
        walk(&conn, &query)
            .iter()
            .map(|event| event.eid.as_str())
            .collect::<Vec<_>>(),
        ["session1/end"]
    );
}

#[test]
fn subject_filters_are_specific_to_each_source_and_do_not_hide_linked_pruned_events() {
    let conn = database();
    session(&conn, 1, 100, Some(300), Some("source_ended"));
    session(&conn, 2, 100, Some(300), Some("source_ended"));
    conn.execute("UPDATE sessions SET pruned=1 WHERE id=2", [])
        .unwrap();
    run(&conn, 1, 1, 100, Some(200), Some(1));
    let mut by_channel = event("stored-channel", 200, "bili.warning", "warn");
    by_channel.node = "node1".into();
    by_channel.session_id = Some("session2".into());
    insert_event(&conn, &by_channel, Some("channel1"));
    let mut by_node = event("stored-node", 200, "bili.warning", "warn");
    by_node.node = "node2".into();
    insert_event(&conn, &by_node, Some("node1"));
    let mut no_subject = event("stored-no-subject", 200, "bili.warning", "warn");
    no_subject.node = "node1".into();
    no_subject.session_id = Some("session1".into());
    insert_event(&conn, &no_subject, None);
    notify(&conn, "notify", 200, false, None);
    let mut query = window(100, 300, 1);
    for (subject, stored) in [("channel1", "stored-channel"), ("node1", "stored-node")] {
        query.subject = Some(subject.into());
        let rows = walk(&conn, &query);
        assert_eq!(
            rows.iter()
                .map(|event| event.eid.as_str())
                .collect::<Vec<_>>(),
            ["session1/end", stored, "session1/run0", "session1/start"],
        );
        if subject == "channel1" {
            assert_eq!(rows[1].session_id.as_deref(), Some("session2"));
        }
    }
    query.subject = Some("CHANNEL1".into());
    assert!(walk(&conn, &query).is_empty());
}

#[test]
fn sparse_stored_and_notification_matches_are_selected_before_each_branch_limit() {
    let conn = database();
    let mut expected = Vec::new();
    for index in 0..1000 {
        let rare = [0, 3, 10].contains(&index);
        let stored = event(
            &format!("stored:{index}"),
            index,
            if rare {
                "bili.warning"
            } else {
                "cluster.quorum"
            },
            if rare { "error" } else { "info" },
        );
        insert_event(&conn, &stored, None);
        expected.push(stored);
        expected.push(notify(
            &conn,
            &format!("notify:{index}"),
            index,
            !rare,
            None,
        ));
    }
    for groups in [vec!["bili"], vec!["infra"], vec!["bili", "infra"]] {
        let mut query = window(0, 999, 1);
        query.groups = groups.into_iter().map(String::from).collect();
        query.severities = vec!["warn".into(), "error".into()];
        assert_eq!(walk(&conn, &query), matching(expected.clone(), &query));
    }
}

#[test]
fn duplicate_peer_short_pages_keep_the_last_visible_cursor() {
    let rows = [
        event("c", 100, "cluster.quorum", "warn"),
        event("b", 100, "cluster.quorum", "warn"),
        event("a", 100, "cluster.quorum", "warn"),
    ];
    let short = EventsPage {
        items: rows[..2].to_vec(),
        next_cursor: Some("100~b".into()),
        more: true,
        ..Default::default()
    };
    let merged = merge_events(vec![short.clone(), short], 5);
    assert_eq!(merged.items, rows[..2]);
    assert_eq!(merged.next_cursor.as_deref(), Some("100~b"));
    let tail = EventsPage {
        items: rows[2..].to_vec(),
        ..Default::default()
    };
    let merged_tail = merge_events(vec![tail.clone(), tail], 5);
    assert_eq!(merged_tail.items, rows[2..]);
    assert_eq!(merged_tail.next_cursor, None);
}

#[test]
fn fixed_sources_respect_kind_severity_pairs_and_keep_generic_stored_facts() {
    let conn = database();
    session(&conn, 1, 100, Some(300), Some("aborted"));
    run(&conn, 1, 1, 100, Some(150), Some(1));
    run(&conn, 2, 1, 160, Some(200), Some(0));
    run(&conn, 3, 1, 210, Some(250), Some(0));
    notify(&conn, "notify", 250, false, None);
    for (index, kind, severity) in [
        (0, "stream.started", "error"),
        (1, "stream.ended", "warn"),
        (2, "stream.failed", "info"),
        (3, "stream.reconnecting", "error"),
        (4, "notify.sent", "error"),
        (5, "stream.failed.child", "warn"),
    ] {
        insert_event(
            &conn,
            &event(&format!("stored:{index}"), 200, kind, severity),
            None,
        );
    }
    let all = walk(&conn, &window(100, 300, 100));
    assert_eq!(all.len(), 11);
    for kinds in [
        vec![],
        vec!["stream"],
        vec!["stream.started"],
        vec!["stream.ended"],
        vec!["stream.failed"],
        vec!["stream.reconnecting"],
        vec!["notify"],
        vec!["stream.failed", "notify.sent"],
        vec!["stream.failed.child"],
        vec!["Stream"],
        vec!["stream.sta"],
        vec!["stream\0"],
    ] {
        for severities in [
            vec![],
            vec!["info"],
            vec!["warn"],
            vec!["error"],
            vec!["debug"],
            vec!["warn", "error"],
        ] {
            for cursor in [
                None,
                Some((200, "stored:3".to_string())),
                Some((200, "session1/run1".to_string())),
            ] {
                let mut query = window(100, 300, 2);
                query.kinds = kinds.iter().map(|kind| (*kind).into()).collect();
                query.severities = severities
                    .iter()
                    .map(|severity| (*severity).into())
                    .collect();
                query.cursor = cursor;
                assert_eq!(
                    walk(&conn, &query),
                    matching(all.clone(), &query),
                    "{query:?}"
                );
            }
        }
    }
}

fn query_steps(conn: &Connection, query: &Query) -> (EventsPage, u64) {
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    };
    let steps = Arc::new(AtomicU64::new(0));
    let observer = Arc::clone(&steps);
    conn.progress_handler(
        100,
        Some(move || {
            observer.fetch_add(100, Ordering::Relaxed);
            false
        }),
    )
    .unwrap();
    let page = events(conn, query).unwrap();
    conn.progress_handler(0, None::<fn() -> bool>).unwrap();
    (page, steps.load(Ordering::Relaxed))
}

#[test]
fn filtered_same_second_violations_keep_the_same_echo_as_the_full_feed() {
    let conn = database();
    session(&conn, 1, 1, None, None);
    for (eid, kind) in [("first", "bili.cut_off"), ("last", "bili.warning.stop")] {
        let mut item = event(eid, 100, kind, "warn");
        item.session_id = Some("session1".into());
        item.detail = "当前直播间涉嫌违规".into();
        insert_event(&conn, &item, None);
    }
    let mut query = window(100, 100, 10);
    let full = events(&conn, &query).unwrap();
    assert_eq!(full.items.len(), 1);
    query.kinds = vec!["bili".into(), "bili.warning".into()];
    assert_eq!(events(&conn, &query).unwrap(), full);
}

#[test]
fn cursor_bounds_and_fixed_source_rejection_avoid_unrelated_history_scans() {
    let conn = database();
    insert_event(
        &conn,
        &event("stored:early", 100, "bili.warning", "error"),
        None,
    );
    let mut query = window(0, 10_000, 20);
    query.kinds = vec!["bili".into()];
    query.cursor = Some((100, "zzzz".into()));
    let (expected, before_steps) = query_steps(&conn, &query);
    assert_eq!(expected.items.len(), 1);
    let mut filtered = window(0, 10_000, 20);
    filtered.kinds = vec!["absent".into(), "other".into()];
    insert_event(&conn, &event("other:1", 80, "other.child", "info"), None);
    let (filtered_page, filtered_steps) = query_steps(&conn, &filtered);
    assert_eq!(filtered_page.items[0].eid, "other:1");
    conn.execute_batch(
        "WITH RECURSIVE sequence(value) AS (SELECT 1 UNION ALL SELECT value+1 FROM sequence WHERE value<3000)
         INSERT INTO events(eid,at,node,kind,severity,title,detail)
         SELECT 'newer:'||value,100+value,'node','bili.warning','error','','' FROM sequence;
         WITH RECURSIVE sequence(value) AS (SELECT 1 UNION ALL SELECT value+1 FROM sequence WHERE value<3000)
         INSERT INTO sessions(id,eid,node,boot_id,seq,platform,channel_id,channel_name,started_at,last_seen_at,ended_at,end_reason)
         SELECT value,'bulk:'||value,'node',1,value,'YT','channel','Channel',10,50,50,'source_ended' FROM sequence;
         INSERT INTO runs(eid,session_id,run,started_at,last_seen_at,ended_at,counted_failure)
         SELECT eid||'/physical',id,1,10,40,40,1 FROM sessions;
         INSERT INTO notify_sends(eid,at,node,event_key,phase,ok,suppressed,undelivered)
         SELECT eid||'/notify',40,'node','notify.test','fire',1,0,0 FROM sessions;",
    ).unwrap();
    let (actual, after_steps) = query_steps(&conn, &query);
    assert_eq!(actual, expected);
    assert!(
        after_steps < before_steps + 1000,
        "unrelated rows added VM steps: {before_steps} -> {after_steps}"
    );
    let (actual, steps) = query_steps(&conn, &filtered);
    assert_eq!(actual, filtered_page);
    assert!(
        steps < filtered_steps + 1000,
        "unrelated event kinds added VM steps: {filtered_steps} -> {steps}"
    );
}
