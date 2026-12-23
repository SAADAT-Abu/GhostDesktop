//! @author kongweiguang

use super::*;
use crate::input::GHOSTDESK_INJECTED_EXTRA_INFO;
use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT_KEYBOARD, KEYBDINPUT};

#[test]
fn capslock_release_emits_only_keyup_and_retains_ledger_on_failure() {
    let caps = sc_key(0x3A, false);
    let mut keys = HashSet::new();
    let mut buttons = HashSet::new();
    keys.insert(caps);

    let decode_keyboard_batch = |batch: &[INPUT]| -> Vec<(u16, u16, usize)> {
        batch
            .iter()
            .map(|input| {
                assert_eq!(input.r#type, INPUT_KEYBOARD);
                // SAFETY: `r#type == INPUT_KEYBOARD` was asserted, so reading `ki` is safe.
                let ki: KEYBDINPUT = unsafe { input.Anonymous.ki };
                assert!(
                    ki.dwFlags.contains(KEYEVENTF_KEYUP),
                    "CapsLock release batch must not inject an extra Pressed event"
                );
                (ki.wScan, ki.wVk.0, ki.dwExtraInfo)
            })
            .collect()
    };

    let mut failed_batch = Vec::new();
    let failed = release(&mut keys, &mut buttons, |batch| {
        failed_batch = batch;
        Err(AppError::Media("UIPI".into()))
    });
    assert!(failed.is_err());
    assert!(
        keys.contains(&caps),
        "pending CapsLock release record must be kept after failure"
    );
    assert!(buttons.is_empty());
    let failed_rows = decode_keyboard_batch(&failed_batch);
    assert_eq!(failed_rows.len(), ALL_MODIFIER_KEYS.len() + 1);
    let caps_rows: Vec<_> = failed_rows
        .iter()
        .filter(|&&(scan, vk, _)| scan == 0x3A && vk == 0x14)
        .collect();
    assert_eq!(
        caps_rows.len(),
        1,
        "only a single CapsLock Released event may be emitted"
    );
    assert_eq!(caps_rows[0].2, GHOSTDESK_INJECTED_EXTRA_INFO);

    let mut retried_batch = Vec::new();
    release(&mut keys, &mut buttons, |batch| {
        retried_batch = batch;
        Ok(())
    })
    .expect("retry after preserving ledger on failure should succeed");
    assert!(keys.is_empty() && buttons.is_empty());
    let retried_rows = decode_keyboard_batch(&retried_batch);
    assert_eq!(retried_rows.len(), ALL_MODIFIER_KEYS.len() + 1);
    assert_eq!(
        retried_rows
            .iter()
            .filter(|&&(scan, vk, _)| scan == 0x3A && vk == 0x14)
            .count(),
        1
    );
}

/// Simulates delivery and UIPI failures with doubles, verifying the retry batch still contains
/// ordinary keys and mouse releases.
#[test]
fn failed_edges_and_release_batch_remain_retryable() {
    let failed = || Err(AppError::Media("UIPI".into()));
    let mut keys = HashSet::new();
    let mut buttons = HashSet::new();
    let key = sc_key(30, false);
    let button = MouseButton::Left;
    assert!(commit(&mut keys, key, true, failed()).is_err());
    assert!(commit(&mut buttons, button, true, failed()).is_err());
    assert!(keys.is_empty() && buttons.is_empty());
    commit(&mut keys, key, true, Ok(())).unwrap();
    commit(&mut buttons, button, true, Ok(())).unwrap();
    assert!(commit(&mut keys, key, false, failed()).is_err());
    assert!(commit(&mut buttons, button, false, failed()).is_err());
    assert!(release(&mut keys, &mut buttons, |_| failed()).is_err());
    assert!(keys.contains(&key) && buttons.contains(&button));
    release(&mut keys, &mut buttons, |batch| {
        assert_eq!(batch.len(), ALL_MODIFIER_KEYS.len() + 2);
        Ok(())
    })
    .unwrap();
    assert!(keys.is_empty() && buttons.is_empty());
}
