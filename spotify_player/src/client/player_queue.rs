//! FORK-owned: handles `PlayerRequest`s one at a time so each request plans against the
//! buffered playback left by the previous one instead of racing it.

use std::{any::Any, future::Future, panic::AssertUnwindSafe};

use anyhow::Result;
use futures::FutureExt as _;
use rspotify::prelude::OAuthClient as _;
use tracing::Instrument;

use super::player_plan::{self, BufferUpdate, PlayerApiCall};
use super::PlayerRequest;
use crate::state::{PlaybackMetadata, SharedState};

/// Issues the Spotify player API calls a `player_plan::Plan` asks for.
pub trait PlayerApi: Sync {
    fn execute(
        &self,
        call: PlayerApiCall,
        device_id: Option<&str>,
    ) -> impl Future<Output = Result<()>> + Send;
}

impl PlayerApi for super::AppClient {
    async fn execute(&self, call: PlayerApiCall, device_id: Option<&str>) -> Result<()> {
        match call {
            PlayerApiCall::Next => self.next_track(device_id).await?,
            PlayerApiCall::Previous => self.previous_track(device_id).await?,
            PlayerApiCall::Resume => self.resume_playback(device_id, None).await?,
            PlayerApiCall::Pause => self.pause_playback(device_id).await?,
            PlayerApiCall::Seek(position) => self.seek_track(position, device_id).await?,
            PlayerApiCall::Repeat(state) => self.repeat(state, device_id).await?,
            PlayerApiCall::Shuffle(state) => self.shuffle(state, device_id).await?,
            PlayerApiCall::Volume(volume) => self.volume(volume, device_id).await?,
            PlayerApiCall::Transfer {
                device_id: target,
                force_play,
            } => {
                self.transfer_playback(&target, Some(force_play)).await?;
                tracing::info!("Transferred playback to device with id={target}");
            }
            PlayerApiCall::Start(playback) => self.start_playback(playback, device_id).await?,
        }
        Ok(())
    }
}

/// Plans `request` against `playback`, issues its calls in order, and returns how the
/// buffered playback should change. Stops at the first failed call.
pub async fn execute_player_request<A: PlayerApi>(
    api: &A,
    request: PlayerRequest,
    playback: Option<&PlaybackMetadata>,
) -> Result<BufferUpdate> {
    let plan = player_plan::plan(request, playback)?;
    for call in plan.calls {
        api.execute(call, plan.device_id.as_deref()).await?;
    }
    Ok(plan.buffer)
}

/// Handles `requests` sequentially until the channel closes, calling `on_handled` after
/// every request, whether it succeeds, fails or panics. Failures and panics are logged and
/// the queue moves on.
pub async fn run_player_queue<A: PlayerApi>(
    api: &A,
    state: &SharedState,
    requests: &flume::Receiver<PlayerRequest>,
    on_handled: impl Fn(),
) {
    while let Ok(request) = requests.recv_async().await {
        let span = tracing::info_span!("player_request", request = ?request);
        // A panic is caught here rather than by spawning a task per request, because each
        // request must finish before the next one plans against the buffer. No lock is held
        // across an API call, so a panic cannot leave the optimistic snapshot half-written.
        let handled = AssertUnwindSafe(handle_player_request(api, state, request))
            .catch_unwind()
            .instrument(span)
            .await;
        match handled {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::error!("Failed to handle player request: {err:#}"),
            Err(panic) => {
                tracing::error!("Player request panicked: {}", panic_message(panic.as_ref()));
            }
        }
        // Refresh after success, failure and panic alike: a failure or panic may come after
        // an earlier API call took effect, and refreshing after a planning failure (e.g. no
        // device) also lets a device be rediscovered after a transfer.
        on_handled();
    }
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    if let Some(message) = panic.downcast_ref::<&str>() {
        message
    } else if let Some(message) = panic.downcast_ref::<String>() {
        message
    } else {
        "unknown panic payload"
    }
}

async fn handle_player_request<A: PlayerApi>(
    api: &A,
    state: &SharedState,
    request: PlayerRequest,
) -> Result<()> {
    let playback = state.player.read().optimistic().cloned();
    let update = execute_player_request(api, request, playback.as_ref()).await?;
    // Applied to the snapshot as it is *now*, so fields written concurrently (e.g.
    // `is_playing` from the integrated player) survive.
    state.player.write().apply_buffer_update(update);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use rspotify::model::RepeatState;

    use super::*;
    use crate::state::{test_support::playback_context, AppData, PlayerState, State, UIState};

    type Hook = Box<dyn Fn(&PlayerApiCall) + Send + Sync>;

    /// Records every call; `hook` runs mid-call to simulate concurrent state writers.
    #[derive(Default)]
    struct RecordingApi {
        calls: Mutex<Vec<(PlayerApiCall, Option<String>)>>,
        hook: Option<Hook>,
    }

    impl RecordingApi {
        fn with_hook(hook: impl Fn(&PlayerApiCall) + Send + Sync + 'static) -> Self {
            Self {
                calls: Mutex::default(),
                hook: Some(Box::new(hook)),
            }
        }

        fn calls(&self) -> Vec<(PlayerApiCall, Option<String>)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl PlayerApi for RecordingApi {
        async fn execute(&self, call: PlayerApiCall, device_id: Option<&str>) -> Result<()> {
            // Yield like a network call would, so concurrent requests interleave.
            tokio::task::yield_now().await;
            if let Some(hook) = &self.hook {
                hook(&call);
            }
            self.calls
                .lock()
                .unwrap()
                .push((call, device_id.map(str::to_string)));
            tokio::task::yield_now().await;
            Ok(())
        }
    }

    /// Fails the second call of a request, after the first one took effect.
    #[derive(Default)]
    struct FailsSecondCallApi {
        calls: Mutex<Vec<PlayerApiCall>>,
    }

    impl PlayerApi for FailsSecondCallApi {
        async fn execute(&self, call: PlayerApiCall, _device_id: Option<&str>) -> Result<()> {
            tokio::task::yield_now().await;
            let mut calls = self.calls.lock().unwrap();
            calls.push(call);
            anyhow::ensure!(calls.len() < 2, "simulated failure of the second call");
            Ok(())
        }
    }

    fn playing() -> PlaybackMetadata {
        PlaybackMetadata {
            device_name: "speaker".to_string(),
            device_id: Some("dev-1".to_string()),
            volume: Some(40),
            is_playing: true,
            repeat_state: RepeatState::Off,
            shuffle_state: false,
            mute_state: None,
        }
    }

    /// A state whose remote playback, and so its optimistic snapshot, matches `playback`
    /// (whose `mute_state` must be `None`: Spotify doesn't report it).
    fn state_with(playback: Option<PlaybackMetadata>) -> SharedState {
        let mut player = PlayerState::default();
        let remote = playback.map(|p| {
            assert_eq!(p.mute_state, None);
            let mut remote = playback_context(p.is_playing, None, None);
            remote.device.name = p.device_name;
            remote.device.id = p.device_id;
            remote.device.volume_percent = p.volume;
            remote.repeat_state = p.repeat_state;
            remote.shuffle_state = p.shuffle_state;
            remote
        });
        let _ = player.set_remote_playback(remote, true);
        Arc::new(State::for_test(
            UIState::default(),
            player,
            AppData::empty(),
        ))
    }

    fn buffered(state: &SharedState) -> Option<PlaybackMetadata> {
        state.player.read().optimistic().cloned()
    }

    /// Queues `requests` back-to-back and runs the queue until it drains; returns how many
    /// times `on_handled` was called.
    async fn run(api: &impl PlayerApi, state: &SharedState, requests: Vec<PlayerRequest>) -> usize {
        let (tx, rx) = flume::unbounded();
        for request in requests {
            tx.send(request).unwrap();
        }
        drop(tx);
        let handled = std::cell::Cell::new(0);
        run_player_queue(api, state, &rx, || handled.set(handled.get() + 1)).await;
        handled.get()
    }

    #[tokio::test]
    async fn back_to_back_toggles_pause_then_resume() {
        let state = state_with(Some(playing()));
        let api = RecordingApi::default();

        let handled = run(
            &api,
            &state,
            vec![PlayerRequest::ResumePause, PlayerRequest::ResumePause],
        )
        .await;

        assert_eq!(handled, 2);
        let calls = api.calls();
        assert!(
            matches!(
                &calls[..],
                [(PlayerApiCall::Pause, Some(a)), (PlayerApiCall::Resume, Some(b))]
                    if a == "dev-1" && b == "dev-1"
            ),
            "{calls:?}"
        );
        assert_eq!(buffered(&state), Some(playing()));
    }

    #[tokio::test]
    async fn volume_then_toggle_mute_remembers_the_new_volume() {
        let state = state_with(Some(playing()));
        let api = RecordingApi::default();

        run(
            &api,
            &state,
            vec![PlayerRequest::Volume(70), PlayerRequest::ToggleMute],
        )
        .await;

        let calls = api.calls();
        assert!(
            matches!(
                &calls[..],
                [
                    (PlayerApiCall::Volume(70), _),
                    (PlayerApiCall::Volume(0), _)
                ]
            ),
            "{calls:?}"
        );
        let playback = buffered(&state).unwrap();
        assert_eq!(playback.volume, Some(70));
        assert_eq!(playback.mute_state, Some(70));
    }

    #[tokio::test]
    async fn back_to_back_volume_changes_accumulate() {
        let state = state_with(Some(playing()));
        let api = RecordingApi::default();

        let offset = |offset| PlayerRequest::VolumeChange { offset };
        run(&api, &state, vec![offset(5), offset(5), offset(5)]).await;

        let calls = api.calls();
        assert!(
            matches!(
                &calls[..],
                [
                    (PlayerApiCall::Volume(45), _),
                    (PlayerApiCall::Volume(50), _),
                    (PlayerApiCall::Volume(55), _)
                ]
            ),
            "{calls:?}"
        );
        assert_eq!(buffered(&state).unwrap().volume, Some(55));
    }

    #[tokio::test]
    async fn concurrent_is_playing_write_survives_a_volume_request() {
        let state = state_with(Some(playing()));
        let api = RecordingApi::with_hook({
            let state = state.clone();
            // What `streaming.rs` does when the integrated player reports a pause.
            move |_| {
                state.player.write().set_playing(false);
            }
        });

        run(&api, &state, vec![PlayerRequest::Volume(70)]).await;

        let playback = buffered(&state).unwrap();
        assert!(!playback.is_playing);
        assert_eq!(playback.volume, Some(70));
    }

    #[tokio::test]
    async fn transfer_clears_the_buffer() {
        let state = state_with(Some(playing()));
        let api = RecordingApi::default();

        run(
            &api,
            &state,
            vec![PlayerRequest::TransferPlayback("dev-2".to_string(), true)],
        )
        .await;

        let calls = api.calls();
        assert!(
            matches!(
                &calls[..],
                [(PlayerApiCall::Transfer { device_id, force_play: true }, None)]
                    if device_id == "dev-2"
            ),
            "{calls:?}"
        );
        assert_eq!(buffered(&state), None);
    }

    #[tokio::test]
    async fn patch_is_dropped_when_the_buffer_is_cleared_mid_request() {
        let state = state_with(Some(playing()));
        let api = RecordingApi::with_hook({
            let state = state.clone();
            // e.g. a reconnect resetting the buffer while the request is in flight.
            move |_| state.player.write().reset_optimistic()
        });

        let handled = run(&api, &state, vec![PlayerRequest::Shuffle]).await;

        assert_eq!(handled, 1);
        assert_eq!(buffered(&state), None);
    }

    #[tokio::test]
    async fn panicking_request_refreshes_playback_and_does_not_stop_the_queue() {
        let state = state_with(Some(playing()));
        let api = RecordingApi::with_hook(|call| {
            if matches!(call, PlayerApiCall::Next) {
                panic!("simulated panic in a player API call");
            }
        });

        let handled = run(
            &api,
            &state,
            vec![PlayerRequest::NextTrack, PlayerRequest::Shuffle],
        )
        .await;

        // The panicked request still refreshes playback: its API call may have run.
        assert_eq!(handled, 2);
        assert!(matches!(
            &api.calls()[..],
            [(PlayerApiCall::Shuffle(true), _)]
        ));
        assert!(buffered(&state).unwrap().shuffle_state);
    }

    #[tokio::test]
    async fn failed_request_does_not_stop_the_queue() {
        let state = state_with(None);
        let api = RecordingApi::default();

        // Without a playback, `NextTrack` fails to plan; the transfer still runs.
        let handled = run(
            &api,
            &state,
            vec![
                PlayerRequest::NextTrack,
                PlayerRequest::TransferPlayback("dev-2".to_string(), false),
            ],
        )
        .await;

        // Both requests refresh playback, the failed one included.
        assert_eq!(handled, 2);
        assert!(matches!(
            &api.calls()[..],
            [(PlayerApiCall::Transfer { .. }, None)]
        ));
    }

    #[tokio::test]
    async fn request_failing_after_an_earlier_call_refreshes_playback() {
        let state = state_with(Some(playing()));
        let api = FailsSecondCallApi::default();

        let handled = run(
            &api,
            &state,
            vec![PlayerRequest::StartPlayback(
                crate::state::Playback::URIs(vec![], None),
                Some(true),
            )],
        )
        .await;

        // `Start` took effect before `Shuffle` failed, so playback must be resynced.
        assert!(matches!(
            &api.calls.lock().unwrap()[..],
            [PlayerApiCall::Start(_), PlayerApiCall::Shuffle(true)]
        ));
        assert_eq!(handled, 1);
    }
}
