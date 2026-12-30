//! Text protocol of the WebNowPlaying extension, communication revision 3.

use crate::core::clock::PlaybackStatus;

/// The extension stays silent until it knows which revision to speak.
pub const GREETING: &str = concat!(
    "ADAPTER_VERSION ",
    env!("CARGO_PKG_VERSION"),
    ";WNPLIB_REVISION 3"
);

const FIELD_COUNT: usize = 26;

/// Sent in place of a text that became empty; an empty field means unchanged.
const CLEARED: &str = "\u{1}";

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Player(Box<Update>),
    Removed(u64),
    CommandResult { event_id: u64, succeeded: bool },
}

/// Changed fields of one player; `None` means unchanged.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Update {
    pub id: u64,
    pub name: Option<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub playback: Option<PlaybackStatus>,
    pub position_secs: Option<u64>,
    /// Zero means unknown.
    pub duration_secs: Option<u64>,
    pub volume: Option<u64>,
    pub can_set_state: Option<bool>,
    pub can_skip_previous: Option<bool>,
    pub can_skip_next: Option<bool>,
    pub can_set_position: Option<bool>,
    pub updated_at: Option<u64>,
    pub active_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    SetPlaying(bool),
    Previous,
    Next,
    SetPosition { secs: u64 },
}

impl Command {
    pub fn encode(self, player: u64, event_id: u64) -> String {
        let action = match self {
            Self::SetPlaying(true) => "0 0".to_string(),
            Self::SetPlaying(false) => "0 1".to_string(),
            Self::Previous => "1".to_string(),
            Self::Next => "2".to_string(),
            Self::SetPosition { secs } => format!("3 {secs}"),
        };
        format!("{player} {event_id} {action}")
    }
}

/// Returns `None` for messages Lyrachi has no use for and for malformed ones.
pub fn parse(message: &str) -> Option<Message> {
    let (kind, rest) = message.split_once(' ')?;
    match kind {
        "0" | "1" => {
            let (id, fields) = rest.split_once(' ')?;
            parse_update(id.parse().ok()?, fields).map(|update| Message::Player(Box::new(update)))
        }
        "2" => Some(Message::Removed(rest.trim().parse().ok()?)),
        "3" => {
            let (event_id, result) = rest.split_once(' ')?;
            Some(Message::CommandResult {
                event_id: event_id.parse().ok()?,
                succeeded: result.trim() == "1",
            })
        }
        _ => None,
    }
}

fn parse_update(id: u64, fields: &str) -> Option<Update> {
    let fields = split_fields(fields);
    if fields.len() < FIELD_COUNT {
        return None;
    }
    let text = |index: usize| match fields[index].as_str() {
        "" => None,
        CLEARED => Some(String::new()),
        value => Some(value.to_string()),
    };
    let number = |index: usize| (!fields[index].is_empty()).then(|| whole_number(&fields[index]));
    let flag = |index: usize| (!fields[index].is_empty()).then(|| fields[index] == "1");

    Some(Update {
        id,
        name: text(1),
        title: text(2),
        artist: text(3),
        album: text(4),
        playback: match fields[6].as_str() {
            "0" => Some(PlaybackStatus::Playing),
            "1" => Some(PlaybackStatus::Paused),
            "2" => Some(PlaybackStatus::Stopped),
            _ => None,
        },
        position_secs: number(7),
        duration_secs: number(8),
        volume: number(9),
        can_set_state: flag(15),
        can_skip_previous: flag(16),
        can_skip_next: flag(17),
        can_set_position: flag(18),
        updated_at: number(24),
        active_at: number(25),
    })
}

fn split_fields(text: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if chars.peek() == Some(&'|') => {
                chars.next();
                fields.last_mut().expect("never empty").push('|');
            }
            '|' => fields.push(String::new()),
            _ => fields.last_mut().expect("never empty").push(ch),
        }
    }
    fields
}

/// Live streams report `Infinity` as their duration, which becomes zero.
fn whole_number(text: &str) -> u64 {
    text.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map_or(0, |value| value.round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDED: &str = "0 4506192962419 4506192962419|Navidrome|Yellow|Coldplay|Parachutes|http://localhost:8099/cover0.png|1|0|120|100|0|1|0|1|7|1|1|1|1|1|1|1|1|1798616835304|1798616835305|1798616835305|";

    fn update(message: &str) -> Update {
        match parse(message) {
            Some(Message::Player(update)) => *update,
            other => panic!("expected a player, got {other:?}"),
        }
    }

    #[test]
    fn greets_with_revision_3() {
        assert!(GREETING.starts_with("ADAPTER_VERSION "));
        assert!(GREETING.ends_with(";WNPLIB_REVISION 3"));
    }

    #[test]
    fn reads_a_recorded_player() {
        assert_eq!(
            update(ADDED),
            Update {
                id: 4_506_192_962_419,
                name: Some("Navidrome".to_string()),
                title: Some("Yellow".to_string()),
                artist: Some("Coldplay".to_string()),
                album: Some("Parachutes".to_string()),
                playback: Some(PlaybackStatus::Paused),
                position_secs: Some(0),
                duration_secs: Some(120),
                volume: Some(100),
                can_set_state: Some(true),
                can_skip_previous: Some(true),
                can_skip_next: Some(true),
                can_set_position: Some(true),
                updated_at: Some(1_798_616_835_305),
                active_at: Some(1_798_616_835_305),
            }
        );
    }

    #[test]
    fn reads_recorded_changes() {
        assert_eq!(
            update("1 4506192962419 |||||||13|||||||||||||||||1798616848298||"),
            Update {
                id: 4_506_192_962_419,
                position_secs: Some(13),
                updated_at: Some(1_798_616_848_298),
                ..Update::default()
            }
        );
        let song = update(
            "1 4506192962419 ||A\\|B \\ Song|Some, Artist|\u{1}|http://localhost:8099/cover1.png||0|130||||||||||||||||1798616856799|1798616856799|",
        );
        assert_eq!(song.title.as_deref(), Some("A|B \\ Song"));
        assert_eq!(song.artist.as_deref(), Some("Some, Artist"));
        assert_eq!(song.album.as_deref(), Some(""));
        assert_eq!(song.playback, None);
        assert_eq!(song.duration_secs, Some(130));
    }

    #[test]
    fn reads_removals_and_results() {
        assert_eq!(
            parse("2 4506192962419"),
            Some(Message::Removed(4_506_192_962_419))
        );
        for (message, succeeded) in [("3 7 1", true), ("3 7 2", false)] {
            assert_eq!(
                parse(message),
                Some(Message::CommandResult {
                    event_id: 7,
                    succeeded
                })
            );
        }
    }

    #[test]
    fn writes_commands_the_extension_answered() {
        for (command, expected) in [
            (Command::SetPlaying(false), "12 7 0 1"),
            (Command::SetPlaying(true), "12 7 0 0"),
            (Command::Previous, "12 7 1"),
            (Command::Next, "12 7 2"),
            (Command::SetPosition { secs: 61 }, "12 7 3 61"),
        ] {
            assert_eq!(command.encode(12, 7), expected);
        }
    }

    #[test]
    fn endless_streams_have_no_duration() {
        let message = ADDED.replace("|120|100|", "|Infinity|100|");
        assert_eq!(update(&message).duration_secs, Some(0));
    }

    #[test]
    fn ignores_everything_else() {
        for message in [
            "",
            "4 1",
            "0",
            "0 12",
            "0 twelve |",
            "1 12 a|b|c|",
            "3 7",
            "TITLE:Yellow",
            r#"{"title":"Yellow"}"#,
        ] {
            assert_eq!(parse(message), None, "{message:?}");
        }
    }
}
