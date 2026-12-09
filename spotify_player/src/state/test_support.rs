//! FORK-owned test helpers for building state without config or the filesystem.

use std::{collections::HashMap, sync::Arc};

use super::{
    AppData, BrowseData, MemoryCaches, Mutex, PlayerState, RwLock, State, UIState, UserData,
};

impl State {
    /// A `State` assembled from its parts; reads neither `config::get_config()` nor any file.
    pub fn for_test(ui: UIState, player: PlayerState, data: AppData) -> Self {
        Self {
            ui: Mutex::new(ui),
            player: RwLock::new(player),
            data: RwLock::new(data),
            is_daemon: false,
            #[cfg(feature = "streaming")]
            vis_bands: None,
            logs: Arc::default(),
        }
    }
}

impl AppData {
    /// App data with no user library and empty caches, without touching a cache folder.
    pub fn empty() -> Self {
        Self {
            user_data: UserData {
                user: None,
                playlists: vec![],
                playlist_folder_node: None,
                followed_artists: vec![],
                saved_shows: vec![],
                saved_albums: vec![],
                saved_tracks: HashMap::new(),
            },
            caches: MemoryCaches::new(),
            browse: BrowseData::default(),
        }
    }
}

/// A playback on an active device named `"device"` at 50% volume, repeat and shuffle off.
pub fn playback_context(
    is_playing: bool,
    progress: Option<chrono::Duration>,
    item: Option<rspotify::model::PlayableItem>,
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
        item,
        currently_playing_type: rspotify::model::CurrentlyPlayingType::Track,
        actions: rspotify::model::Actions::default(),
    }
}
