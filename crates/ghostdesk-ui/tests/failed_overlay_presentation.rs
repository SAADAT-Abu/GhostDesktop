//! @author kongweiguang

use ghostdesk_ui::session::{
    build_failed_card_copy_text, build_failed_card_presentation, classify_failed_card_guidance,
};

#[test]
fn failed_card_presentation_refines_issue2_d3d11_unsupported_error() {
    let raw = "The host media pipeline failed to start: Media pipeline error: D3D11CreateDevice failed: The specified device interface or feature level is not supported on this system. (0x887A0004)";
    let model = build_failed_card_presentation(raw);

    assert!(
        model
            .summary
            .contains("does not support hardware desktop capture")
    );
    assert!(model.summary.contains("0x887A0004"));
    assert!(!model.summary.contains("Media pipeline error:"));
    assert!(!model.summary.contains("The specified device"));

    let guidance = model
        .guidance
        .expect("must provide troubleshooting guidance for 0x887A0004");
    assert!(guidance.contains("automatic capture downgrade"));

    let detail = model
        .technical_detail
        .expect("raw COM error should keep concise technical details for advanced troubleshooting");
    assert!(detail.starts_with("D3D11CreateDevice failed"));
    assert!(!detail.contains("The host media pipeline failed to start:"));

    let friendly_new_host = "The host graphics environment or graphics driver does not support hardware desktop capture (0x887A0004). Check the host graphics driver and retry";
    let clean_model = build_failed_card_presentation(friendly_new_host);
    assert!(clean_model.summary.contains("0x887A0004"));
    assert!(clean_model.guidance.is_some());
    assert!(
        clean_model.technical_detail.is_none(),
        "already friendly host description must not duplicate into a monospace technical block: {clean_model:?}"
    );
}

#[test]
fn failed_card_guidance_covers_lock_screen_headless_uipi_and_auth() {
    let lock = build_failed_card_presentation(
        "The host media pipeline failed to start: Media pipeline error: DuplicateOutput failed (0x80070005)",
    );
    assert!(lock.summary.contains("denied by the system"));
    assert!(lock.summary.contains("0x80070005"));
    assert!(
        lock.guidance
            .is_some_and(|g| g.contains("Background system service"))
    );
    assert!(
        lock.technical_detail
            .as_deref()
            .is_some_and(|d| d.contains("DuplicateOutput"))
    );

    let friendly_lock = build_failed_card_presentation(
        "The host screen capture was denied by the system (0x80070005): the remote may be on a screen-off lock screen; enable Background system service and retry",
    );
    assert!(
        friendly_lock.technical_detail.is_none(),
        "friendly lock-screen message should not produce a redundant monospace block"
    );

    assert!(
        classify_failed_card_guidance("The host detected no usable display output")
            .is_some_and(|g| g.contains("virtual display"))
    );
    assert!(
        classify_failed_card_guidance(
            "SendInput was blocked by an elevated administrator window (UIPI)"
        )
        .is_some_and(|g| g.contains("Background system service"))
    );
    assert!(
        classify_failed_card_guidance("Authentication failed: incorrect temporary PIN")
            .is_some_and(|g| g.contains("start the connection again from the console"))
    );
}

#[test]
fn unavailable_auth_method_guidance_is_actionable_and_localized() {
    let trusted = build_failed_card_presentation(
        "The host has not enabled the selected authentication method: Trusted device passwordless access",
    );
    assert!(
        trusted.guidance.is_some_and(|guidance| {
            guidance.contains("has not added this computer as a trusted device")
                && guidance.contains("Exit to the console")
                && guidance.contains("temporary PIN or unattended password")
        }),
        "trusted-device branch must explain how to fall back to external credentials: {trusted:?}"
    );

    let legacy = build_failed_card_presentation(
        "The host has not enabled the selected authentication method: TrustedPeerKey (legacy TemporaryPin / UnattendedPassword)",
    );
    assert!(!legacy.summary.contains("TrustedPeerKey"));
    assert!(!legacy.summary.contains("TemporaryPin"));
    assert!(!legacy.summary.contains("UnattendedPassword"));
    assert!(
        legacy
            .summary
            .contains("Trusted device passwordless access")
    );
    assert!(legacy.summary.contains("Temporary PIN"));
    assert!(legacy.summary.contains("Unattended password"));
    assert!(
        legacy
            .guidance
            .is_some_and(|guidance| guidance.contains("trusted device")),
        "legacy enum text must also enter trusted-device guidance: {legacy:?}"
    );

    for marker_only in ["Trusted device passwordless access", "TrustedPeerKey"] {
        assert!(
            classify_failed_card_guidance(marker_only)
                .is_some_and(|guidance| guidance.contains("Exit to the console")),
            "marker-only input must still provide actionable guidance: {marker_only}"
        );
    }

    let other = build_failed_card_presentation(
        "The host has not enabled the selected authentication method: Temporary PIN",
    );
    assert!(
        other.guidance.is_some_and(|guidance| {
            guidance.contains(
                "confirm whether the peer enabled the temporary PIN or the unattended password",
            ) && !guidance.contains("has not added this computer as a trusted device")
        }),
        "other disabled methods must not be misreported as a trust issue: {other:?}"
    );
}

#[test]
fn failed_card_copy_text_is_structured_and_clean() {
    let copied = build_failed_card_copy_text(
        "Connection failed",
        "OFFICE-PC",
        "The host media pipeline failed to start: Media pipeline error: D3D11CreateDevice failed (0x887A0004)",
    );
    assert!(copied.contains("Status: Connection failed"), "{}", copied);
    assert!(copied.contains("Target host: OFFICE-PC"));
    assert!(copied.contains("Details: D3D11CreateDevice failed (0x887A0004)"));
    assert!(!copied.contains("The host media pipeline failed to start:"));
    assert!(!copied.contains("Media pipeline error"));
}

/// Regression test: host failure reasons map to consistent, actionable guidance across verbose and
/// concise phrasings.
#[test]
fn english_host_failure_reasons_map_to_consistent_guidance() {
    let pairs = [
        (
            "The host has not enabled the selected authentication method: Temporary PIN",
            "The host has not enabled the selected authentication method: Unattended password",
        ),
        (
            "The host detected no usable display output (it may be screen-off or have no display). Light up the remote screen or enable a virtual display on the host and retry",
            "No active DXGI display output available",
        ),
        (
            "The host has not enabled the selected authentication method: Trusted device passwordless access",
            "TrustedPeerKey",
        ),
    ];
    for (verbose, concise) in pairs {
        let verbose_guidance = classify_failed_card_guidance(verbose);
        assert!(verbose_guidance.is_some(), "no guidance for {verbose:?}");
        assert_eq!(
            verbose_guidance,
            classify_failed_card_guidance(concise),
            "verbose and concise reasons must share guidance: {verbose:?}"
        );
    }
}
