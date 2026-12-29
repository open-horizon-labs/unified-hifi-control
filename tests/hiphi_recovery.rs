use unified_hifi_control::app::api::HiphiPairingStatus;

#[test]
fn stopped_connector_does_not_promise_retries() {
    let status: HiphiPairingStatus = serde_json::from_value(serde_json::json!({
        "paired": true, "installation_id": "test", "connector_state": "offline"
    }))
    .unwrap();
    assert_eq!(status.display_state(), "Paired · offline");
}

#[test]
fn rejected_proof_does_not_claim_access_was_revoked_or_lost() {
    for (state, label) in [
        ("revoked", "Cloud access revoked"),
        ("pairing_rejected", "HiPhi Cloud rejected this pairing"),
    ] {
        let status: HiphiPairingStatus = serde_json::from_value(serde_json::json!({
            "paired": true, "installation_id": "test", "connector_state": state,
            "can_resume": false
        }))
        .unwrap();
        assert_eq!(status.display_state(), label);
    }
}

#[test]
fn quarantined_connector_explains_pause() {
    let status: HiphiPairingStatus = serde_json::from_value(serde_json::json!({
        "paired": true, "installation_id": "test", "connector_state": "paused",
        "pause_reason": "cost_limit", "can_resume": true
    }))
    .unwrap();
    assert_eq!(status.display_state(), "Cloud paused · cost protection");
}

#[test]
fn changed_file_access_has_a_readable_explanation() {
    let status: HiphiPairingStatus = serde_json::from_value(serde_json::json!({
        "paired": true, "installation_id": "test", "connector_state": "paused",
        "pause_reason": "permissions_changed", "can_resume": true
    }))
    .unwrap();
    assert_eq!(status.display_state(), "Remote control is disconnected");
}
