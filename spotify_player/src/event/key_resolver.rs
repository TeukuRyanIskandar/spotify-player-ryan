//! FORK-owned: pure key-sequence and count-prefix resolution for `handle_key_event`.

use crossterm::event::KeyCode;

use crate::{
    config::keymap::KeymapConfig,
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

/// The sequence to dispatch after `key` is pressed: the pending sequence extended by `key`,
/// or `key` alone when the extension is not a prefix of any keymap or action.
pub fn push_key(prev: &KeyInput, key: Key, keymap: &KeymapConfig) -> KeySequence {
    let mut sequence = prev.sequence.clone();
    sequence.keys.push(key);
    if keymap.has_matched_prefix(&sequence) {
        sequence
    } else {
        KeySequence { keys: vec![key] }
    }
}

/// The pending input after `attempted` (ending in `key`) was dispatched.
pub fn after_dispatch(
    prev: &KeyInput,
    key: Key,
    attempted: KeySequence,
    handled: bool,
) -> KeyInput {
    if handled {
        return KeyInput::default();
    }
    match key {
        // A digit never completes a pending sequence: it extends the count prefix instead.
        Key::None(KeyCode::Char(c)) if c.is_ascii_digit() => {
            let digit = c.to_digit(10).unwrap_or_default() as usize;
            KeyInput {
                sequence: KeySequence { keys: vec![] },
                count: match prev.count {
                    Some(count) => Some(count * 10 + digit),
                    // a leading `0` is not a count
                    None => (digit > 0).then_some(digit),
                },
            }
        }
        // the attempted sequence may be the prefix of a longer binding
        _ => KeyInput {
            sequence: attempted,
            count: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{after_dispatch, push_key, KeyInput};
    use crate::{
        command::Command,
        config::keymap::{Keymap, KeymapConfig},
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
        assert_eq!(push_key(&pending("g"), key("g"), &keymap()), seq("g g"));
    }

    #[test]
    fn key_that_breaks_every_prefix_starts_a_new_sequence() {
        assert_eq!(push_key(&pending("g"), key("j"), &keymap()), seq("j"));
    }

    #[test]
    fn unbound_key_is_dispatched_alone() {
        assert_eq!(
            push_key(&KeyInput::default(), key("x"), &keymap()),
            seq("x")
        );
    }

    /// Presses `k`; `handled` stands in for the dispatch result.
    fn press(input: &KeyInput, k: &str, handled: bool) -> KeyInput {
        let attempted = push_key(input, key(k), &keymap());
        after_dispatch(input, key(k), attempted, handled)
    }

    #[test]
    fn digits_accumulate_into_a_count_prefix() {
        let input = press(&KeyInput::default(), "1", false);
        let input = press(&input, "2", false);

        assert_eq!(input.count, Some(12));
        assert_eq!(push_key(&input, key("j"), &keymap()), seq("j"));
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
    fn digit_while_a_sequence_is_pending_drops_the_sequence_and_starts_a_count() {
        let input = press(&pending("g"), "1", false);

        assert_eq!(
            input,
            KeyInput {
                sequence: KeySequence { keys: vec![] },
                count: Some(1),
            }
        );
    }

    #[test]
    fn unhandled_non_digit_keeps_the_sequence_and_clears_the_count() {
        let input = KeyInput {
            sequence: KeySequence { keys: vec![] },
            count: Some(3),
        };

        assert_eq!(press(&input, "g", false), pending("g"));
    }
}
