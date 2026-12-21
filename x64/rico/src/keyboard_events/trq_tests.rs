use super::*;

#[test]
fn morfin_actions_match_their_turkish_q_key_caps() {
    let rows = bindings(TR_Q_KEY_BINDS).unwrap();
    for (action, vk, label) in [
        ("INPUT_FRONTEND_PAUSE", 0x1b, "Esc"),
        ("INPUT_GAME_MENU_ACCEPT", 0x0d, "<ENTER>"),
        ("INPUT_CELLPHONE_CANCEL", 0x08, "<BKSP>"),
        ("INPUT_JUMP", 0x20, "<SPACE>"),
        ("INPUT_VEH_HANDBRAKE", 0x20, "<SPACE>"),
        ("INPUT_SPRINT", 0xa0, "Shift"),
        ("INPUT_DUCK", 0xa2, "Ctrl"),
        ("INPUT_ENTER", 0x46, "F"),
        ("INPUT_VEH_EXIT", 0x46, "F"),
        ("INPUT_RELOAD", 0x52, "R"),
        ("INPUT_COVER", 0x51, "Q"),
        ("INPUT_CONTEXT", 0x45, "E"),
        ("INPUT_DANCE", 0x45, "E"),
        ("INPUT_OPEN_WHEEL_MENU", 0x09, "Tab"),
        ("INPUT_MAP", 0x4d, "M"),
        ("INPUT_SWITCH_SHOULDER", 0x4f, "O"),
        ("INPUT_DIVE", 0x50, "P"),
        ("INPUT_VEH_HEADLIGHT", 0x48, "H"),
        ("INPUT_VEH_HORN", 0x42, "B"),
        ("INPUT_QUICK_THROW_AIM", 0x47, "G"),
        ("INPUT_SPECIAL_ABILITY", 0x14, "Caps"),
        ("INPUT_VEH_CAR_AIM", 0x7d, "<RMB>"),
        ("INPUT_ATTACK", 0x7c, "<LMB>"),
        ("INPUT_VEH_PLANE_THROTTLE_DOWN", 0xa2, "Ctrl"),
        ("INPUT_VEH_FLY_THROTTLE_UP", 0xa0, "Shift"),
        ("PAD_DPAD_UP", 0x26, "<UP>"),
        ("PAD_DPAD_DOWN", 0x28, "<DOWN>"),
    ] {
        let row = rows.iter().find(|row| row.action == action).unwrap();
        assert_eq!(key_code(row.key), Some(vk), "{action}");
        assert_eq!(crate::prompts::cap_token_for_vk(vk), Some(label), "{action}");
    }
}

#[test]
fn camera_aliases_preserve_numpad_holds_and_are_opt_in() {
    let aliases = look_keys(TR_Q_KEY_BINDS);
    assert_eq!(aliases, [0x49, 0x4b, 0x4a, 0x4c]);
    assert_eq!(key_code("ı"), Some(aliases[0]));
    assert_eq!(stick_bit(0x49, &look_keys(DEFAULT_KEY_BINDS)), None);
    let bit = |key| 1u16 << stick_bit(key, &aliases).unwrap();
    for (key, direction) in [
        (0x49, (0.0, 1.0)), (0x4b, (0.0, -1.0)), (0x4a, (-1.0, 0.0)), (0x4c, (1.0, 0.0)),
    ] {
        assert_eq!(stick_axes(bit(key)), direction);
    }
    assert_eq!(stick_axes(bit(0x49) | bit(0x4b)), (0.0, 0.0));
    assert_eq!(stick_axes((bit(0x49) | bit(0x68)) & !bit(0x49)), (0.0, 1.0));
    assert_eq!(stick_axes((bit(0x62) | bit(0x65)) & !bit(0x62)), (0.0, -1.0));
}

#[test]
fn only_rudder_actions_share_walking_keys() {
    let moves = movement_keys(TR_Q_KEY_BINDS);
    assert_eq!(moves, MOVE_DEFAULTS);
    let rows = bindings(TR_Q_KEY_BINDS).unwrap();
    for vk in moves {
        let actions: Vec<u32> = rows.iter()
            .filter(|row| movement(row.action).is_none() && key_code(row.key) == Some(vk))
            .map(|row| {
                assert_eq!(row.qualifier, "@");
                joaat(row.action)
            })
            .collect();
        assert_eq!(movement_yaw(vk, &[(vk, actions)], &moves), matches!(vk, 0x41 | 0x44));
    }
    assert!(!movement_yaw(0x41, &[(0x41, vec![joaat("INPUT_ATTACK")])], &moves));
}

#[test]
fn flight_keys_leave_ground_controls_and_numpad_available() {
    let keys = look_keys(TR_Q_KEY_BINDS);
    for (key, axis, value) in [(0x49, 0x3011, -1.0), (0x4b, 0x3011, 1.0), (0x4a, 0x3010, -1.0), (0x4c, 0x3010, 1.0)] {
        assert_eq!(stick_bit(key, &keys).and_then(flight_stick), Some((axis, true, value)));
    }
    assert_eq!(stick_bit(0x68, &keys).and_then(flight_stick), None);
    let mut map = parse_native_keys(include_str!("../../../../config/native-keys.default.txt"));
    let before = map.clone();
    flight_bindings(&mut map, &[], MOVE_DEFAULTS);
    assert_eq!(map, before);
    let deep = [(0xa0, vec![joaat("INPUT_VEH_FLY_THROTTLE_UP")]), (0xa2, vec![joaat("INPUT_VEH_PLANE_THROTTLE_DOWN")])];
    flight_bindings(&mut map, &deep, MOVE_DEFAULTS);
    let bound = |key, name| map.iter().any(|(vk, play, _)| *vk == key && play.contains(&joaat(name)));
    assert!(bound(0x57, "INPUT_VEH_FLY_PITCH_DOWN_ONLY"));
    assert!(bound(0x57, "INPUT_VEH_CAR_ACCELERATE"));
    assert!(bound(0x53, "INPUT_VEH_PLANE_PITCH_DOWN_ONLY"));
    assert!(bound(0x53, "INPUT_VEH_CAR_BRAKE"));
}
