//! FORK-owned: the Queue shown on the current-playing page when playback has no Context,
//! and Queue Jumps to its rows.

use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

use rspotify::model::{CurrentUserQueue, FullTrack, PlayableItem, TrackId};

use super::{player_queue::Outcome, PlayerRequest};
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

/// The Queue the queue page shows: none while nothing plays, as the last fetched one may be
/// long out of date.
pub fn shown_queue(player: &PlayerState) -> Option<&CurrentUserQueue> {
    player.currently_playing()?;
    player.queue.as_ref()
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

/// Why a Queue Jump sent nothing.
#[derive(Debug)]
pub enum JumpRefused {
    /// It needs more than [`MAX_WEB_API_SKIPS`] skips over the Web API.
    TooLong { skips: usize },
    /// Its target is no longer in the Queue.
    NotQueued { target: TrackId<'static> },
}

impl std::fmt::Display for JumpRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLong { skips } => write!(
                f,
                "Cannot jump {skips} tracks ahead: queue jumps over the Web API are limited to {MAX_WEB_API_SKIPS}"
            ),
            Self::NotQueued { target } => {
                write!(f, "Cannot jump to {target}: it is no longer in the queue")
            }
        }
    }
}

impl std::error::Error for JumpRefused {}

/// Errors when a queue jump of `skips` is too long for `route`.
pub fn check_skip_limit(route: SkipRoute, skips: usize) -> Result<(), JumpRefused> {
    if route == SkipRoute::WebApi && skips > MAX_WEB_API_SKIPS {
        return Err(JumpRefused::TooLong { skips });
    }
    Ok(())
}

/// The Queue Jump to `row`, resolved against a fresh Queue when it runs.
pub fn jump_to(row: &QueueRow) -> PlayerRequest {
    PlayerRequest::SkipForward {
        target: row.track.id.clone(),
        queue_index: row.queue_index,
    }
}

/// How many skips a queue jump to `target` takes in a freshly fetched `queue`: one per item up
/// to and including the target, hidden items included. If `target` is queued more than once,
/// the occurrence nearest `queue_index` (its position when it was chosen) is used. `None` if
/// `target` is not queued.
pub fn resolve_skips(
    queue: &CurrentUserQueue,
    target: &TrackId,
    queue_index: usize,
) -> Option<usize> {
    queue
        .queue
        .iter()
        .enumerate()
        .filter(|(_, item)| match item {
            PlayableItem::Track(track) => track_id(track) == Some(target),
            _ => false,
        })
        .min_by_key(|(index, _)| index.abs_diff(queue_index))
        .map(|(index, _)| index + 1)
}

/// The id a Track is known by in this app: the one Spotify relinked it from, if any, as in
/// `Track::try_from_full_track`.
fn track_id(track: &FullTrack) -> Option<&TrackId<'static>> {
    #[allow(deprecated)]
    match &track.linked_from {
        Some(link) => link.id.as_ref(),
        None => track.id.as_ref(),
    }
}

/// Whether a queue jump to `target` landed, given what plays after it.
pub fn landed_on(target: &TrackId, playing: Option<&PlayableItem>) -> bool {
    matches!(playing, Some(PlayableItem::Track(track)) if track_id(track) == Some(target))
}

/// The target of `request` whose landing to check: only a Queue Jump that ran to the end.
fn landing_to_check(request: &PlayerRequest, outcome: Outcome) -> Option<&TrackId<'static>> {
    match (request, outcome) {
        (PlayerRequest::SkipForward { target, .. }, Outcome::Succeeded) => Some(target),
        _ => None,
    }
}

/// Whether a jump to `target` should be reported as missed, given what plays at check time
/// and how many player requests were handled after it.
fn missed_landing(
    target: &TrackId,
    playing: Option<&PlayableItem>,
    requests_since_jump: u64,
) -> bool {
    requests_since_jump == 0 && !landed_on(target, playing)
}

/// Warns when a Queue Jump didn't land on its target once playback has refreshed (Spotify
/// may drop, merge or rate-limit rapid skips), unless another player request was handled
/// in the meantime.
#[derive(Debug, Clone, Default)]
pub struct LandingChecks {
    handled: Arc<AtomicU64>,
}

impl LandingChecks {
    /// Call for every handled player request.
    pub fn handled(&self, state: &SharedState, request: &PlayerRequest, outcome: Outcome) {
        // After the refreshes `AppClient::update_playback_non_blocking` makes 1s and 3s after a
        // player request.
        const DELAY: std::time::Duration = std::time::Duration::from_secs(5);

        let handled_at_jump = self.handled.fetch_add(1, Ordering::SeqCst) + 1;
        let Some(target) = landing_to_check(request, outcome) else {
            return;
        };
        let (state, target, handled) = (state.clone(), target.clone(), self.handled.clone());
        tokio::spawn(async move {
            tokio::time::sleep(DELAY).await;
            let requests_since_jump = handled.load(Ordering::SeqCst) - handled_at_jump;
            let player = state.player.read();
            let playing = player.currently_playing();
            if missed_landing(&target, playing, requests_since_jump) {
                let playing = match playing {
                    Some(PlayableItem::Track(track)) => track.name.as_str(),
                    Some(PlayableItem::Episode(episode)) => episode.name.as_str(),
                    _ => "nothing",
                };
                tracing::warn!("Queue jump to {target} landed on {playing} instead");
            }
        });
    }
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
    fn web_api_jump_of_twenty_skips_is_allowed() {
        assert!(check_skip_limit(SkipRoute::WebApi, 20).is_ok());
    }

    #[test]
    fn web_api_jump_of_twenty_one_skips_is_refused() {
        let err = check_skip_limit(SkipRoute::WebApi, 21).unwrap_err();

        assert_eq!(
            err.to_string(),
            "Cannot jump 21 tracks ahead: queue jumps over the Web API are limited to 20"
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

    #[test]
    fn jump_to_a_row_names_its_target_and_queue_index() {
        let queue = queue(vec![episode("podcast"), track("a", Some(A_ID))]);
        let rows = queue_rows(Some(&queue));

        let PlayerRequest::SkipForward {
            target,
            queue_index,
        } = jump_to(&rows[0])
        else {
            panic!("expected a queue jump");
        };
        assert_eq!(rspotify::prelude::Id::id(&target), A_ID);
        assert_eq!(queue_index, 1);
    }

    fn player_with_queue(playing: Option<PlayableItem>) -> PlayerState {
        let mut player = PlayerState::default();
        player.resync_remote_playback(Some(playback_context(true, None, playing)));
        player.queue = Some(queue(vec![track("a", Some(A_ID))]));
        player
    }

    #[test]
    fn queue_is_shown_while_something_plays() {
        let player = player_with_queue(Some(track("now", Some(NOW_ID))));

        assert_eq!(queue_rows(shown_queue(&player)).len(), 1);
    }

    #[test]
    fn queue_is_not_shown_while_nothing_plays() {
        assert!(queue_rows(shown_queue(&player_with_queue(None))).is_empty());
        let mut stopped = player_with_queue(None);
        stopped.resync_remote_playback(None);
        assert!(shown_queue(&stopped).is_none());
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

    const B_ID: &str = "2222222222222222222222";

    fn target() -> TrackId<'static> {
        TrackId::from_id(A_ID).unwrap()
    }

    #[test]
    fn jump_counts_skips_in_the_fresh_queue_after_an_insert_before_the_target() {
        // Chosen at index 0; a Track queued since then sits ahead of it.
        let fresh = queue(vec![track("b", Some(B_ID)), track("a", Some(A_ID))]);

        assert_eq!(resolve_skips(&fresh, &target(), 0), Some(2));
    }

    #[test]
    fn jump_counts_hidden_items_before_the_target() {
        let fresh = queue(vec![
            episode("podcast"),
            track("local", None),
            track("a", Some(A_ID)),
        ]);

        assert_eq!(resolve_skips(&fresh, &target(), 2), Some(3));
    }

    #[test]
    fn jump_to_a_track_queued_twice_uses_the_occurrence_nearest_the_chosen_row() {
        let fresh = queue(vec![
            track("a", Some(A_ID)),
            track("b", Some(B_ID)),
            track("b", Some(B_ID)),
            track("a", Some(A_ID)),
        ]);

        assert_eq!(resolve_skips(&fresh, &target(), 0), Some(1));
        assert_eq!(resolve_skips(&fresh, &target(), 3), Some(4));
        // Both one away: the earlier one wins.
        assert_eq!(resolve_skips(&fresh, &target(), 2), Some(4));
        assert_eq!(resolve_skips(&fresh, &target(), 1), Some(1));
    }

    #[test]
    fn jump_to_a_track_no_longer_queued_has_no_skips() {
        let fresh = queue(vec![track("b", Some(B_ID))]);

        assert_eq!(resolve_skips(&fresh, &target(), 0), None);
    }

    /// `item` as the Web API returns it when Spotify relinked `from_id` to it.
    fn relinked(mut item: PlayableItem, from_id: &str) -> PlayableItem {
        if let PlayableItem::Track(track) = &mut item {
            #[allow(deprecated)]
            {
                track.linked_from = Some(rspotify::model::TrackLink {
                    external_urls: std::collections::HashMap::new(),
                    href: String::new(),
                    id: Some(TrackId::from_id(from_id).unwrap().into_static()),
                    r#type: rspotify::model::Type::Track,
                    uri: format!("spotify:track:{from_id}"),
                });
            }
        }
        item
    }

    #[test]
    fn jump_finds_a_relinked_target_by_its_original_id() {
        // The row was built from the original id, as `Track::try_from_full_track` does.
        let fresh = queue(vec![relinked(track("a", Some(B_ID)), A_ID)]);
        let rows = queue_rows(Some(&fresh));

        assert_eq!(rspotify::prelude::Id::id(&rows[0].track.id), A_ID);
        assert_eq!(resolve_skips(&fresh, &target(), 0), Some(1));
        assert_eq!(
            resolve_skips(&fresh, &TrackId::from_id(B_ID).unwrap(), 0),
            None
        );
    }

    #[test]
    fn jump_landed_on_a_relinked_target() {
        let playing = relinked(track("a", Some(B_ID)), A_ID);

        assert!(landed_on(&target(), Some(&playing)));
        assert!(!landed_on(&TrackId::from_id(B_ID).unwrap(), Some(&playing)));
    }

    fn jump_to_a() -> PlayerRequest {
        PlayerRequest::SkipForward {
            target: target(),
            queue_index: 0,
        }
    }

    #[test]
    fn only_a_jump_that_ran_to_the_end_has_its_landing_checked() {
        assert!(landing_to_check(&jump_to_a(), Outcome::Succeeded).is_some());
        assert!(landing_to_check(&jump_to_a(), Outcome::Failed).is_none());
        assert!(landing_to_check(&PlayerRequest::NextTrack, Outcome::Succeeded).is_none());
    }

    #[test]
    fn a_jump_that_missed_its_target_is_reported() {
        let playing = track("b", Some(B_ID));

        assert!(missed_landing(&target(), Some(&playing), 0));
        assert!(!missed_landing(&target(), Some(&track("a", Some(A_ID))), 0));
    }

    #[test]
    fn a_missed_landing_is_not_reported_after_another_player_request() {
        // e.g. the user pressed next after the jump.
        let playing = track("b", Some(B_ID));

        assert!(!missed_landing(&target(), Some(&playing), 1));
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
