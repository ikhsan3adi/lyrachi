use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KeyScope {
    Global,
    Help,
    ContextMenu,
    SearchInput,
    SyncPicker,
}

impl KeyScope {
    pub const INTERCEPT_ORDER: [Self; 5] = [
        Self::SearchInput,
        Self::ContextMenu,
        Self::SyncPicker,
        Self::Help,
        Self::Global,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyAction {
    Quit,
    PlayPause,
    NextTrack,
    PreviousTrack,
    SeekBackward,
    SeekForward,
    Refetch,
    ToggleFullscreen,
    ToggleHeader,
    ToggleStatus,
    ToggleDisplayMode,
    ToggleWordHighlight,
    CycleAnnotations,
    PeekStatusBar,
    CycleStyle,
    OffsetBack,
    OffsetForward,
    OffsetReset,
    StageSpeedDown,
    StageSpeedUp,
    StageSpeedReset,
    StageTiltDown,
    StageTiltUp,
    StageSpawnHigher,
    StageSpawnLower,
    StageZoomOut,
    StageZoomIn,
    ScrollUp,
    ScrollDown,
    ToggleHelp,
    CloseModal,
    OpenContextMenu,
    MenuUp,
    MenuDown,
    MenuSelect,
    SearchSwitchField,
    SearchBackspace,
    SearchSubmit,
    OpenSyncPicker,
    SyncPickerUp,
    SyncPickerDown,
    SyncPickerConfirm,
    SyncPickerJump,
}

impl KeyAction {
    pub const ALL: &'static [Self] = &[
        Self::Quit,
        Self::PlayPause,
        Self::NextTrack,
        Self::PreviousTrack,
        Self::SeekBackward,
        Self::SeekForward,
        Self::Refetch,
        Self::ToggleFullscreen,
        Self::ToggleHeader,
        Self::ToggleStatus,
        Self::ToggleDisplayMode,
        Self::ToggleWordHighlight,
        Self::CycleAnnotations,
        Self::PeekStatusBar,
        Self::CycleStyle,
        Self::OffsetBack,
        Self::OffsetForward,
        Self::OffsetReset,
        Self::StageSpeedDown,
        Self::StageSpeedUp,
        Self::StageSpeedReset,
        Self::StageTiltDown,
        Self::StageTiltUp,
        Self::StageSpawnHigher,
        Self::StageSpawnLower,
        Self::StageZoomOut,
        Self::StageZoomIn,
        Self::ScrollUp,
        Self::ScrollDown,
        Self::ToggleHelp,
        Self::CloseModal,
        Self::OpenContextMenu,
        Self::MenuUp,
        Self::MenuDown,
        Self::MenuSelect,
        Self::SearchSwitchField,
        Self::SearchBackspace,
        Self::SearchSubmit,
        Self::OpenSyncPicker,
        Self::SyncPickerUp,
        Self::SyncPickerDown,
        Self::SyncPickerConfirm,
        Self::SyncPickerJump,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyTrigger {
    Char(char),
    ShiftChar(char),
    CtrlChar(char),
    Up,
    Down,
    Left,
    Right,
    Enter,
    Backspace,
    Esc,
    Tab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyBinding {
    pub scope: KeyScope,
    pub trigger: KeyTrigger,
    pub action: KeyAction,
    pub key_label: &'static str,
    pub description: &'static str,
}

pub const KEYBINDINGS: &[KeyBinding] = &[
    KeyBinding {
        scope: KeyScope::ContextMenu,
        trigger: KeyTrigger::Up,
        action: KeyAction::MenuUp,
        key_label: "Up",
        description: "Move selection up",
    },
    KeyBinding {
        scope: KeyScope::ContextMenu,
        trigger: KeyTrigger::Down,
        action: KeyAction::MenuDown,
        key_label: "Down",
        description: "Move selection down",
    },
    KeyBinding {
        scope: KeyScope::ContextMenu,
        trigger: KeyTrigger::Enter,
        action: KeyAction::MenuSelect,
        key_label: "Enter",
        description: "Select menu item",
    },
    KeyBinding {
        scope: KeyScope::ContextMenu,
        trigger: KeyTrigger::Esc,
        action: KeyAction::CloseModal,
        key_label: "Esc",
        description: "Close context menu",
    },
    KeyBinding {
        scope: KeyScope::ContextMenu,
        trigger: KeyTrigger::CtrlChar('c'),
        action: KeyAction::Quit,
        key_label: "Ctrl+C",
        description: "Quit",
    },
    KeyBinding {
        scope: KeyScope::SearchInput,
        trigger: KeyTrigger::Tab,
        action: KeyAction::SearchSwitchField,
        key_label: "Tab",
        description: "Switch search field",
    },
    KeyBinding {
        scope: KeyScope::SearchInput,
        trigger: KeyTrigger::Up,
        action: KeyAction::SearchSwitchField,
        key_label: "Up",
        description: "Switch search field",
    },
    KeyBinding {
        scope: KeyScope::SearchInput,
        trigger: KeyTrigger::Down,
        action: KeyAction::SearchSwitchField,
        key_label: "Down",
        description: "Switch search field",
    },
    KeyBinding {
        scope: KeyScope::SearchInput,
        trigger: KeyTrigger::Backspace,
        action: KeyAction::SearchBackspace,
        key_label: "Backspace",
        description: "Delete character",
    },
    KeyBinding {
        scope: KeyScope::SearchInput,
        trigger: KeyTrigger::Enter,
        action: KeyAction::SearchSubmit,
        key_label: "Enter",
        description: "Submit search",
    },
    KeyBinding {
        scope: KeyScope::SearchInput,
        trigger: KeyTrigger::Esc,
        action: KeyAction::CloseModal,
        key_label: "Esc",
        description: "Cancel search",
    },
    KeyBinding {
        scope: KeyScope::SearchInput,
        trigger: KeyTrigger::CtrlChar('c'),
        action: KeyAction::Quit,
        key_label: "Ctrl+C",
        description: "Quit",
    },
    KeyBinding {
        scope: KeyScope::Help,
        trigger: KeyTrigger::Esc,
        action: KeyAction::CloseModal,
        key_label: "Esc",
        description: "Close help overlay",
    },
    KeyBinding {
        scope: KeyScope::Help,
        trigger: KeyTrigger::Char('?'),
        action: KeyAction::CloseModal,
        key_label: "?",
        description: "Close help overlay",
    },
    KeyBinding {
        scope: KeyScope::Help,
        trigger: KeyTrigger::Up,
        action: KeyAction::ScrollUp,
        key_label: "Up",
        description: "Scroll help up",
    },
    KeyBinding {
        scope: KeyScope::Help,
        trigger: KeyTrigger::Down,
        action: KeyAction::ScrollDown,
        key_label: "Down",
        description: "Scroll help down",
    },
    KeyBinding {
        scope: KeyScope::Help,
        trigger: KeyTrigger::CtrlChar('c'),
        action: KeyAction::Quit,
        key_label: "Ctrl+C",
        description: "Quit",
    },
    KeyBinding {
        scope: KeyScope::SyncPicker,
        trigger: KeyTrigger::Up,
        action: KeyAction::SyncPickerUp,
        key_label: "Up",
        description: "Select the previous line",
    },
    KeyBinding {
        scope: KeyScope::SyncPicker,
        trigger: KeyTrigger::Down,
        action: KeyAction::SyncPickerDown,
        key_label: "Down",
        description: "Select the next line",
    },
    KeyBinding {
        scope: KeyScope::SyncPicker,
        trigger: KeyTrigger::Enter,
        action: KeyAction::SyncPickerConfirm,
        key_label: "Enter",
        description: "Sync the selected line",
    },
    KeyBinding {
        scope: KeyScope::SyncPicker,
        trigger: KeyTrigger::Char('g'),
        action: KeyAction::SyncPickerJump,
        key_label: "g",
        description: "Jump playback to the selected line",
    },
    KeyBinding {
        scope: KeyScope::SyncPicker,
        trigger: KeyTrigger::Esc,
        action: KeyAction::CloseModal,
        key_label: "Esc",
        description: "Cancel tap-to-sync",
    },
    KeyBinding {
        scope: KeyScope::SyncPicker,
        trigger: KeyTrigger::CtrlChar('c'),
        action: KeyAction::Quit,
        key_label: "Ctrl+C",
        description: "Quit",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('?'),
        action: KeyAction::ToggleHelp,
        key_label: "?",
        description: "Toggle help overlay",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char(' '),
        action: KeyAction::PlayPause,
        key_label: "Space",
        description: "Play/pause",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('n'),
        action: KeyAction::NextTrack,
        key_label: "n",
        description: "Next track",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('p'),
        action: KeyAction::PreviousTrack,
        key_label: "p",
        description: "Previous track",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Left,
        action: KeyAction::SeekBackward,
        key_label: "Left",
        description: "Seek back 5 s",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Right,
        action: KeyAction::SeekForward,
        key_label: "Right",
        description: "Seek forward 5 s",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('r'),
        action: KeyAction::Refetch,
        key_label: "r",
        description: "Refetch lyrics",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('o'),
        action: KeyAction::OpenSyncPicker,
        key_label: "o",
        description: "Line list: sync or jump",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('f'),
        action: KeyAction::ToggleFullscreen,
        key_label: "f",
        description: "Toggle fullscreen",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('t'),
        action: KeyAction::ToggleHeader,
        key_label: "t",
        description: "Toggle title bar",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('s'),
        action: KeyAction::ToggleStatus,
        key_label: "s",
        description: "Toggle status bar",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('m'),
        action: KeyAction::ToggleDisplayMode,
        key_label: "m",
        description: "Cycle mode: normal/block/kinetic/cylinder/canvas3d",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('w'),
        action: KeyAction::ToggleWordHighlight,
        key_label: "w",
        description: "Toggle word highlight",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('a'),
        action: KeyAction::CycleAnnotations,
        key_label: "a",
        description: "Cycle translation/romanization",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Tab,
        action: KeyAction::PeekStatusBar,
        key_label: "Tab",
        description: "Peek at hidden status bar",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::ShiftChar('s'),
        action: KeyAction::CycleStyle,
        key_label: "S",
        description: "Cycle style preset",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('['),
        action: KeyAction::OffsetBack,
        key_label: "[",
        description: "Shift timing -100 ms",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char(']'),
        action: KeyAction::OffsetForward,
        key_label: "]",
        description: "Shift timing +100 ms",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('\\'),
        action: KeyAction::OffsetReset,
        key_label: "\\",
        description: "Reset timing offset",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('-'),
        action: KeyAction::StageSpeedDown,
        key_label: "-",
        description: "Stage speed -10%",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('='),
        action: KeyAction::StageSpeedUp,
        key_label: "=",
        description: "Stage speed +10%",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('+'),
        action: KeyAction::StageSpeedUp,
        key_label: "+",
        description: "Stage speed +10%",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('0'),
        action: KeyAction::StageSpeedReset,
        key_label: "0",
        description: "Reset stage speed",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('{'),
        action: KeyAction::StageTiltDown,
        key_label: "{",
        description: "Crawl tilt -5°",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('}'),
        action: KeyAction::StageTiltUp,
        key_label: "}",
        description: "Crawl tilt +5°",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char(','),
        action: KeyAction::StageSpawnHigher,
        key_label: ",",
        description: "Spawn height -2%",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('.'),
        action: KeyAction::StageSpawnLower,
        key_label: ".",
        description: "Spawn height +2%",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('<'),
        action: KeyAction::StageZoomOut,
        key_label: "<",
        description: "Text zoom -10%",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('>'),
        action: KeyAction::StageZoomIn,
        key_label: ">",
        description: "Text zoom +10%",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Up,
        action: KeyAction::ScrollUp,
        key_label: "Up",
        description: "Scroll up (unsynced)",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Down,
        action: KeyAction::ScrollDown,
        key_label: "Down",
        description: "Scroll down (unsynced)",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('c'),
        action: KeyAction::OpenContextMenu,
        key_label: "c",
        description: "Open context menu",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Enter,
        action: KeyAction::OpenContextMenu,
        key_label: "Enter",
        description: "Open context menu",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::Char('q'),
        action: KeyAction::Quit,
        key_label: "q",
        description: "Quit",
    },
    KeyBinding {
        scope: KeyScope::Global,
        trigger: KeyTrigger::CtrlChar('c'),
        action: KeyAction::Quit,
        key_label: "Ctrl+C",
        description: "Quit",
    },
];

pub fn normalize_key_event(key: KeyEvent) -> Option<KeyTrigger> {
    if key.kind != KeyEventKind::Press {
        return None;
    }

    let modifiers = key.modifiers;
    let has_ctrl = modifiers.contains(KeyModifiers::CONTROL);
    let has_alt = modifiers.contains(KeyModifiers::ALT);
    let has_shift = modifiers.contains(KeyModifiers::SHIFT);

    if has_alt {
        return None;
    }

    match key.code {
        KeyCode::Up if !has_ctrl && !has_alt && !has_shift => Some(KeyTrigger::Up),
        KeyCode::Down if !has_ctrl && !has_alt && !has_shift => Some(KeyTrigger::Down),
        KeyCode::Left if !has_ctrl && !has_alt && !has_shift => Some(KeyTrigger::Left),
        KeyCode::Right if !has_ctrl && !has_alt && !has_shift => Some(KeyTrigger::Right),
        KeyCode::Enter if !has_ctrl && !has_alt && !has_shift => Some(KeyTrigger::Enter),
        KeyCode::Backspace if !has_ctrl && !has_alt && !has_shift => Some(KeyTrigger::Backspace),
        KeyCode::Esc if !has_ctrl && !has_alt && !has_shift => Some(KeyTrigger::Esc),
        KeyCode::Tab if !has_ctrl && !has_alt && !has_shift => Some(KeyTrigger::Tab),
        KeyCode::Char(ch) if has_ctrl => Some(KeyTrigger::CtrlChar(ch.to_ascii_lowercase())),
        KeyCode::Char('?') if !has_ctrl => Some(KeyTrigger::Char('?')),
        KeyCode::Char(ch) if ch.is_ascii_uppercase() => {
            Some(KeyTrigger::ShiftChar(ch.to_ascii_lowercase()))
        }
        KeyCode::Char(ch) if has_shift && ch.is_ascii_alphabetic() => {
            Some(KeyTrigger::ShiftChar(ch.to_ascii_lowercase()))
        }
        KeyCode::Char(ch) if !has_shift => Some(KeyTrigger::Char(ch)),
        _ => None,
    }
}

pub fn search_input_char(key: KeyEvent) -> Option<char> {
    if key.kind != KeyEventKind::Press {
        return None;
    }
    let modifiers = key.modifiers;
    if modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        return None;
    }
    match key.code {
        KeyCode::Char(ch) if !ch.is_control() => Some(ch),
        _ => None,
    }
}

pub fn resolve_key(active_scope: KeyScope, key: KeyEvent) -> Option<KeyAction> {
    let trigger = normalize_key_event(key)?;
    KEYBINDINGS
        .iter()
        .find(|binding| binding.scope == active_scope && binding.trigger == trigger)
        .map(|binding| binding.action)
}

pub fn global_help_rows() -> Vec<(String, &'static str)> {
    global_help_sections()
        .into_iter()
        .flat_map(|section| section.rows)
        .collect()
}

pub struct HelpSection {
    pub title: Option<&'static str>,
    pub modes: &'static [crate::ui::DisplayMode],
    pub rows: Vec<(String, &'static str)>,
}

fn help_section_of(action: KeyAction) -> Option<(&'static str, &'static [crate::ui::DisplayMode])> {
    use crate::ui::DisplayMode;
    const STAGE: &[DisplayMode] = &[DisplayMode::Cylinder, DisplayMode::Canvas3D];
    const CANVAS3D: &[DisplayMode] = &[DisplayMode::Canvas3D];
    match action {
        KeyAction::StageSpeedDown | KeyAction::StageSpeedUp | KeyAction::StageSpeedReset => {
            Some(("Cylinder / Canvas3D", STAGE))
        }
        KeyAction::StageTiltDown
        | KeyAction::StageTiltUp
        | KeyAction::StageSpawnHigher
        | KeyAction::StageSpawnLower
        | KeyAction::StageZoomOut
        | KeyAction::StageZoomIn => Some(("Canvas3D", CANVAS3D)),
        _ => None,
    }
}

type SectionRows = Vec<(KeyAction, Vec<&'static str>, &'static str)>;

pub fn global_help_sections() -> Vec<HelpSection> {
    let mut sections: Vec<(
        Option<&'static str>,
        &'static [crate::ui::DisplayMode],
        SectionRows,
    )> = vec![(None, &[], Vec::new())];
    for binding in KEYBINDINGS
        .iter()
        .filter(|binding| binding.scope == KeyScope::Global)
    {
        let section = help_section_of(binding.action);
        let section_title = section.map(|(title, _)| title);
        let target = match sections
            .iter_mut()
            .find(|(title, _, _)| *title == section_title)
        {
            Some((_, _, rows)) => rows,
            None => {
                let (title, modes) = section.expect("unmatched sections always carry a title");
                sections.push((Some(title), modes, Vec::new()));
                let (_, _, rows) = sections.last_mut().unwrap();
                rows
            }
        };
        if let Some((_, labels, _)) = target
            .iter_mut()
            .find(|(existing_action, _, _)| *existing_action == binding.action)
        {
            labels.push(binding.key_label);
        } else {
            target.push((binding.action, vec![binding.key_label], binding.description));
        }
    }

    sections
        .into_iter()
        .map(|(title, modes, rows)| HelpSection {
            title,
            modes,
            rows: rows
                .into_iter()
                .map(|(_, labels, description)| (labels.join(", "), description))
                .collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::ui::DisplayMode;

    #[test]
    fn global_help_sections_group_mode_keys() {
        let sections = global_help_sections();
        assert_eq!(sections[0].title, None);
        assert!(sections[0].modes.is_empty());
        assert!(!sections[0].rows.is_empty());

        let stage = sections
            .iter()
            .find(|section| section.title == Some("Cylinder / Canvas3D"))
            .expect("stage speed section");
        assert_eq!(
            stage.modes,
            &[DisplayMode::Cylinder, DisplayMode::Canvas3D][..]
        );
        assert!(
            stage
                .rows
                .iter()
                .any(|(_, description)| *description == "Stage speed -10%")
        );

        let canvas3d = sections
            .iter()
            .find(|section| section.title == Some("Canvas3D"))
            .expect("canvas3d section");
        assert_eq!(canvas3d.modes, &[DisplayMode::Canvas3D][..]);
        assert!(
            canvas3d
                .rows
                .iter()
                .any(|(_, description)| description.contains("Crawl tilt"))
        );
    }

    #[test]
    fn keybindings_have_no_duplicate_triggers_per_scope() {
        let mut seen = HashSet::new();
        for binding in KEYBINDINGS {
            assert!(
                seen.insert((binding.scope, binding.trigger)),
                "duplicate keybinding trigger {:?} in scope {:?}",
                binding.trigger,
                binding.scope
            );
        }
    }

    #[test]
    fn keybindings_cover_every_key_action() {
        for action in KeyAction::ALL {
            assert!(
                KEYBINDINGS.iter().any(|binding| binding.action == *action),
                "KeyAction::{action:?} is missing from KEYBINDINGS"
            );
        }
    }

    #[test]
    fn normalizes_shift_s_and_question_mark_consistently() {
        let shift_upper =
            normalize_key_event(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::NONE));
        let shift_mod = normalize_key_event(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::SHIFT));
        assert_eq!(shift_upper, Some(KeyTrigger::ShiftChar('s')));
        assert_eq!(shift_upper, shift_mod);

        let q_plain = normalize_key_event(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        let q_shift = normalize_key_event(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::SHIFT));
        assert_eq!(q_plain, Some(KeyTrigger::Char('?')));
        assert_eq!(q_plain, q_shift);

        assert_eq!(
            resolve_key(
                KeyScope::Global,
                KeyEvent::new(KeyCode::Char('?'), KeyModifiers::SHIFT)
            ),
            Some(KeyAction::ToggleHelp)
        );

        let tab_key = normalize_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(tab_key, Some(KeyTrigger::Tab));
        let tab_ctrl = normalize_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::CONTROL));
        assert_eq!(tab_ctrl, None);
    }

    #[test]
    fn help_scope_blocks_global_hotkeys() {
        assert!(KeyScope::INTERCEPT_ORDER.starts_with(&[
            KeyScope::SearchInput,
            KeyScope::ContextMenu,
            KeyScope::SyncPicker,
            KeyScope::Help,
            KeyScope::Global,
        ]));

        assert_eq!(
            resolve_key(
                KeyScope::Help,
                KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE)
            ),
            Some(KeyAction::CloseModal)
        );
        assert_eq!(
            resolve_key(
                KeyScope::Help,
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
            ),
            Some(KeyAction::CloseModal)
        );
        assert_eq!(
            resolve_key(
                KeyScope::Help,
                KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)
            ),
            None
        );
        assert_eq!(
            resolve_key(
                KeyScope::Help,
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
            ),
            Some(KeyAction::Quit)
        );
    }

    #[test]
    fn context_menu_and_search_input_block_global_hotkeys() {
        assert_eq!(
            resolve_key(
                KeyScope::Global,
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)
            ),
            Some(KeyAction::OpenContextMenu)
        );
        assert_eq!(
            resolve_key(
                KeyScope::Global,
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
            ),
            Some(KeyAction::OpenContextMenu)
        );

        for forbidden in ['q', 'r', 's', 'm', 'w', '?', 'c', 'S', '[', ']', '\\'] {
            let mods = if forbidden.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            let ev = KeyEvent::new(KeyCode::Char(forbidden), mods);
            assert_eq!(resolve_key(KeyScope::ContextMenu, ev), None);
            assert_eq!(resolve_key(KeyScope::SearchInput, ev), None);
        }

        let input = "qrs mw?cS[]\\";
        let mut collected = String::new();
        for ch in input.chars() {
            let mods = if ch.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            let ev = KeyEvent::new(KeyCode::Char(ch), mods);
            assert_eq!(resolve_key(KeyScope::SearchInput, ev), None);
            if let Some(captured) = search_input_char(ev) {
                collected.push(captured);
            }
        }
        assert_eq!(collected, input);
        assert_eq!(
            search_input_char(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            None
        );
        assert_eq!(
            resolve_key(
                KeyScope::SearchInput,
                KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)
            ),
            Some(KeyAction::SearchSwitchField)
        );
        assert_eq!(
            resolve_key(
                KeyScope::SearchInput,
                KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)
            ),
            Some(KeyAction::SearchSwitchField)
        );
        assert_eq!(
            resolve_key(
                KeyScope::SearchInput,
                KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)
            ),
            Some(KeyAction::SearchSwitchField)
        );
    }
}
