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

/// A three-minute track as the Web API returns it; local files have a `null` id.
pub fn track(name: &str, id: Option<&str>) -> rspotify::model::PlayableItem {
    let track = serde_json::from_value(serde_json::json!({
        "album": {
            "album_type": null, "artists": [], "external_urls": {}, "href": null,
            "id": null, "images": [], "name": "album",
        },
        "artists": [],
        "disc_number": 1,
        "duration_ms": 180_000,
        "explicit": false,
        "external_urls": {},
        "href": null,
        "id": id,
        "is_local": id.is_none(),
        "name": name,
        "preview_url": null,
        "track_number": 1,
        "type": "track",
    }))
    .expect("valid track json");
    rspotify::model::PlayableItem::Track(track)
}

/// An artist as the Web API embeds it in a track, with no id or links.
pub fn artist(name: &str) -> rspotify::model::SimplifiedArtist {
    serde_json::from_value(serde_json::json!({"external_urls": {}, "name": name}))
        .expect("valid artist json")
}

/// A half-hour podcast episode as the Web API returns it.
pub fn episode(name: &str) -> rspotify::model::PlayableItem {
    let episode = serde_json::from_value(serde_json::json!({
        "audio_preview_url": null,
        "description": "",
        "duration_ms": 1_800_000,
        "explicit": false,
        "external_urls": {},
        "href": "",
        "id": "512ojhOuo1ktJprKbVcKyQ",
        "images": [],
        "is_externally_hosted": false,
        "is_playable": true,
        "language": "en",
        "languages": ["en"],
        "name": name,
        "release_date": "2026-01-01",
        "release_date_precision": "day",
        "resume_point": null,
        "show": {
            "copyrights": [],
            "description": "",
            "explicit": false,
            "external_urls": {},
            "href": "",
            "id": "38bS44xjbVVZ3No3ByF1dJ",
            "images": [],
            "is_externally_hosted": null,
            "languages": ["en"],
            "media_type": "audio",
            "name": "show",
            "publisher": "publisher",
        },
        "type": "episode",
    }))
    .expect("valid episode json");
    rspotify::model::PlayableItem::Episode(episode)
}
