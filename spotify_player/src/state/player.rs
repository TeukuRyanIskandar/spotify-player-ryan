use super::model::{
    AlbumId, ArtistId, ContextId, Device, PlaybackMetadata, PlaylistId, ShowId, TracksId,
};
use super::queue::CustomQueue;

/// Player state
#[derive(Default, Debug)]
pub struct PlayerState {
    pub devices: Vec<Device>,

    pub playback: Option<rspotify::model::CurrentPlaybackContext>,
    pub playback_last_updated_time: Option<std::time::Instant>,
    /// A buffered state to speedup the feedback of playback metadata update to user
    // Related issue: https://github.com/aome510/spotify-player/issues/109
    pub buffered_playback: Option<PlaybackMetadata>,

    pub queue: Option<rspotify::model::CurrentUserQueue>,

    /// The currently playing Tracks context (for contexts not tracked by Spotify's playback, e.g. liked/top tracks)
    pub currently_playing_tracks_id: Option<TracksId>,

    /// App-managed custom queue for full playlist/album playback.
    /// Active when the integrated librespot player is streaming and the user
    /// started playback from a track-table context.
    pub custom_queue: Option<CustomQueue>,
}

impl PlayerState {
    /// Get the current playback
    ///
    /// # Note
    /// Because playback metadata stored inside the player state is buffered,
    /// the returned playback is estimated based on the available data.
    pub fn current_playback(&self) -> Option<rspotify::model::CurrentPlaybackContext> {
        let mut playback = self.playback.clone()?;

        let elapsed = self.elapsed_since_playback_update(playback.is_playing);
        playback.progress = playback.progress.map(|d| d + elapsed);

        // update the playback's metadata based on the `buffered_playback` metadata
        if let Some(ref p) = self.buffered_playback {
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
        self.playback.as_ref().and_then(|p| p.item.as_ref())
    }

    pub fn playback_progress(&self) -> Option<chrono::Duration> {
        let playback = self.playback.as_ref()?;
        Some(playback.progress? + self.elapsed_since_playback_update(playback.is_playing))
    }

    // FORK: upstream unwraps `playback_last_updated_time` and `playback.progress` and panics
    // when either is missing; keep unless upstream handles missing values.
    /// Playback time elapsed since `playback` was last fetched; zero when paused or unknown.
    fn elapsed_since_playback_update(&self, is_playing: bool) -> chrono::Duration {
        match self.playback_last_updated_time {
            Some(updated) if is_playing => {
                chrono::Duration::from_std(updated.elapsed()).unwrap_or_default()
            }
            _ => chrono::Duration::zero(),
        }
    }

    pub fn playing_context_id(&self) -> Option<ContextId> {
        match self.playback {
            Some(ref playback) => match playback.context {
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

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::PlayerState;

    const STORED_PROGRESS_SECS: i64 = 10;

    fn playback(
        is_playing: bool,
        progress: Option<chrono::Duration>,
    ) -> rspotify::model::CurrentPlaybackContext {
        rspotify::model::CurrentPlaybackContext {
            device: rspotify::model::Device {
                id: Some("device".to_string()),
                is_active: true,
                is_private_session: false,
                is_restricted: false,
                name: "device".to_string(),
                _type: rspotify::model::DeviceType::Computer,
                volume_percent: Some(50),
            },
            repeat_state: rspotify::model::RepeatState::Off,
            shuffle_state: false,
            context: None,
            timestamp: chrono::Utc::now(),
            progress,
            is_playing,
            item: None,
            currently_playing_type: rspotify::model::CurrentlyPlayingType::Track,
            actions: rspotify::model::Actions::default(),
        }
    }

    fn player(
        is_playing: bool,
        progress: Option<chrono::Duration>,
        last_updated: Option<Instant>,
    ) -> PlayerState {
        PlayerState {
            playback: Some(playback(is_playing, progress)),
            playback_last_updated_time: last_updated,
            ..PlayerState::default()
        }
    }

    fn stored_progress() -> chrono::Duration {
        chrono::Duration::seconds(STORED_PROGRESS_SECS)
    }

    fn two_seconds_ago() -> Option<Instant> {
        Instant::now().checked_sub(Duration::from_secs(2))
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
    fn playing_playback_without_update_time_reports_stored_progress() {
        let player = player(true, Some(stored_progress()), None);

        assert_eq!(player.playback_progress(), Some(stored_progress()));
        assert_eq!(
            player.current_playback().and_then(|p| p.progress),
            Some(stored_progress())
        );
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
        let player = PlayerState::default();

        assert_eq!(player.playback_progress(), None);
        assert!(player.current_playback().is_none());
    }
}
