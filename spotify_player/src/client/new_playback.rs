//! FORK-owned: what `handle_new_playback_event` in `mod.rs` does for a new playback.
//!
//! - [`new_playback_cover`] (pure): where the cover image comes from and where it is
//!   cached, or that there is none (e.g. a local file), in which case the playback is
//!   still notified, without an icon.
//! - `AppClient::notify_new_playback_if_enabled` (feature `notify`): upstream's rules for
//!   whether a new playback gets a desktop notification (`enable_notify`, and
//!   `notify_streaming_only` with `streaming`), shared by the cover and cover-less paths.

use std::path::{Path, PathBuf};

use rspotify::model::PlayableItem;
use rspotify::prelude::Id;

/// What `handle_new_playback_event` does about the cover image of a new playback.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum NewPlaybackCover<'a> {
    /// Fetch the cover from `url`, cache it at `path`, and show it in the notification.
    Cover { url: &'a str, path: PathBuf },
    /// No cover can be fetched (no image URL, or no album id to name the cache file):
    /// notify without an image.
    NoCover,
    /// Not a track or episode: neither fetch a cover nor notify.
    Skip,
}

/// Decide how to handle the cover of `item`; cover files go in `cache_folder/image`.
pub(super) fn new_playback_cover<'a>(
    item: &'a PlayableItem,
    cache_folder: &Path,
) -> NewPlaybackCover<'a> {
    // Upstream names the cache file `{album}-{album artist}-cover-{album id[..6]}.jpg` for a
    // track and `{show}-{publisher}-cover-{show id[..6]}.jpg` for an episode.
    let (url, filename) = match item {
        PlayableItem::Track(track) => {
            let (Some(url), Some(album_id)) = (
                crate::utils::get_track_album_image_url(track),
                track.album.id.as_ref(),
            ) else {
                return NewPlaybackCover::NoCover;
            };
            // Upstream unwraps `artists.first()` here and panics on artist-less albums.
            let album_artist = track.album.artists.first().map_or("", |a| a.name.as_str());
            let filename = format!(
                "{}-{}-cover-{}.jpg",
                track.album.name,
                album_artist,
                &album_id.id()[..6]
            );
            (url, filename)
        }
        PlayableItem::Episode(episode) => {
            let Some(url) = crate::utils::get_episode_show_image_url(episode) else {
                return NewPlaybackCover::NoCover;
            };
            #[allow(deprecated)]
            let filename = format!(
                "{}-{}-cover-{}.jpg",
                episode.show.name,
                episode.show.publisher,
                &episode.show.id.id()[..6]
            );
            (url, filename)
        }
        PlayableItem::Unknown(_) => return NewPlaybackCover::Skip,
    };
    // remove invalid characters from the file's name
    let path = cache_folder.join("image").join(filename.replace('/', ""));
    NewPlaybackCover::Cover { url, path }
}

#[cfg(feature = "notify")]
impl super::AppClient {
    /// Show a desktop notification for `item` if the config enables one, with the cover at
    /// `cover` as its icon when given. Upstream's enable checks, moved here so the cover-less
    /// path in `handle_new_playback_event` shares them.
    #[cfg_attr(not(feature = "streaming"), allow(clippy::unused_self))]
    pub(super) fn notify_new_playback_if_enabled(
        &self,
        item: &PlayableItem,
        cover: Option<&Path>,
    ) -> anyhow::Result<()> {
        let configs = crate::config::get_config();
        #[cfg(feature = "streaming")]
        let enabled = configs.app_config.enable_notify
            && (!configs.app_config.notify_streaming_only || self.stream_conn.lock().is_some());
        #[cfg(not(feature = "streaming"))]
        let enabled = configs.app_config.enable_notify;
        if enabled {
            Self::notify_new_playback(item, cover)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use rspotify::model::PlayableItem;

    use super::{new_playback_cover, NewPlaybackCover};
    use crate::state::test_support::track;

    /// A Spotify track on album `"album"` by `"artist"`, with one cover image.
    fn track_with_cover() -> PlayableItem {
        track_with_cover_and_album_id(Some("4aawyAB9vmqN3uQ7FjRGTy"))
    }

    /// Like [`track_with_cover`], with album id `album_id`.
    fn track_with_cover_and_album_id(album_id: Option<&str>) -> PlayableItem {
        let track = serde_json::from_value(serde_json::json!({
            "album": {
                "album_type": null, "external_urls": {}, "href": null,
                "artists": [{"external_urls": {}, "name": "artist"}],
                "id": album_id,
                "images": [{"url": "https://i.scdn.co/image/cover", "height": 640, "width": 640}],
                "name": "album",
            },
            "artists": [],
            "disc_number": 1,
            "duration_ms": 180_000,
            "explicit": false,
            "external_urls": {},
            "href": null,
            "id": "4uLU6hMCjMI75M1A2tKUQC",
            "is_local": false,
            "name": "track",
            "preview_url": null,
            "track_number": 1,
            "type": "track",
        }))
        .expect("valid track json");
        PlayableItem::Track(track)
    }

    /// An episode of show `"show"` by `"publisher"`, with the show's `images`.
    fn episode(show_images: &serde_json::Value) -> PlayableItem {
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
            "name": "episode",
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
                "images": show_images,
                "is_externally_hosted": null,
                "languages": ["en"],
                "media_type": "audio",
                "name": "show",
                "publisher": "publisher",
            },
            "type": "episode",
        }))
        .expect("valid episode json");
        PlayableItem::Episode(episode)
    }

    #[test]
    fn track_with_cover_fetches_it_into_the_image_cache() {
        let item = track_with_cover();

        assert_eq!(
            new_playback_cover(&item, Path::new("/cache")),
            NewPlaybackCover::Cover {
                url: "https://i.scdn.co/image/cover",
                path: Path::new("/cache/image/album-artist-cover-4aawyA.jpg").to_path_buf(),
            }
        );
    }

    #[test]
    fn local_track_is_notified_without_a_cover() {
        let item = track("local track", None);

        assert_eq!(
            new_playback_cover(&item, Path::new("/cache")),
            NewPlaybackCover::NoCover
        );
    }

    /// Pins current behaviour: the cache filename needs the album id, so a track with a cover
    /// URL but no album id is notified without a cover rather than fetching it.
    #[test]
    fn track_with_cover_but_no_album_id_is_notified_without_a_cover() {
        let item = track_with_cover_and_album_id(None);

        assert_eq!(
            new_playback_cover(&item, Path::new("/cache")),
            NewPlaybackCover::NoCover
        );
    }

    #[test]
    fn episode_with_show_image_fetches_it_into_the_image_cache() {
        let item = episode(&serde_json::json!([
            {"url": "https://i.scdn.co/image/show", "height": 640, "width": 640}
        ]));

        assert_eq!(
            new_playback_cover(&item, Path::new("/cache")),
            NewPlaybackCover::Cover {
                url: "https://i.scdn.co/image/show",
                path: Path::new("/cache/image/show-publisher-cover-38bS44.jpg").to_path_buf(),
            }
        );
    }

    #[test]
    fn episode_without_show_image_is_notified_without_a_cover() {
        let item = episode(&serde_json::json!([]));

        assert_eq!(
            new_playback_cover(&item, Path::new("/cache")),
            NewPlaybackCover::NoCover
        );
    }

    #[test]
    fn unknown_item_is_skipped() {
        let item = PlayableItem::Unknown(serde_json::json!({"type": "chapter"}));

        assert_eq!(
            new_playback_cover(&item, Path::new("/cache")),
            NewPlaybackCover::Skip
        );
    }
}
