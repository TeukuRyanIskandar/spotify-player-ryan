//! FORK-owned: the Queue shown on the current-playing page when playback has no Context.

use rspotify::model::{CurrentUserQueue, PlayableItem};

use crate::state::Track;

/// Title of the current-playing page while it shows the Queue.
pub const PAGE_TITLE: &str = "Current Playing (Queue)";

/// One upcoming Track in the Queue, as shown in the queue page's table.
#[derive(Debug, Clone)]
pub struct QueueRow {
    /// Position in Spotify's `queue` list, counting hidden items.
    #[allow(dead_code)] // read by tests only until queue jumps land
    pub queue_index: usize,
    pub track: Track,
}

/// The upcoming Tracks of `queue`, without the one playing now. Episodes and Tracks
/// without a Spotify ID are left out.
pub fn queue_rows(queue: Option<&CurrentUserQueue>) -> Vec<QueueRow> {
    let Some(queue) = queue else {
        return vec![];
    };
    queue
        .queue
        .iter()
        .enumerate()
        .filter_map(|(queue_index, item)| match item {
            PlayableItem::Track(track) => Some(QueueRow {
                queue_index,
                track: Track::try_from_full_track(track.clone())?,
            }),
            _ => None,
        })
        .collect()
}

/// The Tracks of [`queue_rows`], in the same order.
pub fn queue_tracks(queue: Option<&CurrentUserQueue>) -> Vec<Track> {
    queue_rows(queue).into_iter().map(|row| row.track).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_support::{episode, track};

    fn queue(items: Vec<rspotify::model::PlayableItem>) -> CurrentUserQueue {
        CurrentUserQueue {
            currently_playing: Some(track("now", Some("0000000000000000000000"))),
            queue: items,
        }
    }

    fn names(rows: &[QueueRow]) -> Vec<(usize, &str)> {
        rows.iter()
            .map(|row| (row.queue_index, row.track.name.as_str()))
            .collect()
    }

    #[test]
    fn not_loaded_queue_has_no_rows() {
        assert!(queue_rows(None).is_empty());
    }

    #[test]
    fn rows_are_the_upcoming_tracks_in_queue_order() {
        let queue = queue(vec![
            track("a", Some("1111111111111111111111")),
            track("b", Some("2222222222222222222222")),
        ]);

        assert_eq!(names(&queue_rows(Some(&queue))), vec![(0, "a"), (1, "b")]);
    }

    #[test]
    fn empty_queue_has_no_rows() {
        assert!(queue_rows(Some(&queue(vec![]))).is_empty());
    }

    #[test]
    fn episodes_and_local_tracks_are_hidden_but_keep_their_queue_index() {
        let queue = queue(vec![
            episode("podcast"),
            track("a", Some("1111111111111111111111")),
            track("local", None),
            track("b", Some("2222222222222222222222")),
        ]);

        assert_eq!(names(&queue_rows(Some(&queue))), vec![(1, "a"), (3, "b")]);
    }
}
