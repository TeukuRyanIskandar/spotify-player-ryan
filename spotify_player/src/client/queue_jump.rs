//! FORK-owned: the Queue shown on the current-playing page when playback has no Context,
//! and Queue Jumps to its rows.

use anyhow::Result;
use rspotify::model::{CurrentUserQueue, PlayableItem};

use crate::state::Track;

/// Title of the current-playing page while it shows the Queue.
pub const PAGE_TITLE: &str = "Current Playing (Queue)";

/// One upcoming Track in the Queue, as shown in the queue page's table.
#[derive(Debug, Clone)]
pub struct QueueRow {
    /// Position in Spotify's `queue` list, counting hidden items.
    pub queue_index: usize,
    pub track: Track,
}

/// Shown as its Track, so a search filters rows exactly as it filters the page's Tracks.
impl std::fmt::Display for QueueRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.track.fmt(f)
    }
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

/// The most skips a queue jump sends over the Web API; Spotify rate-limits rapid skips.
pub const MAX_WEB_API_SKIPS: usize = 20;

/// How many skips a queue jump to `row` takes: one per queue item up to and including it,
/// hidden items included.
pub fn skips_to(row: &QueueRow) -> usize {
    row.queue_index + 1
}

/// The skips for a queue jump to `row` over the Web API. Errors, with a message for the
/// user, when the jump needs more than [`MAX_WEB_API_SKIPS`].
pub fn web_api_skips(row: &QueueRow) -> Result<usize> {
    let skips = skips_to(row);
    if skips > MAX_WEB_API_SKIPS {
        anyhow::bail!(
            "Cannot jump {skips} songs ahead: queue jumps are limited to {MAX_WEB_API_SKIPS}"
        );
    }
    Ok(skips)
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

    #[test]
    fn jumping_to_the_first_row_skips_once() {
        let queue = queue(vec![track("a", Some("1111111111111111111111"))]);
        let rows = queue_rows(Some(&queue));

        assert_eq!(web_api_skips(&rows[0]).unwrap(), 1);
    }

    #[test]
    fn jumping_counts_the_hidden_items_before_the_row() {
        let queue = queue(vec![
            episode("podcast"),
            track("local", None),
            track("a", Some("1111111111111111111111")),
        ]);
        let rows = queue_rows(Some(&queue));

        assert_eq!(web_api_skips(&rows[0]).unwrap(), 3);
    }

    fn row_at(queue_index: usize) -> QueueRow {
        let mut items: Vec<_> = (0..queue_index).map(|_| episode("hidden")).collect();
        items.push(track("target", Some("1111111111111111111111")));
        let rows = queue_rows(Some(&queue(items)));
        assert_eq!(rows.len(), 1);
        rows.into_iter().next().unwrap()
    }

    #[test]
    fn web_api_jump_of_twenty_skips_is_allowed() {
        assert_eq!(web_api_skips(&row_at(19)).unwrap(), 20);
    }

    #[test]
    fn web_api_jump_of_twenty_one_skips_is_refused() {
        let err = web_api_skips(&row_at(20)).unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "Cannot jump 21 songs ahead: queue jumps are limited to 20"
        );
    }

    #[test]
    fn a_search_filtered_row_keeps_its_queue_index() {
        let queue = queue(vec![
            track("alpha", Some("1111111111111111111111")),
            episode("podcast"),
            track("beta", Some("2222222222222222222222")),
        ]);
        let rows = queue_rows(Some(&queue));

        let filtered = crate::utils::filtered_items_from_query("beta", &rows);

        assert_eq!(
            names(&filtered.into_iter().cloned().collect::<Vec<_>>()),
            vec![(2, "beta")]
        );
    }
}
