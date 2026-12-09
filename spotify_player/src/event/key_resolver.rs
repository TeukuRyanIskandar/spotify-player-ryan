//! FORK-owned: pure key-sequence and count-prefix resolution for `handle_key_event`.

use crossterm::event::KeyCode;

use crate::{
    config::KeymapConfig,
    key::{Key, KeySequence},
};

/// Keys typed so far that may still complete a binding, plus any pending count prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyInput {
    pub sequence: KeySequence,
    pub count: Option<usize>,
}

impl Default for KeyInput {
    fn default() -> Self {
        Self {
            sequence: KeySequence { keys: vec![] },
            count: None,
        }
    }
}

/// A key press awaiting dispatch: the sequence to dispatch and the count prefix to apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub attempted: KeySequence,
    pub count: Option<usize>,
    key: Key,
}

/// Extends `prev` with `key`, falling back to `key` alone when the extension is not a prefix
/// of any keymap or action.
pub fn push_key(prev: &KeyInput, key: Key, keymap: &KeymapConfig) -> Pending {
    let mut attempted = prev.sequence.clone();
    attempted.keys.push(key);
    if !keymap.has_matched_prefix(&attempted) {
        attempted = KeySequence { keys: vec![key] };
    }
    Pending {
        attempted,
        count: prev.count,
        key,
    }
}

impl Pending {
    /// The pending input after dispatching `self.attempted`.
    ///
    /// Invariant: `count` is the pre-dispatch count prefix. Handlers only read
    /// `ui.count_prefix`/`ui.input_key_sequence`, so dispatch cannot change it.
    pub fn resolve(self, handled: bool) -> KeyInput {
        if handled {
            return KeyInput::default();
        }
        match self.key {
            // An unhandled digit extends the count prefix and drops the pending sequence.
            Key::None(KeyCode::Char(c)) if c.is_ascii_digit() => {
                let digit = c.to_digit(10).unwrap_or_default() as usize;
                KeyInput {
                    sequence: KeySequence { keys: vec![] },
                    count: match self.count {
                        Some(count) => Some(count * 10 + digit),
                        // a leading `0` is not a count
                        None => (digit > 0).then_some(digit),
                    },
                }
            }
            // the attempted sequence may be the prefix of a longer binding
            _ => KeyInput {
                sequence: self.attempted,
                count: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{push_key, KeyInput};
    use crate::{
        command::Command,
        config::{Keymap, KeymapConfig},
        key::{Key, KeySequence},
    };

    fn keymap() -> KeymapConfig {
        let bind = |keys: &str, command| Keymap {
            key_sequence: keys.into(),
            command,
        };
        KeymapConfig {
            keymaps: vec![
                bind("g g", Command::SelectFirstOrScrollToTop),
                bind("g a", Command::BrowseUserPlaylists),
                bind("j", Command::SelectNextOrScrollDown),
                bind("g 1", Command::BrowseUserFollowedArtists),
            ],
            actions: vec![],
        }
    }

    fn key(s: &str) -> Key {
        s.into()
    }

    fn seq(s: &str) -> KeySequence {
        s.into()
    }

    fn pending(keys: &str) -> KeyInput {
        KeyInput {
            sequence: seq(keys),
            count: None,
        }
    }

    #[test]
    fn second_key_of_a_binding_extends_the_pending_sequence() {
        assert_eq!(
            push_key(&pending("g"), key("g"), &keymap()).attempted,
            seq("g g")
        );
    }

    #[test]
    fn key_that_breaks_every_prefix_starts_a_new_sequence() {
        assert_eq!(
            push_key(&pending("g"), key("j"), &keymap()).attempted,
            seq("j")
        );
    }

    #[test]
    fn unbound_key_is_dispatched_alone() {
        assert_eq!(
            push_key(&KeyInput::default(), key("x"), &keymap()).attempted,
            seq("x")
        );
    }

    /// Presses `k`; `handled` stands in for the dispatch result.
    fn press(input: &KeyInput, k: &str, handled: bool) -> KeyInput {
        push_key(input, key(k), &keymap()).resolve(handled)
    }

    #[test]
    fn digits_accumulate_into_a_count_carried_to_the_next_dispatch() {
        let input = press(&KeyInput::default(), "1", false);
        let input = press(&input, "2", false);
        let pending = push_key(&input, key("j"), &keymap());

        assert_eq!(pending.attempted, seq("j"));
        assert_eq!(pending.count, Some(12));
    }

    #[test]
    fn digit_completing_a_binding_dispatches_it_instead_of_starting_a_count() {
        assert_eq!(
            push_key(&pending("g"), key("1"), &keymap()).attempted,
            seq("g 1")
        );
        assert_eq!(press(&pending("g"), "1", true), KeyInput::default());
    }

    #[test]
    fn leading_zero_is_not_a_count() {
        assert_eq!(press(&KeyInput::default(), "0", false), KeyInput::default());
    }

    #[test]
    fn zero_after_a_digit_extends_the_count() {
        let input = press(&KeyInput::default(), "1", false);

        assert_eq!(press(&input, "0", false).count, Some(10));
    }

    #[test]
    fn handled_command_clears_sequence_and_count() {
        let input = KeyInput {
            sequence: seq("g"),
            count: Some(3),
        };

        assert_eq!(press(&input, "g", true), KeyInput::default());
    }

    #[test]
    fn unbound_digit_while_a_sequence_is_pending_drops_the_sequence_and_starts_a_count() {
        let input = press(&pending("g"), "2", false);

        assert_eq!(
            input,
            KeyInput {
                count: Some(2),
                ..Default::default()
            }
        );
    }

    #[test]
    fn unhandled_non_digit_keeps_the_sequence_and_clears_the_count() {
        let input = KeyInput {
            count: Some(3),
            ..Default::default()
        };

        assert_eq!(press(&input, "g", false), pending("g"));
    }
}
