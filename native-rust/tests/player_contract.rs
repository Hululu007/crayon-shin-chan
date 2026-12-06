use crayon_core::player_contract::{
    BridgeGate, Command, EventKind, TrackKind, TrackSnapshot, VERSION,
};
use crayon_core::sr_policy::{Mode, Tier};
use serde_json::json;

#[test]
fn events_require_current_session_version_and_monotonic_sequence() {
    let mut bridge = BridgeGate::default();
    bridge.begin("current", Mode::Auto).unwrap();
    let message = json!({"version":VERSION,"session":"current","sequence":1,"event":"pause","position":3.0,"duration":10.0});
    assert!(bridge.accept(message.clone()).unwrap().is_some());
    assert!(bridge.accept(message.clone()).unwrap().is_none());
    let mut stale = message.clone();
    stale["session"] = json!("old");
    stale["sequence"] = json!(99);
    assert!(bridge.accept(stale).unwrap().is_none());
    let mut invalid = message;
    invalid["version"] = json!(VERSION + 1);
    invalid["sequence"] = json!(2);
    assert!(bridge.accept(invalid).is_err());
    assert!(
        bridge
            .accept(json!({"version":VERSION,"session":"current","sequence":2,"event":"playing"}))
            .unwrap()
            .is_some()
    );
}

#[test]
fn protocol_rejects_unknown_events_oversized_data_and_invalid_timeline() {
    let mut bridge = BridgeGate::default();
    bridge.begin("s", Mode::Auto).unwrap();
    for event in [
        json!({"event":"execute","code":"shell"}),
        json!({"event":"pause","position":-1}),
        json!({"event":"levels","levels":vec![json!({"height":1080,"bitrate":10});65]}),
        json!({"event":"error","error":"x".repeat(140_000)}),
    ] {
        let mut input = event;
        input["version"] = json!(VERSION);
        input["session"] = json!("s");
        input["sequence"] = json!(1);
        assert!(bridge.accept(input).is_err());
    }
    assert!(
        bridge
            .accept(json!({"version":VERSION,"session":"s","sequence":1,"event":"pause"}))
            .unwrap()
            .is_some()
    );
}

#[test]
fn commands_are_typed_correlated_and_scoped_to_active_session() {
    let mut bridge = BridgeGate::default();
    bridge.begin("s", Mode::Auto).unwrap();
    let first = bridge
        .command("s", Command::Seek { position: 12.5 })
        .unwrap();
    let second = bridge.command("s", Command::Pause).unwrap();
    assert_eq!(first.version, VERSION);
    assert!(second.sequence > first.sequence);
    assert_ne!(first.request_id, second.request_id);
    assert!(bridge.command("old", Command::Pause).is_err());
    assert!(
        bridge
            .command("s", Command::Seek { position: f64::NAN })
            .is_err()
    );
    let serialized = serde_json::to_value(&first).unwrap();
    assert_eq!(serialized["command"], "seek");
    assert_eq!(serialized["position"], 12.5);
    assert!(first.validate_reply(&json!({"version":VERSION,"session":"s","requestId":first.request_id,"sequence":first.sequence,"ok":true,"result":null})).is_ok());
    assert!(
        first
            .validate_reply(
                &json!({"version":VERSION,"session":"other","requestId":first.request_id,"ok":true})
            )
            .is_err()
    );
}

#[test]
fn command_replies_bind_the_sequence_and_validate_snapshots() {
    let mut bridge = BridgeGate::default();
    bridge.begin("s", Mode::Auto).unwrap();
    let command = bridge.command("s", Command::Snapshot).unwrap();
    let reply = json!({"version":VERSION,"session":"s","requestId":command.request_id,
        "sequence":command.sequence,"ok":true,
        "result":{"position":12.5,"duration":100.0,"capturing":false}});
    assert!(command.validate_reply(&reply).is_ok());
    for (key, value) in [
        ("sequence", json!(command.sequence + 1)),
        ("requestId", json!("other")),
    ] {
        let mut invalid = reply.clone();
        invalid[key] = value;
        assert!(command.validate_reply(&invalid).is_err());
    }
    for result in [
        json!(null),
        json!({"position":-1,"duration":100,"capturing":false}),
        json!({"position":10,"duration":"100","capturing":false}),
        json!({"position":10,"duration":100,"capturing":"false"}),
    ] {
        let mut invalid = reply.clone();
        invalid["result"] = result;
        assert!(command.validate_reply(&invalid).is_err());
    }
}

#[test]
fn event_sequence_must_fit_the_javascript_integer_range() {
    let mut bridge = BridgeGate::default();
    bridge.begin("s", Mode::Auto).unwrap();
    assert!(
        bridge
            .accept(json!({"version":VERSION,"session":"s","event":"pause",
        "sequence":9_007_199_254_740_992_u64}))
            .is_err()
    );
    assert!(
        bridge
            .accept(json!({"version":VERSION,"session":"s","event":"pause",
        "sequence":9_007_199_254_740_991_u64}))
            .unwrap()
            .is_some()
    );
}

#[test]
fn delayed_old_destroy_cannot_reset_the_new_command_sequence() {
    let mut bridge = BridgeGate::default();
    bridge.begin("a", Mode::Auto).unwrap();
    let first = bridge.command("a", Command::Pause).unwrap();
    bridge.begin("b", Mode::Auto).unwrap();
    let next = bridge.command("b", Command::Pause).unwrap();
    let cleanup = bridge.command("a", Command::Destroy).unwrap();
    let after = bridge.command("b", Command::Snapshot).unwrap();
    assert!(
        first.sequence < next.sequence
            && next.sequence < cleanup.sequence
            && cleanup.sequence < after.sequence
    );
    assert_eq!(bridge.active_session().as_deref(), Some("b"));
}

#[test]
fn destroyed_session_is_retired_but_its_final_progress_is_delivered() {
    let mut bridge = BridgeGate::default();
    bridge.begin("current", Mode::Auto).unwrap();
    let final_event = bridge
        .accept(json!({"version":VERSION,"session":"current",
        "sequence":1,"event":"destroy","position":8.0,"duration":634.0}))
        .unwrap()
        .unwrap();
    assert!(matches!(final_event.kind, EventKind::Destroy));
    assert_eq!(final_event.position, 8.0);
    assert_eq!(bridge.active_session(), None);
    assert!(bridge.command("current", Command::Snapshot).is_err());
    assert!(
        bridge
            .accept(json!({"version":VERSION,"session":"current",
        "sequence":2,"event":"timeupdate","position":9.0}))
            .unwrap()
            .is_none()
    );
    assert!(bridge.command("current", Command::Destroy).is_ok());
}

#[test]
fn delayed_old_destroy_event_cannot_retire_the_current_session() {
    let mut bridge = BridgeGate::default();
    bridge.begin("old", Mode::Auto).unwrap();
    bridge.begin("current", Mode::Auto).unwrap();
    assert!(
        bridge
            .accept(json!({"version":VERSION,"session":"old",
        "sequence":999,"event":"destroy"}))
            .unwrap()
            .is_none()
    );
    assert_eq!(bridge.active_session().as_deref(), Some("current"));
    assert!(bridge.command("current", Command::Snapshot).is_ok());
}

#[test]
fn super_resolution_uses_per_session_rust_state_and_resets_on_replacement() {
    let mut bridge = BridgeGate::default();
    bridge.begin("a", Mode::Auto).unwrap();
    let event = bridge
        .accept(
            json!({"version":VERSION,"session":"a","sequence":1,"event":"srSample","sample":{
                "now":0,"sourceWidth":1280,"sourceHeight":720,"outputWidth":1920,"outputHeight":1080
            }}),
        )
        .unwrap()
        .unwrap();
    let EventKind::SrSample { sample } = event.kind else {
        panic!("wrong event")
    };
    assert_eq!(bridge.sample(&sample).tier, Tier::Low);
    bridge.begin("b", Mode::Off).unwrap();
    assert_eq!(bridge.sample(&sample).tier, Tier::Off);
    assert!(
        bridge
            .accept(json!({"version":VERSION,"session":"a","sequence":999,"event":"srReset"}))
            .unwrap()
            .is_none()
    );
}

fn track_snapshot(revision: u64) -> serde_json::Value {
    json!({"revision":revision,"audio":[{"id":1,"label":"原声","language":"zh","active":true}],
        "subtitles":[{"id":1,"label":"中文字幕","language":"zh","active":false}]})
}

#[test]
fn track_selection_requires_the_current_snapshot_and_an_existing_opaque_id() {
    let mut gate = BridgeGate::default();
    gate.begin("current", Mode::Auto).unwrap();
    let event = |sequence, revision| json!({"version":VERSION,"session":"current","sequence":sequence,"event":"tracks","tracks":track_snapshot(revision)});
    gate.accept(event(1, 2)).unwrap().unwrap();
    for (revision, kind, id) in [
        (1, TrackKind::Audio, Some(1)),
        (2, TrackKind::Audio, None),
        (2, TrackKind::Audio, Some(0)),
        (2, TrackKind::Audio, Some(2)),
        (2, TrackKind::Subtitle, Some(3)),
    ] {
        assert!(
            gate.command("current", Command::SelectTrack { revision, kind, id })
                .is_err()
        );
    }
    assert!(gate.accept(event(2, 1)).unwrap().is_none());
    assert_eq!(gate.tracks().revision, 2);
    let command = gate
        .command(
            "current",
            Command::SelectTrack {
                revision: 2,
                kind: TrackKind::Audio,
                id: Some(1),
            },
        )
        .unwrap();
    let serialized = serde_json::to_value(&command).unwrap();
    assert_eq!(serialized["kind"], "audio");
    assert_eq!(serialized["id"], 1);
    assert!(
        gate.command(
            "current",
            Command::SelectTrack {
                revision: 2,
                kind: TrackKind::Subtitle,
                id: None
            }
        )
        .is_ok()
    );
    let mut reply = json!({"version":VERSION,"session":"current","requestId":command.request_id,"sequence":command.sequence,"ok":true,"result":track_snapshot(3)});
    assert!(command.validate_reply(&reply).is_ok());
    reply["result"] = track_snapshot(2);
    assert!(command.validate_reply(&reply).is_err());
    reply["result"] = json!(true);
    assert!(command.validate_reply(&reply).is_err());
    gate.accept(event(3, 4)).unwrap().unwrap();
    let retained = gate
        .accept_track_reply(
            "current",
            serde_json::from_value(track_snapshot(3)).unwrap(),
        )
        .unwrap();
    assert_eq!(retained.revision, 4);
    gate.begin("next", Mode::Auto).unwrap();
    assert_eq!(gate.tracks(), TrackSnapshot::default());
    assert!(
        gate.command(
            "next",
            Command::SelectTrack {
                revision: 2,
                kind: TrackKind::Audio,
                id: Some(1)
            }
        )
        .is_err()
    );
    assert!(
        gate.accept_track_reply(
            "current",
            serde_json::from_value(track_snapshot(4)).unwrap()
        )
        .is_err()
    );
    assert!(gate.accept(event(99, 99)).unwrap().is_none());
    assert_eq!(gate.tracks(), TrackSnapshot::default());
}

#[test]
fn track_metadata_limits_duplicate_ids_and_active_flags_are_validated_before_retention() {
    let mut invalid = Vec::new();
    for (field, value) in [
        ("revision", json!(0)),
        ("revision", json!(9_007_199_254_740_992_u64)),
        (
            "audio",
            json!(vec![track_snapshot(1)["audio"][0].clone(); 65]),
        ),
    ] {
        let mut tracks = track_snapshot(1);
        tracks[field] = value;
        invalid.push(tracks);
    }
    for (field, value) in [
        ("id", json!(0)),
        ("id", json!(9_007_199_254_740_992_u64)),
        ("label", json!("中".repeat(86))),
        ("language", json!("x".repeat(65))),
        ("extra", json!(true)),
    ] {
        let mut tracks = track_snapshot(1);
        tracks["audio"][0][field] = value;
        invalid.push(tracks);
    }
    let mut duplicate = track_snapshot(1);
    duplicate["audio"][0]["active"] = json!(false);
    duplicate["audio"] = json!([duplicate["audio"][0], duplicate["audio"][0]]);
    invalid.push(duplicate);
    let mut active = track_snapshot(1);
    active["audio"] = json!([{"id":1,"label":"a","language":"","active":true},{"id":2,"label":"b","language":"","active":true}]);
    invalid.push(active);
    let mut gate = BridgeGate::default();
    gate.begin("s", Mode::Auto).unwrap();
    for tracks in invalid {
        assert!(gate.accept(json!({"version":VERSION,"session":"s","sequence":1,"event":"tracks","tracks":tracks})).is_err());
        assert_eq!(gate.tracks(), TrackSnapshot::default());
    }
    let mut boundary = track_snapshot(1);
    boundary["audio"][0]["label"] = json!("😀".repeat(64));
    gate.accept(
        json!({"version":VERSION,"session":"s","sequence":1,"event":"tracks","tracks":boundary}),
    )
    .unwrap()
    .unwrap();
    gate.accept(json!({"version":VERSION,"session":"s","sequence":2,"event":"destroy"}))
        .unwrap()
        .unwrap();
    assert_eq!(gate.tracks(), TrackSnapshot::default());
}

#[test]
fn super_resolution_mode_changes_are_rust_transactions_and_reject_javascript_intents() {
    let mut gate = BridgeGate::default();
    gate.begin("s", Mode::Auto).unwrap();
    assert!(
        gate.accept(
            json!({"version":VERSION,"session":"s","sequence":1,"event":"srMode","mode":"high"})
        )
        .is_err()
    );
    assert!(gate.prepare_mode("old", Mode::High).is_err());
    let original = gate.policy_snapshot();
    assert_eq!(gate.prepare_mode("s", Mode::Off).unwrap().mode, Mode::Off);
    assert!(gate.mode_pending());
    assert!(gate.prepare_mode("s", Mode::High).is_err());
    assert_eq!(gate.reset_policy(), original);
    assert_eq!(gate.finish_mode("s", false).unwrap(), original);
    assert!(!gate.mode_pending());
    gate.prepare_mode("s", Mode::Balanced).unwrap();
    assert_eq!(gate.finish_mode("s", true).unwrap().mode, Mode::Balanced);
    gate.prepare_mode("s", Mode::High).unwrap();
    gate.begin("next", Mode::Off).unwrap();
    assert!(!gate.mode_pending());
    assert!(gate.finish_mode("s", true).is_err());
    assert_eq!(gate.policy_snapshot().mode, Mode::Off);
    gate.prepare_mode("next", Mode::Balanced).unwrap();
    gate.accept(json!({"version":VERSION,"session":"next","sequence":1,"event":"destroy"}))
        .unwrap()
        .unwrap();
    assert!(!gate.mode_pending());
    assert!(gate.finish_mode("next", true).is_err());
}

#[test]
fn multipart_resume_and_history_use_one_global_timeline_across_segment_boundaries() {
    use crayon_core::{playback::Playback, storage::Store};
    use std::sync::Arc;
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path()).unwrap());
    let entry = json!({"siteKey":"bili","vodId":"42","lineIndex":0,"epIndex":0});
    let mut previous = entry.clone();
    previous["position"] = json!(15);
    previous["duration"] = json!(30);
    store.record_history(previous).unwrap();
    let playback = Playback::new(store.clone());
    let mut gate = BridgeGate::default();
    gate.begin("flv", Mode::Auto).unwrap();
    playback.attach("flv", entry.clone()).unwrap();
    // The first FLV is 10s; resume at 15s belongs to the second FLV. Both
    // the DOM media events and commands retain the library's full 30s timeline.
    let loaded = json!({"version":VERSION,"session":"flv","sequence":1,"event":"loadedmetadata","position":0,"duration":30});
    gate.accept(loaded.clone()).unwrap().unwrap();
    let action = playback.event(&loaded, 1000).unwrap().action.unwrap();
    assert_eq!(action["seek"], 15.0);
    let command = gate
        .command(
            "flv",
            Command::Seek {
                position: action["seek"].as_f64().unwrap(),
            },
        )
        .unwrap();
    assert_eq!(serde_json::to_value(command).unwrap()["position"], 15.0);
    for (sequence, event, position) in [(2, "resumed", 15), (3, "timeupdate", 22), (4, "pause", 24)]
    {
        let event = json!({"version":VERSION,"session":"flv","sequence":sequence,"event":event,"position":position,"duration":30});
        gate.accept(event.clone()).unwrap().unwrap();
        playback.event(&event, sequence * 5000).unwrap();
    }
    let history = store.read("history", json!([])).unwrap();
    assert_eq!(history[0]["position"].as_f64(), Some(24.0));
    assert_eq!(history[0]["duration"].as_f64(), Some(30.0));
    playback.attach("next", entry).unwrap();
    let action = playback
        .event(
            &json!({"session":"next","event":"loadedmetadata","position":0,"duration":30}),
            30000,
        )
        .unwrap()
        .action
        .unwrap();
    assert_eq!(action["seek"], 24.0);
}
