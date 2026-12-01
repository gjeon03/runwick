use super::*;
use crate::state::{Tab, layout::Node};

fn set() -> TabSet {
    TabSet {
        tabs: (1..=2)
            .map(|id| Tab {
                id,
                kind: TabKind::Terminal { host: HostKey::Local, session: uuid::Uuid::from_u128(id as u128) },
            })
            .collect(),
        layout: Some(Node::Split {
            axis: crate::state::layout::Axis::Horizontal,
            children: vec![Node::Pane { id: 1, tab: 1 }, Node::Pane { id: 2, tab: 2 }],
            shares: vec![0.5, 0.5],
        }),
        focused_pane: Some(1),
        next_pane_id: 3,
        zoomed: false,
    }
}

#[test]
fn action_and_recovery_get_rings_but_new_answers_and_output_do_not() {
    for (group, expected) in [
        (Group::Attention, vec![2]),
        (Group::Recover, vec![2]),
        (Group::Fresh, vec![]),
        (Group::Running, vec![]),
        (Group::Waiting, vec![]),
        (Group::Recent, vec![]),
    ] {
        let groups = HashMap::from([((HostKey::Local, uuid::Uuid::from_u128(2)), group)]);
        let result = Attention::decide(&set(), &groups, false);
        assert_eq!(result.rings, expected);
        assert_eq!(result.hidden, None);
        assert_eq!(result.rings.len(), runwick_core::api::activity::headline_counts([(Some(group), true)]).0);
    }
}

#[test]
fn ring_uses_headline_grouping_for_prompts_delegation_recovery_and_quiet_responses() {
    use runwick_core::api::activity::RequestIndex;
    use runwick_core::api::collab::ReqStatus;
    use runwick_core::api::sessions::{AttentionKind, Phase, Session, SessionLive};
    let session: Session = serde_json::from_value(serde_json::json!({
        "id": uuid::Uuid::from_u128(2), "project_id": uuid::Uuid::nil(), "workspace_id": uuid::Uuid::nil(),
        "title": "t", "title_user_set": false, "tool": "claude", "provider_conv_id": null,
        "parent_id": null, "role": null, "cwd": "/", "created_at": "2026-01-01T00:00:00Z",
        "last_active_at": null, "ended_at": null, "exit_code": null, "hidden": false, "archived": false,
        "env_version": 0, "interrupted": false
    }))
    .unwrap();
    for (kind, status, interrupted, unread, expected) in [
        (Some(AttentionKind::Approval), None, false, false, true),
        (Some(AttentionKind::Auth), None, false, false, true),
        (Some(AttentionKind::Choice), None, false, false, true),
        (None, Some(ReqStatus::NeedsInput), false, false, true),
        (None, Some(ReqStatus::Uncertain), false, false, true),
        (None, None, true, false, true),
        (Some(AttentionKind::Notify), None, false, false, false),
        (None, None, false, true, false),
        (None, Some(ReqStatus::Done), false, false, false),
    ] {
        let mut session = session.clone();
        session.interrupted = interrupted;
        let live: SessionLive = serde_json::from_value(serde_json::json!({
            "id": session.id, "phase": if interrupted { Phase::NotRunning } else { Phase::Running },
            "busy": false, "attention": kind.map(|kind| serde_json::json!({"kind": kind, "text": "prompt", "since": "2026-01-01T00:00:00Z"})),
            "last_output_at": null, "cols": 80, "rows": 24, "pid": null, "input_owner": null, "unread": unread
        })).unwrap();
        let requests: Vec<_> = status
            .into_iter()
            .map(|status| {
                let mut request = crate::views::collab::tests::request(status);
                request.worker_id = session.id;
                request.parent_id = Some(uuid::Uuid::from_u128(1));
                request
            })
            .collect();
        let group = RequestIndex::new(&requests).group(&session, Some(&live));
        let groups = group.map(|group| HashMap::from([((HostKey::Local, session.id), group)])).unwrap_or_default();
        let decision = Attention::decide(&set(), &groups, false);
        assert_eq!(!decision.rings.is_empty(), expected, "{kind:?} {status:?} {interrupted} {unread}");
        assert_eq!(decision.rings.len(), runwick_core::api::activity::headline_counts([(group, false)]).0);
    }
}

#[test]
fn hidden_attention_notice_follows_zoom_or_narrow_focus_without_quiet_dots() {
    for zoomed in [false, true] {
        let mut set = set();
        set.zoomed = zoomed;
        for group in [Group::Attention, Group::Recover, Group::Fresh] {
            let groups = HashMap::from([((HostKey::Local, uuid::Uuid::from_u128(2)), group)]);
            let result = Attention::decide(&set, &groups, true);
            assert!(result.rings.is_empty());
            assert_eq!(result.hidden, group.needs_person().then_some(2));
            set.focused_pane = Some(2);
            let focused = Attention::decide(&set, &groups, true);
            assert_eq!(focused.hidden, None);
            assert_eq!(focused.rings, if group.needs_person() { vec![2] } else { vec![] });
            set.focused_pane = Some(1);
        }
    }
}
