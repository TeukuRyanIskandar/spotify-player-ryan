use super::model::{
    AlbumId, ArtistId, ContextId, Device, PlaybackMetadata, PlaylistId, ShowId, TracksId,
};
// FORK: optimistic-snapshot updates (fork-owned `state::optimistic`); keep while it exists.
use super::optimistic::OptimisticUpdate;
use super::queue::CustomQueue;

/// Player state
#[derive(Default, Debug)]
pub struct PlayerState {
    pub devices: Vec<Device>,

    // FORK: upstream exposes `playback`, `playback_last_updated_time` and `buffered_playback`
    // as public fields; the fork keeps them private behind the methods below and adds
    // `local_play_state_at` (architecture plan Phase 5a). Keep while the fork owns
    // `PlayerState`'s playback interface.
    /// The last successful remote fetch; `None` until the first one.
    remote: Option<RemoteFetch>,
    /// Playback metadata updated ahead of Spotify to speed up feedback.
    // Related issue: https://github.com/aome510/spotify-player/issues/109
    optimistic: Option<PlaybackMetadata>,
    /// When the optimistic `is_playing` was last set locally; `None` if it came from a fetch.
    local_play_state_at: Option<std::time::Instant>,

    pub queue: Option<rspotify::model::CurrentUserQueue>,
    // FORK: upstream stores every fetched queue as it arrives; this drops a fetch that
    // finished after a later one (fork-owned `state::queue_fetch`). Keep while it exists.
    pub queue_fetches: super::queue_fetch::QueueFetchOrder,

    /// The currently playing Tracks context (for contexts not tracked by Spotify's playback, e.g. liked/top tracks)
    pub currently_playing_tracks_id: Option<TracksId>,

    /// App-managed custom queue for full playlist/album playback.
    /// Active when the integrated librespot player is streaming and the user
    /// started playback from a track-table context.
    pub custom_queue: Option<CustomQueue>,
}

// FORK: everything from here to `impl PlayerState` (the grace window, `RemoteUpdate`,
// `RemoteFetch`, `ProgressAnchor`) backs the private playback fields above; keep with them.
/// How long a local play/pause outranks a fetch that disagrees: Spotify's state can lag a
/// just-sent command, and the client's follow-up refetches reconcile it after the window.
const LOCAL_PLAY_STATE_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether a remote playback refresh started a new item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteUpdate {
    /// A different item than before the refresh is playing.
    NewItem,
    /// The same item is playing, or nothing is.
    NotNewItem,
}

/// A remote playback fetch and the anchor progress is estimated from.
#[derive(Debug)]
struct RemoteFetch {
    /// `None` when nothing is playing.
    playback: Option<rspotify::model::CurrentPlaybackContext>,
    progress: ProgressAnchor,
}

/// A known progress at an instant, and whether playback has advanced since then. Set from
/// each fetch, re-based on every effective play/pause flip.
#[derive(Debug)]
struct ProgressAnchor {
    position: Option<chrono::Duration>,
    at: std::time::Instant,
    playing: bool,
}

impl ProgressAnchor {
    fn progress_at(&self, now: std::time::Instant) -> Option<chrono::Duration> {
        let elapsed = if self.playing {
            chrono::Duration::from_std(now.saturating_duration_since(self.at)).unwrap_or_default()
        } else {
            chrono::Duration::zero()
        };
        Some(self.position? + elapsed)
    }

    /// Folds the progress so far (under the previous play state) into the anchor.
    fn rebase(&mut self, playing: bool, now: std::time::Instant) {
        if playing != self.playing {
            self.position = self.progress_at(now);
            self.at = now;
            self.playing = playing;
        }
    }
}

impl PlayerState {
    // FORK: the writers below, through `effective_is_playing`, replace upstream's direct
    // writes to the public playback fields (`client/mod.rs`, `cli/client.rs`,
    // `streaming.rs`); by convention, every snapshot change goes through `update`. Keep
    // while the fork owns `PlayerState`'s playback interface.
    /// Stores a fetched remote playback (`None`: nothing is playing) and reports whether a
    /// new item started. A device or item change rebuilds the optimistic snapshot, keeping
    /// any mute; otherwise the snapshot takes the remote `is_playing` unless a local
    /// play/pause is younger than [`LOCAL_PLAY_STATE_GRACE`].
    pub fn refresh_remote_playback(
        &mut self,
        playback: Option<rspotify::model::CurrentPlaybackContext>,
    ) -> RemoteUpdate {
        self.set_remote_playback_at(playback, false, std::time::Instant::now())
    }

    /// Like [`Self::refresh_remote_playback`], but always rebuilds the optimistic snapshot.
    pub fn resync_remote_playback(
        &mut self,
        playback: Option<rspotify::model::CurrentPlaybackContext>,
    ) -> RemoteUpdate {
        self.set_remote_playback_at(playback, true, std::time::Instant::now())
    }

    fn set_remote_playback_at(
        &mut self,
        playback: Option<rspotify::model::CurrentPlaybackContext>,
        resync_optimistic: bool,
        fetched_at: std::time::Instant,
    ) -> RemoteUpdate {
        self.update(fetched_at, |state| {
            let prev_item = ItemIdentity::of(state.currently_playing());
            let progress = ProgressAnchor {
                position: playback.as_ref().and_then(|p| p.progress),
                at: fetched_at,
                playing: playback.as_ref().is_some_and(|p| p.is_playing),
            };
            state.remote = Some(RemoteFetch { playback, progress });
            let curr_item = ItemIdentity::of(state.currently_playing());
            let new_item = curr_item.is_some() && prev_item != curr_item;

            let stale = match (&state.optimistic, state.remote_playback()) {
                (Some(bp), Some(p)) => bp.device_id != p.device.id || new_item,
                (None, None) => false,
                _ => true,
            };
            if resync_optimistic || stale {
                let previous = state.optimistic.take();
                state.optimistic = state.remote_playback().map(|p| {
                    let mut playback = PlaybackMetadata::from_playback(p);
                    if let Some(previous) = previous {
                        if let Some(volume) = previous.mute_state {
                            playback.volume = Some(volume);
                        }
                        playback.mute_state = previous.mute_state;
                    }
                    playback
                });
                state.local_play_state_at = None;
            }
            state.adopt_remote_play_state_unless_fresh(fetched_at);

            if new_item {
                RemoteUpdate::NewItem
            } else {
                RemoteUpdate::NotNewItem
            }
        })
    }

    /// Applies a player request's outcome to the optimistic snapshot. A patch is dropped
    /// when there is no snapshot (e.g. it was cleared while the request was in flight).
    pub fn apply_optimistic_update(&mut self, update: OptimisticUpdate) {
        self.apply_optimistic_update_at(update, std::time::Instant::now());
    }

    fn apply_optimistic_update_at(&mut self, update: OptimisticUpdate, now: std::time::Instant) {
        self.update(now, |state| match update {
            OptimisticUpdate::Clear => state.clear_optimistic(),
            OptimisticUpdate::Patch(patch) => {
                if let Some(playback) = state.optimistic.as_mut() {
                    patch.apply(playback);
                    if patch.is_playing.is_some() {
                        state.local_play_state_at = Some(now);
                    }
                }
            }
        });
    }

    /// Records a play/pause reported by the integrated player; a no-op without a snapshot.
    #[cfg_attr(not(feature = "streaming"), allow(dead_code))]
    pub fn set_playing(&mut self, is_playing: bool) {
        self.set_playing_at(is_playing, std::time::Instant::now());
    }

    #[cfg_attr(not(feature = "streaming"), allow(dead_code))]
    fn set_playing_at(&mut self, is_playing: bool, now: std::time::Instant) {
        self.update(now, |state| {
            if let Some(playback) = state.optimistic.as_mut() {
                playback.is_playing = is_playing;
                state.local_play_state_at = Some(now);
            }
        });
    }

    /// Drops the optimistic snapshot until the next remote playback rebuilds it.
    pub fn reset_optimistic(&mut self) {
        self.reset_optimistic_at(std::time::Instant::now());
    }

    fn reset_optimistic_at(&mut self, now: std::time::Instant) {
        self.update(now, Self::clear_optimistic);
    }

    /// Runs `f`, then re-bases the progress anchor at `now` on the resulting effective play
    /// state. By convention, all writes to `remote` and `optimistic` go through `update`.
    fn update<R>(&mut self, now: std::time::Instant, f: impl FnOnce(&mut Self) -> R) -> R {
        let result = f(self);
        // The anchor's `playing` is the effective state as of the previous update, so a flip
        // needs no capture before `f` runs.
        if let Some(playing) = self.effective_is_playing() {
            if let Some(remote) = self.remote.as_mut() {
                remote.progress.rebase(playing, now);
            }
        }
        result
    }

    fn clear_optimistic(&mut self) {
        self.optimistic = None;
        self.local_play_state_at = None;
    }

    /// Takes the remote `is_playing` into the optimistic snapshot unless a local play/pause
    /// is younger than [`LOCAL_PLAY_STATE_GRACE`] (the fetch may predate it).
    ///
    /// Known limitation (accepted: rare and self-correcting): grace is measured from when
    /// the fetch result is stored, not when the request was sent. A GET sent before a local
    /// pause whose response lands more than the grace window later briefly re-adopts the
    /// stale state until the next refetch.
    fn adopt_remote_play_state_unless_fresh(&mut self, now: std::time::Instant) {
        let fresh = self
            .local_play_state_at
            .is_some_and(|at| now.saturating_duration_since(at) < LOCAL_PLAY_STATE_GRACE);
        if fresh {
            return;
        }
        let remote_playing = self.remote_playback().map(|p| p.is_playing);
        if let (Some(remote_playing), Some(optimistic)) = (remote_playing, self.optimistic.as_mut())
        {
            optimistic.is_playing = remote_playing;
        }
    }

    /// Whether playback is advancing: the optimistic `is_playing` if any, else the remote one.
    fn effective_is_playing(&self) -> Option<bool> {
        let remote = self.remote_playback()?;
        Some(
            self.optimistic
                .as_ref()
                .map_or(remote.is_playing, |p| p.is_playing),
        )
    }

    /// The optimistic playback metadata, updated ahead of Spotify to speed up feedback.
    pub fn optimistic(&self) -> Option<&PlaybackMetadata> {
        self.optimistic.as_ref()
    }

    /// The playback as last fetched from Spotify, without the optimistic overlay.
    pub fn remote_playback(&self) -> Option<&rspotify::model::CurrentPlaybackContext> {
        self.remote.as_ref()?.playback.as_ref()
    }

    /// Whether no remote playback fetch has succeeded yet (one with nothing playing counts).
    pub fn awaiting_first_fetch(&self) -> bool {
        self.remote.is_none()
    }

    /// Get the current playback
    ///
    /// # Note
    /// Because playback metadata stored inside the player state is buffered,
    /// the returned playback is estimated based on the available data.
    pub fn current_playback(&self) -> Option<rspotify::model::CurrentPlaybackContext> {
        self.current_playback_at(std::time::Instant::now())
    }

    // FORK: progress comes from the anchor via `playback_progress_at`; upstream estimated it
    // inline from the remote `is_playing` and unwrapped the update time. Keep with the anchor.
    fn current_playback_at(
        &self,
        now: std::time::Instant,
    ) -> Option<rspotify::model::CurrentPlaybackContext> {
        let mut playback = self.remote_playback()?.clone();
        playback.progress = self.playback_progress_at(now);

        // update the playback's metadata based on the optimistic snapshot
        if let Some(ref p) = self.optimistic {
            playback.device.name.clone_from(&p.device_name);
            playback.device.id.clone_from(&p.device_id);
            playback.is_playing = p.is_playing;
            playback.device.volume_percent = p.volume;
            playback.repeat_state = p.repeat_state;
            playback.shuffle_state = p.shuffle_state;
        }

        Some(playback)
    }

    pub fn currently_playing(&self) -> Option<&rspotify::model::PlayableItem> {
        self.remote_playback()?.item.as_ref()
    }

    // FORK: upstream unwraps the update time and `playback.progress` and panics when either
    // is missing, and advances from the last fetch by the remote `is_playing` even after an
    // optimistic pause; here a missing progress gives `None`, and progress advances from an
    // anchor re-based on every effective play/pause flip. Keep unless upstream handles
    // missing values and the optimistic overlay.
    /// The remote progress, advanced by the time spent playing since the fetch: the
    /// optimistic snapshot's `is_playing` (if any) decides which intervals count.
    pub fn playback_progress(&self) -> Option<chrono::Duration> {
        self.playback_progress_at(std::time::Instant::now())
    }

    fn playback_progress_at(&self, now: std::time::Instant) -> Option<chrono::Duration> {
        // A fetch with nothing playing leaves the anchor without a position.
        self.remote.as_ref()?.progress.progress_at(now)
    }

    pub fn playing_context_id(&self) -> Option<ContextId> {
        match self.remote_playback() {
            Some(playback) => match playback.context {
                Some(ref context) => {
                    let uri = crate::utils::parse_uri(&context.uri);
                    match context._type {
                        rspotify::model::Type::Playlist => Some(ContextId::Playlist(
                            PlaylistId::from_uri(&uri).ok()?.into_static(),
                        )),
                        rspotify::model::Type::Album => Some(ContextId::Album(
                            AlbumId::from_uri(&uri).ok()?.into_static(),
                        )),
                        rspotify::model::Type::Artist => Some(ContextId::Artist(
                            ArtistId::from_uri(&uri).ok()?.into_static(),
                        )),
                        rspotify::model::Type::Show => {
                            Some(ContextId::Show(ShowId::from_uri(&uri).ok()?.into_static()))
                        }
                        _ => None,
                    }
                }
                None => self
                    .custom_queue
                    .as_ref()
                    .and_then(|q| q.source_context().cloned())
                    .or_else(|| {
                        self.currently_playing_tracks_id
                            .clone()
                            .map(ContextId::Tracks)
                    }),
            },
            None => None,
        }
    }
}

// FORK: the new-item check upstream did inline in `retrieve_current_playback`, by item name
// (so consecutive tracks sharing a name never counted as new); keep while `PlayerState`
// owns the remote refresh.
/// What tells playing items apart: the URI, or the name for id-less (local) tracks.
#[derive(PartialEq, Eq)]
enum ItemIdentity {
    Uri(String),
    Name(String),
}

impl ItemIdentity {
    /// `None` when there is no item or it is of an unknown type.
    fn of(item: Option<&rspotify::model::PlayableItem>) -> Option<Self> {
        use rspotify::prelude::Id;
        match item? {
            rspotify::model::PlayableItem::Track(track) => Some(match &track.id {
                Some(id) => Self::Uri(id.uri()),
                None => Self::Name(track.name.clone()),
            }),
            rspotify::model::PlayableItem::Episode(episode) => Some(Self::Uri(episode.id.uri())),
            rspotify::model::PlayableItem::Unknown(_) => None,
        }
    }
}

// FORK: fork-added tests of the `PlayerState` playback interface; keep with it.
#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{PlayerState, RemoteUpdate};
    use crate::state::test_support::{playback_context, track};
    use crate::state::PlaybackMetadata;
    use crate::state::{MuteChange, OptimisticUpdate, PlaybackMetadataPatch};

    const STORED_PROGRESS_SECS: i64 = 10;

    fn player(
        is_playing: bool,
        progress: Option<chrono::Duration>,
        fetched_at: Instant,
    ) -> PlayerState {
        let mut player = PlayerState::default();
        player.set_remote_playback_at(
            Some(playback_context(is_playing, progress, None)),
            true,
            fetched_at,
        );
        player
    }

    fn stored_progress() -> chrono::Duration {
        chrono::Duration::seconds(STORED_PROGRESS_SECS)
    }

    fn two_seconds_ago() -> Instant {
        Instant::now()
            .checked_sub(Duration::from_secs(2))
            .expect("monotonic clock is past two seconds")
    }

    #[test]
    fn paused_playback_reports_stored_progress() {
        let player = player(false, Some(stored_progress()), two_seconds_ago());

        assert_eq!(player.playback_progress(), Some(stored_progress()));
        assert_eq!(
            player.current_playback().and_then(|p| p.progress),
            Some(stored_progress())
        );
    }

    #[test]
    fn playing_playback_advances_progress_by_time_since_last_update() {
        let player = player(true, Some(stored_progress()), two_seconds_ago());

        let at_least = chrono::Duration::seconds(STORED_PROGRESS_SECS + 2);
        // Generous upper bound so a stalled test machine doesn't flake.
        let at_most = chrono::Duration::seconds(STORED_PROGRESS_SECS + 60);
        let progress = player.playback_progress().expect("progress");
        assert!(at_least <= progress && progress < at_most, "{progress}");
        let progress = player
            .current_playback()
            .and_then(|p| p.progress)
            .expect("progress");
        assert!(at_least <= progress && progress < at_most, "{progress}");
    }

    #[test]
    fn playback_without_progress_reports_no_progress() {
        let player = player(true, None, two_seconds_ago());

        assert_eq!(player.playback_progress(), None);
        let playback = player.current_playback().expect("playback");
        assert_eq!(playback.progress, None);
    }

    #[test]
    fn no_playback_reports_no_progress() {
        let mut player = PlayerState::default();

        assert_eq!(player.playback_progress(), None);
        assert!(player.current_playback().is_none());

        player.resync_remote_playback(None);

        assert_eq!(player.playback_progress(), None);
        assert!(player.current_playback().is_none());
    }

    fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    fn progress_secs(secs: i64) -> chrono::Duration {
        chrono::Duration::seconds(secs)
    }

    /// The progress `playback_progress` and `current_playback` report at `now`, which agree.
    fn progress_at(player: &PlayerState, now: Instant) -> Option<chrono::Duration> {
        let progress = player.playback_progress_at(now);
        assert_eq!(
            player.current_playback_at(now).and_then(|p| p.progress),
            progress
        );
        progress
    }

    #[test]
    fn optimistic_pause_long_after_a_fetch_freezes_progress_where_it_paused() {
        let fetched_at = Instant::now();
        let mut player = player(true, Some(stored_progress()), fetched_at);

        player.set_playing_at(false, fetched_at + secs(5));

        assert_eq!(
            progress_at(&player, fetched_at + secs(605)),
            Some(progress_secs(15))
        );
    }

    #[test]
    fn optimistic_resume_long_after_a_fetch_advances_from_the_paused_position() {
        let fetched_at = Instant::now();
        let mut player = player(false, Some(stored_progress()), fetched_at);

        player.set_playing_at(true, fetched_at + secs(600));

        assert_eq!(
            progress_at(&player, fetched_at + secs(602)),
            Some(progress_secs(12))
        );
    }

    #[test]
    fn playing_without_flips_advances_from_the_fetch() {
        let fetched_at = Instant::now();
        let player = player(true, Some(stored_progress()), fetched_at);

        assert_eq!(
            progress_at(&player, fetched_at + secs(7)),
            Some(progress_secs(17))
        );
    }

    #[test]
    fn patched_pause_and_resume_count_only_the_time_spent_playing() {
        let fetched_at = Instant::now();
        let mut player = player(true, Some(stored_progress()), fetched_at);

        player.apply_optimistic_update_at(
            patch(PlaybackMetadataPatch {
                is_playing: Some(false),
                ..PlaybackMetadataPatch::default()
            }),
            fetched_at + secs(3),
        );
        player.apply_optimistic_update_at(
            patch(PlaybackMetadataPatch {
                is_playing: Some(true),
                ..PlaybackMetadataPatch::default()
            }),
            fetched_at + secs(300),
        );

        assert_eq!(
            progress_at(&player, fetched_at + secs(304)),
            Some(progress_secs(17))
        );
    }

    #[test]
    fn clear_falls_back_to_remote_play_state_from_then() {
        let fetched_at = Instant::now();
        let mut player = player(true, Some(stored_progress()), fetched_at);
        player.set_playing_at(false, fetched_at + secs(5));

        player.apply_optimistic_update_at(OptimisticUpdate::Clear, fetched_at + secs(600));

        assert_eq!(
            progress_at(&player, fetched_at + secs(601)),
            Some(progress_secs(16))
        );
    }

    #[test]
    fn reset_optimistic_falls_back_to_remote_play_state_from_then() {
        let fetched_at = Instant::now();
        let mut player = player(true, Some(stored_progress()), fetched_at);
        player.set_playing_at(false, fetched_at + secs(5));

        player.reset_optimistic_at(fetched_at + secs(600));

        assert_eq!(
            progress_at(&player, fetched_at + secs(601)),
            Some(progress_secs(16))
        );
    }

    #[test]
    fn refresh_after_flips_re_anchors_to_the_remote_progress() {
        let fetched_at = Instant::now();
        let mut player = player(true, Some(stored_progress()), fetched_at);
        player.set_playing_at(false, fetched_at + secs(5));
        player.set_playing_at(true, fetched_at + secs(600));

        let refetched_at = fetched_at + secs(610);
        player.set_remote_playback_at(
            Some(playback_context(true, Some(progress_secs(40)), None)),
            false,
            refetched_at,
        );

        assert_eq!(
            progress_at(&player, refetched_at + secs(2)),
            Some(progress_secs(42))
        );
    }

    /// Refreshes `player` at `at` with the same item and device, `is_playing` at `progress`.
    fn refresh_at(player: &mut PlayerState, is_playing: bool, progress: i64, at: Instant) {
        player.set_remote_playback_at(
            Some(playback_context(
                is_playing,
                Some(progress_secs(progress)),
                None,
            )),
            false,
            at,
        );
    }

    fn effective_is_playing_at(player: &PlayerState, now: Instant) -> bool {
        player
            .current_playback_at(now)
            .expect("playback")
            .is_playing
    }

    #[test]
    fn external_pause_is_adopted_without_a_local_change() {
        let fetched_at = Instant::now();
        let mut player = player(true, Some(stored_progress()), fetched_at);

        refresh_at(&mut player, false, 15, fetched_at + secs(5));

        assert_eq!(
            progress_at(&player, fetched_at + secs(65)),
            Some(progress_secs(15))
        );
        assert!(!effective_is_playing_at(&player, fetched_at + secs(65)));
    }

    #[test]
    fn external_pause_is_adopted_once_the_local_change_is_past_the_grace_window() {
        let fetched_at = Instant::now();
        let mut player = player(false, Some(stored_progress()), fetched_at);
        player.apply_optimistic_update_at(
            patch(PlaybackMetadataPatch {
                is_playing: Some(true),
                ..PlaybackMetadataPatch::default()
            }),
            fetched_at,
        );
        refresh_at(&mut player, true, 11, fetched_at + secs(1));

        // Paused from another device; each refresh re-anchors at the paused position.
        refresh_at(&mut player, false, 20, fetched_at + secs(30));
        refresh_at(&mut player, false, 20, fetched_at + secs(35));

        assert_eq!(
            progress_at(&player, fetched_at + secs(90)),
            Some(progress_secs(20))
        );
        assert!(!effective_is_playing_at(&player, fetched_at + secs(90)));
    }

    #[test]
    fn fresh_local_pause_survives_a_lagging_refresh() {
        let fetched_at = Instant::now();
        let mut player = player(true, Some(stored_progress()), fetched_at);
        player.apply_optimistic_update_at(
            patch(PlaybackMetadataPatch {
                is_playing: Some(false),
                ..PlaybackMetadataPatch::default()
            }),
            fetched_at + secs(10),
        );

        refresh_at(&mut player, true, 21, fetched_at + secs(11));

        assert_eq!(
            progress_at(&player, fetched_at + secs(71)),
            Some(progress_secs(21))
        );
        assert!(!effective_is_playing_at(&player, fetched_at + secs(71)));
    }

    #[test]
    fn integrated_player_play_state_wins_within_the_grace_window() {
        let fetched_at = Instant::now();
        let mut player = player(false, Some(stored_progress()), fetched_at);
        player.set_playing_at(true, fetched_at + secs(10));

        refresh_at(&mut player, false, 10, fetched_at + secs(11));

        assert_eq!(
            progress_at(&player, fetched_at + secs(15)),
            Some(progress_secs(14))
        );
        assert!(effective_is_playing_at(&player, fetched_at + secs(15)));
    }

    #[test]
    fn remote_play_state_wins_once_a_local_change_is_past_the_grace_window() {
        let fetched_at = Instant::now();
        let mut player = player(false, Some(stored_progress()), fetched_at);
        player.set_playing_at(true, fetched_at + secs(10));

        refresh_at(&mut player, false, 10, fetched_at + secs(13));

        assert_eq!(
            progress_at(&player, fetched_at + secs(20)),
            Some(progress_secs(10))
        );
        assert!(!effective_is_playing_at(&player, fetched_at + secs(20)));
    }

    fn playing(name: &str) -> rspotify::model::CurrentPlaybackContext {
        playback_context(true, Some(stored_progress()), Some(track(name, None)))
    }

    /// A player whose optimistic snapshot was synced from a playing `"song"`.
    fn synced_player() -> PlayerState {
        let mut player = PlayerState::default();
        player.resync_remote_playback(Some(playing("song")));
        player
    }

    fn patch(patch: PlaybackMetadataPatch) -> OptimisticUpdate {
        OptimisticUpdate::Patch(patch)
    }

    #[test]
    fn optimistic_snapshot_overrides_remote_metadata_in_current_playback() {
        let mut player = synced_player();
        player.apply_optimistic_update(patch(PlaybackMetadataPatch {
            is_playing: Some(false),
            volume: Some(80),
            shuffle_state: Some(true),
            ..PlaybackMetadataPatch::default()
        }));

        let playback = player.current_playback().expect("playback");
        assert!(!playback.is_playing);
        assert_eq!(playback.device.volume_percent, Some(80));
        assert!(playback.shuffle_state);
        // The remote playback itself is untouched.
        assert!(player.remote_playback().expect("remote").is_playing);
    }

    #[test]
    fn set_playing_updates_the_optimistic_snapshot() {
        let mut player = synced_player();

        player.set_playing(false);

        assert!(!player.optimistic().expect("optimistic").is_playing);
    }

    #[test]
    fn set_playing_without_optimistic_snapshot_is_a_no_op() {
        let mut player = PlayerState::default();

        player.set_playing(true);

        assert_eq!(player.optimistic(), None);
        assert!(player.current_playback().is_none());
    }

    #[test]
    fn patch_applies_only_its_fields_to_the_optimistic_snapshot() {
        let mut player = synced_player();
        player.set_playing(false);

        player.apply_optimistic_update(patch(PlaybackMetadataPatch {
            volume: Some(70),
            ..PlaybackMetadataPatch::default()
        }));

        let optimistic = player.optimistic().expect("optimistic");
        assert_eq!(optimistic.volume, Some(70));
        assert!(!optimistic.is_playing);
    }

    #[test]
    fn patch_without_optimistic_snapshot_is_dropped() {
        let mut player = PlayerState::default();

        player.apply_optimistic_update(patch(PlaybackMetadataPatch {
            volume: Some(70),
            ..PlaybackMetadataPatch::default()
        }));

        assert_eq!(player.optimistic(), None);
    }

    #[test]
    fn clear_drops_the_optimistic_snapshot() {
        let mut player = synced_player();

        player.apply_optimistic_update(OptimisticUpdate::Clear);

        assert_eq!(player.optimistic(), None);
        assert!(player.remote_playback().is_some());
    }

    #[test]
    fn reset_optimistic_drops_the_optimistic_snapshot() {
        let mut player = synced_player();

        player.reset_optimistic();

        assert_eq!(player.optimistic(), None);
    }

    #[test]
    fn first_remote_playback_seeds_the_optimistic_snapshot() {
        let mut player = PlayerState::default();
        assert!(player.awaiting_first_fetch());

        let update = player.refresh_remote_playback(Some(playing("song")));

        assert_eq!(update, RemoteUpdate::NewItem);
        assert!(!player.awaiting_first_fetch());
        assert_eq!(
            player.optimistic(),
            Some(&PlaybackMetadata {
                device_name: "device".to_string(),
                device_id: Some("device".to_string()),
                volume: Some(50),
                is_playing: true,
                repeat_state: rspotify::model::RepeatState::Off,
                shuffle_state: false,
                mute_state: None,
            })
        );
    }

    #[test]
    fn no_remote_playback_clears_both_snapshots_but_ends_the_wait() {
        let mut player = synced_player();

        let update = player.refresh_remote_playback(None);

        assert_eq!(update, RemoteUpdate::NotNewItem);
        assert!(!player.awaiting_first_fetch());
        assert!(player.remote_playback().is_none());
        assert!(player.current_playback().is_none());
        assert_eq!(player.optimistic(), None);
    }

    #[test]
    fn refresh_of_the_same_item_and_device_keeps_the_optimistic_snapshot() {
        let mut player = synced_player();
        player.set_playing(false);

        let update = player.refresh_remote_playback(Some(playing("song")));

        assert_eq!(update, RemoteUpdate::NotNewItem);
        assert!(!player.optimistic().expect("optimistic").is_playing);
    }

    #[test]
    fn resync_replaces_the_optimistic_snapshot_with_the_remote_one() {
        let mut player = synced_player();
        player.set_playing(false);

        let update = player.resync_remote_playback(Some(playing("song")));

        assert_eq!(update, RemoteUpdate::NotNewItem);
        assert!(player.optimistic().expect("optimistic").is_playing);
    }

    #[test]
    fn new_item_resyncs_the_optimistic_snapshot() {
        let mut player = synced_player();
        player.set_playing(false);

        let update = player.refresh_remote_playback(Some(playing("next song")));

        assert_eq!(update, RemoteUpdate::NewItem);
        assert!(player.optimistic().expect("optimistic").is_playing);
    }

    #[test]
    fn device_change_resyncs_the_optimistic_snapshot() {
        let mut player = synced_player();
        player.set_playing(false);
        let mut on_other_device = playing("song");
        on_other_device.device.id = Some("other".to_string());

        let update = player.refresh_remote_playback(Some(on_other_device));

        assert_eq!(update, RemoteUpdate::NotNewItem);
        let optimistic = player.optimistic().expect("optimistic");
        assert!(optimistic.is_playing);
        assert_eq!(optimistic.device_id.as_deref(), Some("other"));
    }

    /// A synced player muted optimistically, with 50% as the volume to restore.
    fn muted_player() -> PlayerState {
        let mut player = synced_player();
        player.apply_optimistic_update(patch(PlaybackMetadataPatch {
            volume: Some(0),
            mute: Some(MuteChange::Mute { restore_volume: 50 }),
            ..PlaybackMetadataPatch::default()
        }));
        player
    }

    #[test]
    fn resync_keeps_mute_and_shows_the_volume_to_restore() {
        let mut player = muted_player();
        let mut muted = playing("song");
        muted.device.volume_percent = Some(0);

        player.resync_remote_playback(Some(muted));

        let optimistic = player.optimistic().expect("optimistic");
        assert_eq!(optimistic.mute_state, Some(50));
        assert_eq!(optimistic.volume, Some(50));
    }

    #[test]
    fn stale_rebuild_keeps_mute_without_a_resync() {
        let mut player = muted_player();
        let mut muted_on_other_device = playing("song");
        muted_on_other_device.device.id = Some("other".to_string());
        muted_on_other_device.device.volume_percent = Some(0);

        player.refresh_remote_playback(Some(muted_on_other_device));

        let optimistic = player.optimistic().expect("optimistic");
        assert_eq!(optimistic.device_id.as_deref(), Some("other"));
        assert_eq!(optimistic.mute_state, Some(50));
        assert_eq!(optimistic.volume, Some(50));
    }

    fn playing_track(name: &str, id: Option<&str>) -> rspotify::model::CurrentPlaybackContext {
        playback_context(true, Some(stored_progress()), Some(track(name, id)))
    }

    /// The outcome of refreshing with `next` right after a synced `first` was paused locally.
    struct Refreshed {
        update: RemoteUpdate,
        /// Whether the local pause survived (it does unless the item is new).
        kept_pause: bool,
    }

    fn refresh_after(
        first: rspotify::model::CurrentPlaybackContext,
        next: rspotify::model::CurrentPlaybackContext,
    ) -> Refreshed {
        let mut player = PlayerState::default();
        player.resync_remote_playback(Some(first));
        player.set_playing(false);
        let update = player.refresh_remote_playback(Some(next));
        Refreshed {
            update,
            kept_pause: !player.optimistic().expect("optimistic").is_playing,
        }
    }

    const ID_1: &str = "0000000000000000000001";
    const ID_2: &str = "0000000000000000000002";

    #[test]
    fn next_track_with_the_same_name_but_another_id_is_a_new_item() {
        let Refreshed { update, kept_pause } = refresh_after(
            playing_track("song", Some(ID_1)),
            playing_track("song", Some(ID_2)),
        );

        assert_eq!(update, RemoteUpdate::NewItem);
        assert!(!kept_pause);
    }

    #[test]
    fn same_track_id_is_not_a_new_item() {
        let Refreshed { update, kept_pause } = refresh_after(
            playing_track("song", Some(ID_1)),
            playing_track("song (renamed)", Some(ID_1)),
        );

        assert_eq!(update, RemoteUpdate::NotNewItem);
        assert!(kept_pause);
    }

    #[test]
    fn local_tracks_without_ids_are_told_apart_by_name() {
        let Refreshed { update, kept_pause } =
            refresh_after(playing_track("song", None), playing_track("song", None));
        assert_eq!(update, RemoteUpdate::NotNewItem);
        assert!(kept_pause);

        let Refreshed { update, kept_pause } =
            refresh_after(playing_track("song", None), playing_track("other", None));
        assert_eq!(update, RemoteUpdate::NewItem);
        assert!(!kept_pause);
    }

    #[test]
    fn resync_without_mute_takes_the_remote_volume() {
        let mut player = synced_player();
        player.apply_optimistic_update(patch(PlaybackMetadataPatch {
            volume: Some(90),
            ..PlaybackMetadataPatch::default()
        }));

        player.resync_remote_playback(Some(playing("song")));

        let optimistic = player.optimistic().expect("optimistic");
        assert_eq!(optimistic.mute_state, None);
        assert_eq!(optimistic.volume, Some(50));
    }
}
