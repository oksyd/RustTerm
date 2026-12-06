use super::*;

#[test]
fn clipboard_shortcuts_own_only_their_remote_key_edges() {
    let mut input = Input {
        clipboard: true,
        ..Default::default()
    };
    let mut events = Vec::new();
    for (key, pressed) in [
        (29, true),
        (47, true),
        (47, false),
        (46, true),
        (46, false),
        (29, false),
    ] {
        input.key(key, pressed, &mut events);
    }
    assert!(matches!(
        events.as_slice(),
        [
            SpanEvent::Input(RdpCommand::Key {
                scancode: 0x1d,
                pressed: true
            }),
            SpanEvent::Paste(RdpPasteShortcut::CtrlV),
            SpanEvent::Copy,
            SpanEvent::Input(RdpCommand::Key {
                scancode: 0x2e,
                pressed: true
            }),
            SpanEvent::Input(RdpCommand::Key {
                scancode: 0x2e,
                pressed: false
            }),
            SpanEvent::Input(RdpCommand::Key {
                scancode: 0x1d,
                pressed: false
            }),
        ]
    ));
}

#[test]
fn pause_sends_the_extended_control_and_num_lock_sequence() {
    let mut input = Input::default();
    let mut events = Vec::new();
    input.key(119, true, &mut events);
    input.key(119, false, &mut events);
    assert!(matches!(
        events.as_slice(),
        [
            SpanEvent::Input(RdpCommand::Key {
                scancode: 0xe11d,
                pressed: true
            }),
            SpanEvent::Input(RdpCommand::Key {
                scancode: 0x45,
                pressed: true
            }),
            SpanEvent::Input(RdpCommand::Key {
                scancode: 0xe11d,
                pressed: false
            }),
            SpanEvent::Input(RdpCommand::Key {
                scancode: 0x45,
                pressed: false
            }),
        ]
    ));
}

#[test]
fn release_chord_does_not_steal_altgr_or_shortcuts_with_a_third_key() {
    for (second, third, exits) in [(56, None, true), (100, None, false), (56, Some(30), false)] {
        let mut input = Input::default();
        let mut events = Vec::new();
        input.key(97, true, &mut events);
        input.key(second, true, &mut events);
        if let Some(key) = third {
            input.key(key, true, &mut events);
            input.key(key, false, &mut events);
        }
        input.key(97, false, &mut events);
        input.key(second, false, &mut events);
        assert_eq!(
            events.iter().any(|event| matches!(event, SpanEvent::Exit)),
            exits
        );
    }
}

#[test]
fn focus_loss_releases_keys_and_cancels_pending_repeats() {
    let mut input = Input::default();
    let mut events = Vec::new();
    input.key(30, true, &mut events);
    input.repeating = Some((30, Instant::now()));
    input.pending_blur = true;
    input.repeat(&mut events);
    input.key(30, false, &mut events);
    assert!(matches!(
        events.as_slice(),
        [
            SpanEvent::Input(RdpCommand::Key {
                scancode: 0x1e,
                pressed: true
            }),
            SpanEvent::Input(RdpCommand::ReleaseAll),
        ]
    ));
    assert!(input.repeat_after().is_none());
}

#[test]
fn host_modifiers_held_before_focus_cannot_trigger_clipboard_or_session_shortcuts() {
    let mut input = Input {
        clipboard: true,
        ..Default::default()
    };
    input.keys.insert(29);
    input.gesture.prime(&[29]);
    let mut events = Vec::new();
    input.key(47, true, &mut events);
    input.key(47, false, &mut events);
    input.key(29, false, &mut events);
    assert!(matches!(
        events.as_slice(),
        [
            SpanEvent::Input(RdpCommand::Key {
                scancode: 0x2f,
                pressed: true
            }),
            SpanEvent::Input(RdpCommand::Key {
                scancode: 0x2f,
                pressed: false
            })
        ]
    ));
}

#[test]
fn both_fullscreen_exit_shortcuts_are_consumed_and_secure_attention_stays_remote() {
    for key in [102, 107, 119] {
        let mut input = Input::default();
        let mut events = Vec::new();
        for (code, press) in [
            (29, true),
            (56, true),
            (key, true),
            (key, false),
            (56, false),
            (29, false),
        ] {
            input.key(code, press, &mut events);
        }
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, SpanEvent::Exit))
                .count(),
            usize::from(key != 107)
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, SpanEvent::SecureAttention))
                .count(),
            usize::from(key == 107)
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, SpanEvent::Input(_)))
                .count(),
            4
        );
    }
}

#[test]
fn keyboard_reactivation_restores_only_modifiers_and_absolute_locks() {
    let mut input = Input::default();
    let mut events = Vec::new();
    for key in [97, 54, 30] {
        input.key(key, true, &mut events);
    }
    input.repeating = Some((30, Instant::now()));
    let locks = rustrdp::KeyboardLocks {
        caps_lock: true,
        ..Default::default()
    };
    let restored = input.restore_keyboard(Some(locks));
    assert!(matches!(restored.as_slice(),[
        RdpCommand::ReleaseAll,
        RdpCommand::SynchronizeKeyboard(value),
        RdpCommand::Key{scancode:0x36,pressed:true},
        RdpCommand::Key{scancode:0xe01d,pressed:true}
    ] if *value==locks));
    assert!(input.repeat_after().is_none());
    events.clear();
    for key in [30, 97, 54] {
        input.key(key, false, &mut events);
    }
    assert!(matches!(
        events.as_slice(),
        [
            SpanEvent::Input(RdpCommand::Key {
                scancode: 0xe01d,
                pressed: false
            }),
            SpanEvent::Input(RdpCommand::Key {
                scancode: 0x36,
                pressed: false
            }),
        ]
    ));
}
