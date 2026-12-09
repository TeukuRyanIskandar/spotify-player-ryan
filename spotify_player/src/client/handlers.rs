use std::time::{Duration, Instant};

use anyhow::Context;
use rspotify::model::Id;
use tracing::Instrument;

use crate::{
    config,
    state::{ContextId, ContextPageType, ContextPageUIState, PageState, PlayableId, SharedState},
};

use crate::utils::map_join;

use super::ClientRequest;

struct PlayerEventHandlerState {
    ended_playable_uri: Option<String>,
    last_get_context: Instant,
    last_playback_refresh: Instant,
    last_queue_refresh: Option<(String, Instant)>,
}

/// starts the client's request handler
pub async fn start_client_handler(
    state: &SharedState,
    client: &super::AppClient,
    client_sub: &flume::Receiver<ClientRequest>,
) {
    while let Ok(request) = client_sub.recv_async().await {
        let state = state.clone();
        let client = client.clone();
        let span = tracing::info_span!("client_request", request = ?request);

        tokio::task::spawn(
            async move {
                if let Err(err) = client.handle_request(&state, request).await {
                    tracing::error!("Failed to handle client request: {err:#}");
                }
            }
            .instrument(span),
        );
    }
}

/// Interval between background session-validity checks.
const SESSION_CHECK_INTERVAL: Duration = Duration::from_secs(1);
const CONTEXT_REFRESH_THROTTLE: Duration = Duration::from_secs(5);
const QUEUE_REFRESH_THROTTLE: Duration = Duration::from_secs(5);

pub async fn start_session_watcher(state: SharedState, client: super::AppClient) {
    let mut interval = tokio::time::interval(SESSION_CHECK_INTERVAL);
    // If a check ever runs long (e.g. a slow reconnect), skip missed ticks
    // rather than firing them back-to-back.
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        interval.tick().await;
        if let Err(err) = client.check_valid_session(&state).await {
            tracing::error!("Failed to check/reconnect the client's session: {err:#}");
        }
    }
}

fn handle_playback_change_event(
    state: &SharedState,
    client_pub: &flume::Sender<ClientRequest>,
    handler_state: &mut PlayerEventHandlerState,
) -> anyhow::Result<()> {
    let player = state.player.read();
    let Some(playback) = player.buffered_playback.as_ref() else {
        return Ok(());
    };
    // `id` is `None` for local files: they have no Spotify id, so they get a
    // synthetic end-detection key and skip the queue-head check below.
    // FORK: upstream unwraps the track id and panics on local files; keep unless upstream
    // handles id-less tracks.
    let (id, playable_uri, duration) = match player.currently_playing() {
        Some(rspotify::model::PlayableItem::Track(track)) => {
            let id = track.id.clone().map(PlayableId::Track);
            let uri = id.as_ref().map_or_else(
                || format!("local:{}:{}", track.name, track.duration.num_milliseconds()),
                PlayableId::uri,
            );
            (id, uri, track.duration)
        }
        Some(rspotify::model::PlayableItem::Episode(episode)) => {
            let id = PlayableId::Episode(episode.id.clone());
            let uri = id.uri();
            (Some(id), uri, episode.duration)
        }
        _ => return Ok(()),
    };

    let playback_ended = player
        .playback_progress()
        .is_some_and(|progress| progress >= duration && playback.is_playing);
    if playback_ended && handler_state.ended_playable_uri.as_deref() != Some(&playable_uri) {
        client_pub.send(ClientRequest::GetCurrentPlayback)?;
        handler_state.ended_playable_uri = Some(playable_uri.clone());
    } else if !playback_ended {
        handler_state.ended_playable_uri = None;
    }

    // A local track can't be matched against the queue head, so don't refresh the queue for it.
    let Some(id) = id else {
        return Ok(());
    };

    // FORK: upstream unwraps the queue head's id and panics on local files; keep unless
    // upstream handles id-less queue items.
    let queue_needs_refresh = player.queue.as_ref().is_none_or(|queue| {
        queue
            .currently_playing
            .as_ref()
            .is_none_or(|queue_item| queue_item.id().is_none_or(|queue_id| queue_id != id))
    });
    if queue_needs_refresh {
        let should_refresh =
            handler_state
                .last_queue_refresh
                .as_ref()
                .is_none_or(|(last_uri, timer)| {
                    last_uri != &playable_uri || timer.elapsed() >= QUEUE_REFRESH_THROTTLE
                });
        if should_refresh {
            handler_state.last_queue_refresh = Some((playable_uri, Instant::now()));
            client_pub.send(ClientRequest::GetCurrentUserQueue)?;
        }
    } else if !queue_needs_refresh {
        handler_state.last_queue_refresh = None;
    }

    Ok(())
}

fn handle_page_change_event(
    state: &SharedState,
    client_pub: &flume::Sender<ClientRequest>,
    handler_state: &mut PlayerEventHandlerState,
) -> anyhow::Result<()> {
    match state.ui.lock().current_page_mut() {
        PageState::Context {
            id,
            context_page_type,
            state: page_state,
        } => {
            let expected_id = match context_page_type {
                ContextPageType::Browsing(context_id) => Some(context_id.clone()),
                ContextPageType::CurrentPlaying => state.player.read().playing_context_id(),
            };

            let new_id = if *id == expected_id {
                false
            } else {
                // update the context state and request new data when moving to a new context page
                tracing::info!("Current context ID ({:?}) is different from the expected ID ({:?}), update the context state", id, expected_id);

                *id = expected_id;

                // update the UI page state based on the context's type
                match id {
                    Some(id) => {
                        *page_state = Some(match id {
                            ContextId::Album(_) => ContextPageUIState::new_album(),
                            ContextId::Artist(_) => ContextPageUIState::new_artist(),
                            ContextId::Playlist(_) => ContextPageUIState::new_playlist(),
                            ContextId::Tracks(_) => ContextPageUIState::new_tracks(),
                            ContextId::Show(_) => ContextPageUIState::new_show(),
                        });
                    }
                    None => {
                        *page_state = None;
                    }
                }
                true
            };

            // request new context's data if not found in memory
            // To avoid making too many requests, only request if context id is changed
            // or it's been a while since the last request.
            if let Some(id) = id {
                if !matches!(id, ContextId::Tracks(_))
                    && !state.data.read().caches.context.contains_key(&id.uri())
                    && (new_id
                        || handler_state.last_get_context.elapsed() > CONTEXT_REFRESH_THROTTLE)
                {
                    client_pub.send(ClientRequest::GetContext(id.clone()))?;
                    handler_state.last_get_context = Instant::now();
                }
            }
        }

        PageState::Lyrics {
            track_uri,
            track,
            artists,
        } => {
            if let Some(rspotify::model::PlayableItem::Track(current_track)) =
                state.player.read().currently_playing()
            {
                if current_track.name != *track {
                    if let Some(id) = &current_track.id {
                        tracing::info!("Currently playing track \"{}\" is different from the track \"{track}\" shown up in the lyrics page. Fetching new track's lyrics...", current_track.name);
                        track.clone_from(&current_track.name);
                        *artists = map_join(&current_track.artists, |a| &a.name, ", ");
                        *track_uri = id.uri();
                        client_pub.send(ClientRequest::GetLyrics {
                            track_id: id.clone_static(),
                        })?;
                    }
                }
            }
        }
        _ => {}
    }

    Ok(())
}

fn handle_player_event(
    state: &SharedState,
    client_pub: &flume::Sender<ClientRequest>,
    handler_state: &mut PlayerEventHandlerState,
) -> anyhow::Result<()> {
    handle_page_change_event(state, client_pub, handler_state)
        .context("handle page change event")?;
    handle_playback_change_event(state, client_pub, handler_state)
        .context("handle playback change event")?;

    Ok(())
}

/// Starts event watcher listening to events and making update requests to the client if needed
pub fn start_player_event_watcher(state: &SharedState, client_pub: &flume::Sender<ClientRequest>) {
    let configs = config::get_config();

    let refresh_duration = Duration::from_millis(100);
    let playback_refresh_duration =
        Duration::from_millis(configs.app_config.playback_refresh_duration_in_ms);
    let mut handler_state = PlayerEventHandlerState {
        last_get_context: Instant::now(),
        last_playback_refresh: Instant::now(),
        ended_playable_uri: None,
        last_queue_refresh: None,
    };

    loop {
        // periodically refresh the playback state (if enabled in config)
        if configs.app_config.playback_refresh_duration_in_ms > 0
            && handler_state.last_playback_refresh.elapsed() >= playback_refresh_duration
        {
            client_pub
                .send(ClientRequest::GetCurrentPlayback)
                .unwrap_or_default();
            handler_state.last_playback_refresh = Instant::now();
        }

        if let Err(err) = handle_player_event(state, client_pub, &mut handler_state) {
            tracing::error!("Encounter error when handling player event: {err:#}");
        }

        std::thread::sleep(refresh_duration);
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::Arc, time::Instant};

    use super::{handle_playback_change_event, ClientRequest, PlayerEventHandlerState};
    use crate::state::{
        AppData, Mutex, PlaybackMetadata, PlayerState, RwLock, SharedState, State, UIState,
    };

    const TRACK_ID: &str = "4uLU6hMCjMI75M1A2tKUQC";

    // TODO(Phase 2a): replace with `State::for_test`.
    fn state_with(player: PlayerState) -> SharedState {
        Arc::new(State {
            ui: Mutex::new(UIState::default()),
            player: RwLock::new(player),
            data: RwLock::new(AppData::new(Path::new("/nonexistent"))),
            is_daemon: false,
            #[cfg(feature = "streaming")]
            vis_bands: None,
            logs: Arc::default(),
        })
    }

    fn handler_state() -> PlayerEventHandlerState {
        PlayerEventHandlerState {
            ended_playable_uri: None,
            last_get_context: Instant::now(),
            last_playback_refresh: Instant::now(),
            last_queue_refresh: None,
        }
    }

    /// A track as the Web API returns it; local files have a `null` id.
    fn track(id: Option<&str>) -> rspotify::model::PlayableItem {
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
            "name": "track",
            "preview_url": null,
            "track_number": 1,
            "type": "track",
        }))
        .expect("valid track json");
        rspotify::model::PlayableItem::Track(track)
    }

    fn player_playing(item: rspotify::model::PlayableItem) -> PlayerState {
        let playback = rspotify::model::CurrentPlaybackContext {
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
            progress: Some(chrono::Duration::seconds(10)),
            is_playing: true,
            item: Some(item),
            currently_playing_type: rspotify::model::CurrentlyPlayingType::Track,
            actions: rspotify::model::Actions::default(),
        };
        PlayerState {
            buffered_playback: Some(PlaybackMetadata {
                device_name: "device".to_string(),
                device_id: Some("device".to_string()),
                volume: Some(50),
                is_playing: true,
                repeat_state: rspotify::model::RepeatState::Off,
                shuffle_state: false,
                mute_state: None,
            }),
            playback: Some(playback),
            playback_last_updated_time: Some(Instant::now()),
            ..PlayerState::default()
        }
    }

    #[test]
    fn local_track_mid_play_sends_no_requests() {
        let state = state_with(player_playing(track(None)));
        let (client_pub, client_sub) = flume::unbounded();

        handle_playback_change_event(&state, &client_pub, &mut handler_state()).expect("handled");

        assert!(client_sub.is_empty());
    }

    #[test]
    fn ended_local_track_refreshes_playback_once() {
        let mut player = player_playing(track(None));
        if let Some(playback) = player.playback.as_mut() {
            playback.progress = Some(chrono::Duration::seconds(180));
        }
        let state = state_with(player);
        let (client_pub, client_sub) = flume::unbounded();
        let mut handler_state = handler_state();

        handle_playback_change_event(&state, &client_pub, &mut handler_state).expect("handled");
        handle_playback_change_event(&state, &client_pub, &mut handler_state).expect("handled");

        assert!(matches!(
            client_sub.try_recv(),
            Ok(ClientRequest::GetCurrentPlayback)
        ));
        assert!(client_sub.is_empty());
    }

    #[test]
    fn queue_head_without_id_triggers_queue_refresh() {
        let mut player = player_playing(track(Some(TRACK_ID)));
        player.queue = Some(rspotify::model::CurrentUserQueue {
            currently_playing: Some(track(None)),
            queue: vec![],
        });
        let state = state_with(player);
        let (client_pub, client_sub) = flume::unbounded();

        handle_playback_change_event(&state, &client_pub, &mut handler_state()).expect("handled");

        assert!(matches!(
            client_sub.try_recv(),
            Ok(ClientRequest::GetCurrentUserQueue)
        ));
    }
}
