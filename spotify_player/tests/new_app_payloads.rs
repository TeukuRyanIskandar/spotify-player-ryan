//! Regression tests for Web API payloads as Spotify returns them to newly
//! created developer apps, which omit fields older apps still receive
//! (album `genres`, track/album `external_ids`, episode `language`).
//! See ramsayleung/rspotify#550.

use rspotify::model::{
    CurrentPlaybackContext, CurrentUserQueue, CursorPageFullArtists, FullAlbum, FullArtist,
    FullEpisode, FullShow, FullTrack, Page, PlayableItem, PrivateUser, SavedAlbum, SavedTrack,
    SearchMultipleResult, Show, SimplifiedAlbum, SimplifiedEpisode, SimplifiedShow,
};
use serde_json::{json, Value};

#[track_caller]
fn check<T: serde::de::DeserializeOwned>(name: &str, v: Value) -> T {
    match serde_json::from_value::<T>(v) {
        Ok(parsed) => parsed,
        Err(e) => panic!("failed to deserialize {name}: {e}"),
    }
}

fn without(mut v: Value, field: &str) -> Value {
    v.as_object_mut()
        .expect("fixture is a JSON object")
        .remove(field);
    v
}

fn simple_artist() -> Value {
    json!({"external_urls":{"spotify":"x"},"href":"h","id":"0OdUWJ0sBjDrqHygGUXeCF","name":"A","type":"artist","uri":"spotify:artist:0OdUWJ0sBjDrqHygGUXeCF"})
}

fn simple_album() -> Value {
    json!({"album_type":"album","total_tracks":1,"external_urls":{},"href":"h","id":"4aawyAB9vmqN3uQ7FjRGTy","images":[],"name":"Al","release_date":"2020","release_date_precision":"year","type":"album","uri":"spotify:album:4aawyAB9vmqN3uQ7FjRGTy","artists":[simple_artist()]})
}

fn simple_track() -> Value {
    json!({"artists":[simple_artist()],"disc_number":1,"duration_ms":1000,"explicit":false,"external_urls":{},"href":"h","id":"6t7WriKgVszATnrdBKSUAf","is_local":false,"is_playable":true,"name":"T","preview_url":null,"track_number":1,"type":"track","uri":"spotify:track:6t7WriKgVszATnrdBKSUAf"})
}

fn page(items: &[Value]) -> Value {
    let n = items.len();
    json!({"href":"h","items":items,"limit":20,"next":null,"offset":0,"previous":null,"total":n})
}

/// Full album per current docs: no `genres`, `popularity`, `label`,
/// `available_markets` or `album_group`.
fn full_album() -> Value {
    let mut a = simple_album();
    a["copyrights"] = json!([{"text":"c","type":"C"}]);
    a["external_ids"] = json!({"upc":"1"});
    a["tracks"] = page(&[simple_track()]);
    a
}

fn full_track() -> Value {
    let mut t = simple_track();
    t["album"] = simple_album();
    t["external_ids"] = json!({"isrc":"x"});
    t
}

fn simple_show() -> Value {
    json!({"copyrights":[],"description":"d","html_description":"d","explicit":false,"external_urls":{},"href":"h","id":"38bS44xjbVVZ3No3ByF1dJ","images":[],"is_externally_hosted":false,"languages":["en"],"media_type":"audio","name":"S","type":"show","uri":"spotify:show:38bS44xjbVVZ3No3ByF1dJ","total_episodes":1})
}

/// Episode per current docs: has `languages`, no `language`.
fn simple_episode() -> Value {
    json!({"audio_preview_url":null,"description":"d","html_description":"d","duration_ms":1000,"explicit":false,"external_urls":{},"href":"h","id":"512ojhOuo1ktJprKbVcKyQ","images":[],"is_externally_hosted":false,"is_playable":true,"languages":["en"],"name":"E","release_date":"2020-01-01","release_date_precision":"day","type":"episode","uri":"spotify:episode:512ojhOuo1ktJprKbVcKyQ"})
}

fn full_episode() -> Value {
    let mut e = simple_episode();
    e["show"] = simple_show();
    e
}

fn full_artist() -> Value {
    let mut a = simple_artist();
    a["images"] = json!([]);
    a
}

#[test]
fn full_album_without_genres() {
    check::<FullAlbum>("FullAlbum (GET albums/{id})", full_album());
}

#[test]
fn full_album_without_external_ids() {
    let a = check::<FullAlbum>(
        "FullAlbum w/o external_ids",
        without(full_album(), "external_ids"),
    );
    assert!(a.external_ids.is_empty());
}

#[test]
fn full_album_with_genres_control() {
    let mut a = full_album();
    a["genres"] = json!([]);
    check::<FullAlbum>("FullAlbum + genres (control)", a);
}

#[test]
fn saved_albums_without_genres() {
    check::<Page<SavedAlbum>>(
        "Page<SavedAlbum> (GET me/albums)",
        page(&[json!({"added_at":"2020-01-01T00:00:00Z","album":full_album()})]),
    );
}

#[test]
fn simplified_album() {
    check::<SimplifiedAlbum>("SimplifiedAlbum", simple_album());
}

#[test]
fn full_track_with_external_ids() {
    check::<FullTrack>("FullTrack", full_track());
}

#[test]
fn full_track_without_external_ids() {
    let t = check::<FullTrack>(
        "FullTrack w/o external_ids",
        without(full_track(), "external_ids"),
    );
    assert!(t.external_ids.is_empty());
}

#[test]
fn playable_track_without_external_ids_is_track() {
    let item = check::<PlayableItem>(
        "PlayableItem track w/o external_ids (GET me/player)",
        without(full_track(), "external_ids"),
    );
    assert!(
        matches!(item, PlayableItem::Track(_)),
        "expected Track, got {item:?}"
    );
}

#[test]
fn saved_tracks() {
    check::<Page<SavedTrack>>(
        "Page<SavedTrack> (GET me/tracks)",
        page(&[json!({"added_at":"2020-01-01T00:00:00Z","track":full_track()})]),
    );
}

#[test]
fn full_artist_without_followers_genres_popularity() {
    check::<FullArtist>("FullArtist", full_artist());
}

#[test]
fn simplified_show_without_publisher_available_markets() {
    check::<SimplifiedShow>("SimplifiedShow", simple_show());
}

#[test]
fn saved_shows() {
    check::<Page<Show>>(
        "Page<Show> (GET me/shows)",
        page(&[json!({"added_at":"2020-01-01T00:00:00Z","show":simple_show()})]),
    );
}

#[test]
fn full_show() {
    let mut s = simple_show();
    s["episodes"] = page(&[simple_episode()]);
    check::<FullShow>("FullShow (GET shows/{id})", s);
}

#[test]
fn full_show_empty_episodes() {
    let mut s = simple_show();
    s["episodes"] = page(&[]);
    check::<FullShow>("FullShow, no episodes", s);
}

#[test]
fn simplified_episode_without_language() {
    check::<SimplifiedEpisode>("SimplifiedEpisode", simple_episode());
}

#[test]
fn simplified_episode_with_language_control() {
    let mut e = simple_episode();
    e["language"] = json!("en");
    check::<SimplifiedEpisode>("SimplifiedEpisode + language (control)", e);
}

#[test]
fn simplified_episode_with_null_is_externally_hosted() {
    let mut e = simple_episode();
    e["is_externally_hosted"] = Value::Null;
    let e = check::<SimplifiedEpisode>("SimplifiedEpisode is_externally_hosted: null", e);
    assert!(!e.is_externally_hosted);
}

#[test]
fn full_episode_without_language() {
    check::<FullEpisode>("FullEpisode", full_episode());
}

#[test]
fn search_episodes() {
    check::<SearchMultipleResult>(
        "SearchMultipleResult episodes (GET search)",
        json!({"episodes": page(&[simple_episode()])}),
    );
}

#[test]
fn search_all_but_episodes() {
    check::<SearchMultipleResult>(
        "SearchMultipleResult tracks/albums/artists/shows",
        json!({
            "tracks": page(&[full_track()]),
            "albums": page(&[simple_album()]),
            "artists": page(&[full_artist()]),
            "shows": page(&[simple_show()]),
        }),
    );
}

#[test]
fn private_user_without_optional_fields() {
    check::<PrivateUser>(
        "PrivateUser w/o country/email/product/explicit_content/followers",
        json!({"display_name":"u","external_urls":{},"href":"h","id":"u","images":[],"type":"user","uri":"spotify:user:u"}),
    );
}

#[test]
fn queue_with_episode() {
    let q = check::<CurrentUserQueue>(
        "CurrentUserQueue with episode",
        json!({"currently_playing": full_episode(), "queue": [full_track()]}),
    );
    assert!(
        matches!(q.currently_playing, Some(PlayableItem::Episode(_))),
        "expected Episode, got {:?}",
        q.currently_playing
    );
}

#[test]
fn followed_artists() {
    check::<CursorPageFullArtists>(
        "CursorPageFullArtists (GET me/following)",
        json!({"artists":{"href":"h","items":[full_artist()],"limit":20,"next":null,"cursors":{"after":null},"total":1}}),
    );
}

#[test]
fn current_playback_with_episode_without_language() {
    let p = check::<CurrentPlaybackContext>(
        "CurrentPlaybackContext with episode w/o language (GET me/player)",
        json!({
            "device": {"id":"d","is_active":true,"is_private_session":false,"is_restricted":false,"name":"D","type":"Computer","volume_percent":50},
            "repeat_state": "off",
            "shuffle_state": false,
            "context": null,
            "timestamp": 1_700_000_000_000_i64,
            "progress_ms": 1000,
            "is_playing": true,
            "item": full_episode(),
            "currently_playing_type": "episode",
            "actions": {"disallows": {"resuming": true}},
        }),
    );
    assert!(
        matches!(p.item, Some(PlayableItem::Episode(_))),
        "expected Episode, got {:?}",
        p.item
    );
}
