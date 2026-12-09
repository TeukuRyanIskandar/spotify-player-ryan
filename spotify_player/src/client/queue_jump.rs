//! FORK-owned: the Queue shown on the current-playing page when playback has no Context,
//! and Queue Jumps to its rows.

use rspotify::model::{CurrentUserQueue, PlayableItem, TrackId};

use super::PlayerRequest;
use crate::state::{ContextPageType, PageState, PlayerState, SharedState, Track};

/// Title of the current-playing page while it shows the Queue.
pub const PAGE_TITLE: &str = "Current Playing (Queue)";

/// Whether `page` is the current-playing page showing the Queue because playback has no
/// Context. Other pages without an id (e.g. a browse page not yet loaded) don't qualify.
pub fn shows_queue(page: &PageState, player: &PlayerState) -> bool {
    // A current-playing page whose id isn't filled in yet, while a Context plays, is about to
    // become that Context's page.
    matches!(
        page,
        PageState::Context {
            id: None,
            context_page_type: ContextPageType::CurrentPlaying,
            state: Some(_),
        }
    ) && player.playing_context_id().is_none()
}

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

/// How a queue jump sends its skips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipRoute {
    /// On this instance's integrated player, without Web API calls.
    Local,
    WebApi,
}

/// The route for a queue jump on the device `playback_device_id`, given the id of this
/// instance's integrated device (`None` without a running integrated player).
pub fn skip_route(
    playback_device_id: Option<&str>,
    integrated_device_id: Option<&str>,
) -> SkipRoute {
    match (playback_device_id, integrated_device_id) {
        (Some(playback), Some(integrated)) if playback == integrated => SkipRoute::Local,
        _ => SkipRoute::WebApi,
    }
}

/// The most skips a queue jump sends over the Web API; Spotify rate-limits rapid skips.
pub const MAX_WEB_API_SKIPS: usize = 20;

/// How many skips a queue jump to `row` takes: one per queue item up to and including it,
/// hidden items included.
pub fn skips_to(row: &QueueRow) -> usize {
    row.queue_index + 1
}

/// A queue jump refused for needing more than [`MAX_WEB_API_SKIPS`] over the Web API.
#[derive(Debug)]
pub struct JumpRefused {
    skips: usize,
}

impl std::fmt::Display for JumpRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Cannot jump {} songs ahead: queue jumps over the Web API are limited to {MAX_WEB_API_SKIPS}",
            self.skips
        )
    }
}

impl std::error::Error for JumpRefused {}

/// Errors when a queue jump of `skips` is too long for `route`.
pub fn check_skip_limit(route: SkipRoute, skips: usize) -> Result<(), JumpRefused> {
    if route == SkipRoute::WebApi && skips > MAX_WEB_API_SKIPS {
        return Err(JumpRefused { skips });
    }
    Ok(())
}

/// What a queue jump to a row should do.
#[derive(Debug)]
pub enum JumpPlan {
    /// Send this request.
    Jump(PlayerRequest),
    /// The Queue was fetched for another song than the one playing now, so its skip counts
    /// are wrong: re-fetch it instead of jumping.
    StaleQueue,
}

/// Plans a queue jump to `row` of `queue` while `playing` plays.
pub fn plan_jump(
    queue: &CurrentUserQueue,
    playing: Option<&PlayableItem>,
    row: &QueueRow,
) -> JumpPlan {
    let queue_is_current = match (queue.currently_playing.as_ref(), playing) {
        (Some(queued), Some(playing)) => same_item(queued, playing),
        _ => false,
    };
    if !queue_is_current {
        return JumpPlan::StaleQueue;
    }
    JumpPlan::Jump(PlayerRequest::SkipForward {
        skips: skips_to(row),
        target: row.track.id.clone(),
    })
}

fn same_item(a: &PlayableItem, b: &PlayableItem) -> bool {
    match (a, b) {
        // Local files have no id.
        (PlayableItem::Track(a), PlayableItem::Track(b)) if a.id.is_none() && b.id.is_none() => {
            a.name == b.name && a.duration == b.duration
        }
        _ => a.id().is_some() && a.id() == b.id(),
    }
}

/// Whether a queue jump to `target` landed, given what plays after it.
pub fn landed_on(target: &TrackId, playing: Option<&PlayableItem>) -> bool {
    matches!(playing, Some(PlayableItem::Track(track)) if track.id.as_ref() == Some(target))
}

/// Logs a warning if, once playback has refreshed, a queue jump to `target` didn't land on it
/// (Spotify may drop, merge or rate-limit rapid skips).
pub fn check_landing(state: &SharedState, target: TrackId<'static>) {
    // After the refreshes `AppClient::update_playback_non_blocking` makes 1s and 3s after a
    // player request.
    const DELAY: std::time::Duration = std::time::Duration::from_secs(5);

    let state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(DELAY).await;
        let player = state.player.read();
        let playing = player.currently_playing();
        if !landed_on(&target, playing) {
            let playing = match playing {
                Some(PlayableItem::Track(track)) => track.name.as_str(),
                Some(PlayableItem::Episode(episode)) => episode.name.as_str(),
                _ => "nothing",
            };
            tracing::warn!("Queue jump to {target} landed on {playing} instead");
        }
    });
}

/// The Tracks of [`queue_rows`], in the same order.
pub fn queue_tracks(queue: Option<&CurrentUserQueue>) -> Vec<Track> {
    queue_rows(queue).into_iter().map(|row| row.track).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        test_support::{episode, playback_context, track},
        AlbumId, ContextId, ContextPageType, ContextPageUIState, PageState, PlayerState,
    };

    const ALBUM_ID: &str = "4aawyAB9vmqN3uQ7FjRGTy";

    fn context_page(
        context_page_type: ContextPageType,
        state: Option<ContextPageUIState>,
    ) -> PageState {
        PageState::Context {
            id: None,
            context_page_type,
            state,
        }
    }

    fn player_in_album() -> PlayerState {
        let mut playback = playback_context(true, None, Some(track("now", Some(NOW_ID))));
        playback.context = Some(rspotify::model::Context {
            uri: format!("spotify:album:{ALBUM_ID}"),
            href: String::new(),
            external_urls: std::collections::HashMap::new(),
            _type: rspotify::model::Type::Album,
        });
        let mut player = PlayerState::default();
        player.resync_remote_playback(Some(playback));
        player
    }

    #[test]
    fn current_playing_page_without_a_context_shows_the_queue() {
        let page = context_page(
            ContextPageType::CurrentPlaying,
            Some(ContextPageUIState::new_tracks()),
        );

        assert!(shows_queue(&page, &PlayerState::default()));
    }

    #[test]
    fn browse_page_waiting_for_its_id_does_not_show_the_queue() {
        let album = ContextId::Album(AlbumId::from_id(ALBUM_ID).unwrap());

        assert!(!shows_queue(
            &context_page(ContextPageType::Browsing(album.clone()), None),
            &PlayerState::default()
        ));
        assert!(!shows_queue(
            &context_page(
                ContextPageType::Browsing(album),
                Some(ContextPageUIState::new_tracks())
            ),
            &PlayerState::default()
        ));
    }

    #[test]
    fn current_playing_page_without_a_table_state_does_not_show_the_queue() {
        let page = context_page(ContextPageType::CurrentPlaying, None);

        assert!(!shows_queue(&page, &PlayerState::default()));
    }

    #[test]
    fn current_playing_page_not_yet_given_the_playing_context_does_not_show_the_queue() {
        let page = context_page(
            ContextPageType::CurrentPlaying,
            Some(ContextPageUIState::new_tracks()),
        );

        assert!(!shows_queue(&page, &player_in_album()));
    }

    const NOW_ID: &str = "0000000000000000000000";

    fn queue(items: Vec<rspotify::model::PlayableItem>) -> CurrentUserQueue {
        CurrentUserQueue {
            currently_playing: Some(track("now", Some(NOW_ID))),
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

        assert_eq!(skips_to(&rows[0]), 1);
    }

    #[test]
    fn jumping_counts_the_hidden_items_before_the_row() {
        let queue = queue(vec![
            episode("podcast"),
            track("local", None),
            track("a", Some("1111111111111111111111")),
        ]);
        let rows = queue_rows(Some(&queue));

        assert_eq!(skips_to(&rows[0]), 3);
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
        let skips = skips_to(&row_at(19));

        assert_eq!(skips, 20);
        assert!(check_skip_limit(SkipRoute::WebApi, skips).is_ok());
    }

    #[test]
    fn web_api_jump_of_twenty_one_skips_is_refused() {
        let err = check_skip_limit(SkipRoute::WebApi, skips_to(&row_at(20))).unwrap_err();

        assert_eq!(
            err.to_string(),
            "Cannot jump 21 songs ahead: queue jumps over the Web API are limited to 20"
        );
    }

    #[test]
    fn local_jump_has_no_limit() {
        assert!(check_skip_limit(SkipRoute::Local, 100).is_ok());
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

    const A_ID: &str = "1111111111111111111111";

    fn jump_to_first_row(queue: &CurrentUserQueue, playing: Option<&PlayableItem>) -> JumpPlan {
        let rows = queue_rows(Some(queue));
        plan_jump(queue, playing, &rows[0])
    }

    #[test]
    fn jump_skips_to_the_row_and_names_it_as_the_target() {
        let queue = queue(vec![episode("podcast"), track("a", Some(A_ID))]);
        let playing = track("now", Some(NOW_ID));

        let JumpPlan::Jump(PlayerRequest::SkipForward { skips, target }) =
            jump_to_first_row(&queue, Some(&playing))
        else {
            panic!("expected a jump");
        };
        assert_eq!(skips, 2);
        assert_eq!(rspotify::prelude::Id::id(&target), A_ID);
    }

    #[test]
    fn jump_is_held_back_when_the_queue_is_from_an_earlier_song() {
        let queue = queue(vec![track("a", Some(A_ID))]);
        let playing = track("next", Some("2222222222222222222222"));

        assert!(matches!(
            jump_to_first_row(&queue, Some(&playing)),
            JumpPlan::StaleQueue
        ));
    }

    #[test]
    fn jump_is_held_back_when_nothing_is_playing() {
        let queue = queue(vec![track("a", Some(A_ID))]);

        assert!(matches!(
            jump_to_first_row(&queue, None),
            JumpPlan::StaleQueue
        ));
    }

    #[test]
    fn jump_from_a_local_file_matches_the_queue_by_name() {
        let mut queue = queue(vec![track("a", Some(A_ID))]);
        queue.currently_playing = Some(track("local", None));

        assert!(matches!(
            jump_to_first_row(&queue, Some(&track("local", None))),
            JumpPlan::Jump(_)
        ));
        assert!(matches!(
            jump_to_first_row(&queue, Some(&track("other local", None))),
            JumpPlan::StaleQueue
        ));
    }

    #[test]
    fn jump_of_more_than_twenty_skips_is_still_sent() {
        // Whether it is refused depends on the device, which the player queue checks.
        let mut items: Vec<_> = (0..20).map(|_| episode("hidden")).collect();
        items.push(track("a", Some(A_ID)));
        let queue = queue(items);

        assert!(matches!(
            jump_to_first_row(&queue, Some(&track("now", Some(NOW_ID)))),
            JumpPlan::Jump(PlayerRequest::SkipForward { skips: 21, .. })
        ));
    }

    #[test]
    fn jump_on_the_integrated_device_skips_locally() {
        assert_eq!(skip_route(Some("dev-1"), Some("dev-1")), SkipRoute::Local);
    }

    #[test]
    fn jump_on_another_device_skips_over_the_web_api() {
        // e.g. playing on a phone while this instance's integrated client is connected.
        assert_eq!(skip_route(Some("phone"), Some("dev-1")), SkipRoute::WebApi);
        assert_eq!(skip_route(Some("phone"), None), SkipRoute::WebApi);
        assert_eq!(skip_route(None, Some("dev-1")), SkipRoute::WebApi);
        assert_eq!(skip_route(None, None), SkipRoute::WebApi);
    }

    #[test]
    fn jump_landed_only_when_its_target_plays() {
        let target = TrackId::from_id(A_ID).unwrap();

        assert!(landed_on(&target, Some(&track("a", Some(A_ID)))));
        assert!(!landed_on(&target, Some(&track("b", Some(NOW_ID)))));
        assert!(!landed_on(&target, Some(&episode("podcast"))));
        assert!(!landed_on(&target, None));
    }
}
