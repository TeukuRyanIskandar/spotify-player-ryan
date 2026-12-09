//! FORK-owned: handles `PlayerRequest`s one at a time so each request plans against the
//! optimistic playback left by the previous one instead of racing it.

use std::{any::Any, future::Future, panic::AssertUnwindSafe};

use anyhow::{Context as _, Result};
use futures::FutureExt as _;
use rspotify::model::CurrentUserQueue;
use rspotify::prelude::OAuthClient as _;
use tracing::Instrument;

use super::player_plan::{self, PlayerApiCall};
use super::queue_jump::{self, JumpRefused, SkipRoute};
use super::PlayerRequest;
use crate::state::{OptimisticUpdate, PlaybackMetadata, SharedState};

/// Issues the Spotify player API calls a `player_plan::Plan` asks for, and a Queue Jump's
/// skips on this instance's integrated player.
pub trait PlayerApi: Sync {
    fn execute(
        &self,
        call: PlayerApiCall,
        device_id: Option<&str>,
    ) -> impl Future<Output = Result<()>> + Send;

    /// The device id of this instance's integrated player, if one is running.
    fn integrated_device_id(&self) -> impl Future<Output = Option<String>> + Send {
        async { None }
    }

    /// Skips forward `skips` Playables on the integrated player, stopping at the first failure.
    fn skip_locally(&self, _skips: usize) -> Result<()> {
        anyhow::bail!("no integrated player to skip on")
    }

    /// Fetches the Queue, which a Queue Jump resolves its skips against.
    fn current_queue(&self) -> impl Future<Output = Result<CurrentUserQueue>> + Send {
        async { anyhow::bail!("no Queue to fetch") }
    }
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

    async fn current_queue(&self) -> Result<CurrentUserQueue> {
        Ok(self.current_user_queue().await?)
    }

    #[cfg(feature = "streaming")]
    async fn integrated_device_id(&self) -> Option<String> {
        if self.stream_conn.lock().is_none() {
            return None;
        }
        Some(self.spotify.session().await.device_id().to_string())
    }

    #[cfg(feature = "streaming")]
    fn skip_locally(&self, skips: usize) -> Result<()> {
        let stream_conn = self.stream_conn.lock();
        let spirc = stream_conn
            .as_ref()
            .context("the integrated player has stopped")?;
        for skip in 1..=skips {
            spirc
                .next()
                .with_context(|| format!("skip {skip} of {skips} on the integrated player"))?;
        }
        Ok(())
    }
}

/// Plans `request` against `playback`, issues its calls in order, and returns how the
/// optimistic playback should change. Stops at the first failed call.
///
/// A Queue Jump first fetches the Queue to count its skips, and fails with [`JumpRefused`]
/// when its target is no longer queued or it is too long for the Web API. On the integrated
/// device it skips locally instead.
pub async fn execute_player_request<A: PlayerApi>(
    api: &A,
    request: PlayerRequest,
    playback: Option<&PlaybackMetadata>,
) -> Result<OptimisticUpdate> {
    let plan = match request {
        PlayerRequest::SkipForward {
            target,
            queue_index,
        } => {
            let queue = api.current_queue().await.context("fetch the queue")?;
            let skips = queue_jump::resolve_skips(&queue, &target, queue_index)
                .ok_or(JumpRefused::NotQueued { target })?;
            let plan = player_plan::plan_skips(skips, playback)?;
            let integrated_device_id = api.integrated_device_id().await;
            let route =
                queue_jump::skip_route(plan.device_id.as_deref(), integrated_device_id.as_deref());
            queue_jump::check_skip_limit(route, skips)?;
            if route == SkipRoute::Local {
                api.skip_locally(skips)?;
                return Ok(plan.optimistic);
            }
            plan
        }
        request => player_plan::plan(request, playback)?,
    };
    for call in plan.calls {
        api.execute(call, plan.device_id.as_deref()).await?;
    }
    Ok(plan.optimistic)
}

/// Whether a handled player request ran to the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Succeeded,
    /// It failed or panicked, possibly after some of its calls took effect.
    Failed,
}

/// Handles `requests` sequentially until the channel closes, calling `on_handled` with
/// every request and its outcome after it is handled, whether it succeeds, fails or panics.
/// Failures and panics are logged and the queue moves on. A refused Queue Jump sent nothing,
/// so it is only logged.
pub async fn run_player_queue<A: PlayerApi>(
    api: &A,
    state: &SharedState,
    requests: &flume::Receiver<PlayerRequest>,
    on_handled: impl Fn(&PlayerRequest, Outcome),
) {
    while let Ok(request) = requests.recv_async().await {
        let span = tracing::info_span!("player_request", request = ?request);
        let handled_request = request.clone();
        // A panic is caught here rather than by spawning a task per request, because each
        // request must finish before the next one plans against the optimistic playback. No
        // lock is held across an API call, so a panic cannot leave the optimistic playback
        // half-written.
        let handled = AssertUnwindSafe(handle_player_request(api, state, request))
            .catch_unwind()
            .instrument(span)
            .await;
        let outcome = match handled {
            Ok(Ok(())) => Outcome::Succeeded,
            Ok(Err(err)) if err.is::<JumpRefused>() => {
                // There is no in-app message area, so the refusal goes to the log.
                tracing::warn!("{err:#}");
                continue;
            }
            Ok(Err(err)) => {
                tracing::error!("Failed to handle player request: {err:#}");
                Outcome::Failed
            }
            Err(panic) => {
                tracing::error!("Player request panicked: {}", panic_message(panic.as_ref()));
                Outcome::Failed
            }
        };
        // Refresh after success, failure and panic alike: a failure or panic may come after
        // an earlier API call took effect, and refreshing after a planning failure (e.g. no
        // device) also lets a device be rediscovered after a transfer.
        on_handled(&handled_request, outcome);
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
    let api = StoresQueue { api, state };
    let update = execute_player_request(&api, request, playback.as_ref()).await?;
    // Applied to the snapshot as it is *now*, so fields written concurrently (e.g.
    // `is_playing` from the integrated player) survive.
    state.player.write().apply_optimistic_update(update);
    Ok(())
}

/// `api`, storing every Queue it fetches in `state` (in fetch order), so the Queue page shows
/// the Queue a jump was resolved against even when the jump is refused.
struct StoresQueue<'a, A> {
    api: &'a A,
    state: &'a SharedState,
}

impl<A: PlayerApi> PlayerApi for StoresQueue<'_, A> {
    async fn execute(&self, call: PlayerApiCall, device_id: Option<&str>) -> Result<()> {
        self.api.execute(call, device_id).await
    }

    async fn integrated_device_id(&self) -> Option<String> {
        self.api.integrated_device_id().await
    }

    fn skip_locally(&self, skips: usize) -> Result<()> {
        self.api.skip_locally(skips)
    }

    async fn current_queue(&self) -> Result<CurrentUserQueue> {
        crate::state::fetch_queue(&self.state.player, self.api.current_queue()).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::state::{
        test_support::{episode, playback_context, track},
        AppData, PlayerState, State, UIState,
    };

    type Hook = Box<dyn Fn(&PlayerApiCall) + Send + Sync>;

    /// Records every call; `hook` runs mid-call to simulate concurrent state writers.
    #[derive(Default)]
    struct RecordingApi {
        calls: Mutex<Vec<(PlayerApiCall, Option<String>)>>,
        hook: Option<Hook>,
        integrated_device_id: Option<String>,
        local_skips: Mutex<Vec<usize>>,
        queue: Option<CurrentUserQueue>,
    }

    impl RecordingApi {
        fn with_hook(hook: impl Fn(&PlayerApiCall) + Send + Sync + 'static) -> Self {
            Self {
                hook: Some(Box::new(hook)),
                ..Self::default()
            }
        }

        fn with_integrated_device(id: &str) -> Self {
            Self {
                integrated_device_id: Some(id.to_string()),
                ..Self::default()
            }
        }

        /// Serving `queue` as the fresh Queue.
        fn with_queue(mut self, queue: CurrentUserQueue) -> Self {
            self.queue = Some(queue);
            self
        }

        fn local_skips(&self) -> Vec<usize> {
            self.local_skips.lock().unwrap().clone()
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

        async fn integrated_device_id(&self) -> Option<String> {
            // Yield like the session lookup would.
            tokio::task::yield_now().await;
            self.integrated_device_id.clone()
        }

        fn skip_locally(&self, skips: usize) -> Result<()> {
            self.local_skips.lock().unwrap().push(skips);
            Ok(())
        }

        async fn current_queue(&self) -> Result<CurrentUserQueue> {
            tokio::task::yield_now().await;
            self.queue.clone().context("simulated queue fetch failure")
        }
    }

    /// Integrated device `"dev-1"`, whose local skips fail.
    #[derive(Default)]
    struct FailingLocalSkipsApi {
        calls: Mutex<Vec<PlayerApiCall>>,
    }

    impl PlayerApi for FailingLocalSkipsApi {
        async fn execute(&self, call: PlayerApiCall, _device_id: Option<&str>) -> Result<()> {
            tokio::task::yield_now().await;
            self.calls.lock().unwrap().push(call);
            Ok(())
        }

        async fn integrated_device_id(&self) -> Option<String> {
            tokio::task::yield_now().await;
            Some("dev-1".to_string())
        }

        fn skip_locally(&self, _skips: usize) -> Result<()> {
            anyhow::bail!("simulated integrated player failure")
        }

        async fn current_queue(&self) -> Result<CurrentUserQueue> {
            tokio::task::yield_now().await;
            Ok(queue_with_target_at(2))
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

        async fn current_queue(&self) -> Result<CurrentUserQueue> {
            tokio::task::yield_now().await;
            Ok(queue_with_target_at(4))
        }
    }

    /// A remote playback playing on `"dev-1"` at volume 40.
    fn playing_remote() -> rspotify::model::CurrentPlaybackContext {
        let mut remote = playback_context(true, None, None);
        remote.device.name = "speaker".to_string();
        remote.device.id = Some("dev-1".to_string());
        remote.device.volume_percent = Some(40);
        remote
    }

    /// The optimistic playback a state built from `playing_remote()` starts with.
    fn playing() -> PlaybackMetadata {
        PlaybackMetadata::from_playback(&playing_remote())
    }

    fn state_with(remote: Option<rspotify::model::CurrentPlaybackContext>) -> SharedState {
        let mut player = PlayerState::default();
        player.resync_remote_playback(remote);
        Arc::new(State::for_test(
            UIState::default(),
            player,
            AppData::empty(),
        ))
    }

    fn optimistic(state: &SharedState) -> Option<PlaybackMetadata> {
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
        run_player_queue(api, state, &rx, |_, _| handled.set(handled.get() + 1)).await;
        handled.get()
    }

    #[tokio::test]
    async fn back_to_back_toggles_pause_then_resume() {
        let state = state_with(Some(playing_remote()));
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
        assert_eq!(optimistic(&state), Some(playing()));
    }

    #[tokio::test]
    async fn volume_then_toggle_mute_remembers_the_new_volume() {
        let state = state_with(Some(playing_remote()));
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
        let playback = optimistic(&state).unwrap();
        assert_eq!(playback.volume, Some(70));
        assert_eq!(playback.mute_state, Some(70));
    }

    #[tokio::test]
    async fn back_to_back_volume_changes_accumulate() {
        let state = state_with(Some(playing_remote()));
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
        assert_eq!(optimistic(&state).unwrap().volume, Some(55));
    }

    #[tokio::test]
    async fn concurrent_is_playing_write_survives_a_volume_request() {
        let state = state_with(Some(playing_remote()));
        let api = RecordingApi::with_hook({
            let state = state.clone();
            // What `streaming.rs` does when the integrated player reports a pause.
            move |_| {
                state.player.write().set_playing(false);
            }
        });

        run(&api, &state, vec![PlayerRequest::Volume(70)]).await;

        let playback = optimistic(&state).unwrap();
        assert!(!playback.is_playing);
        assert_eq!(playback.volume, Some(70));
    }

    #[tokio::test]
    async fn transfer_clears_the_optimistic_playback() {
        let state = state_with(Some(playing_remote()));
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
        assert_eq!(optimistic(&state), None);
    }

    #[tokio::test]
    async fn patch_is_dropped_when_the_optimistic_playback_is_cleared_mid_request() {
        let state = state_with(Some(playing_remote()));
        let api = RecordingApi::with_hook({
            let state = state.clone();
            // e.g. a reconnect resetting the optimistic playback while the request is in flight.
            move |_| state.player.write().reset_optimistic()
        });

        let handled = run(&api, &state, vec![PlayerRequest::Shuffle]).await;

        assert_eq!(handled, 1);
        assert_eq!(optimistic(&state), None);
    }

    #[tokio::test]
    async fn panicking_request_refreshes_playback_and_does_not_stop_the_queue() {
        let state = state_with(Some(playing_remote()));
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
        assert!(optimistic(&state).unwrap().shuffle_state);
    }

    const TARGET_ID: &str = "1111111111111111111111";
    const OTHER_ID: &str = "2222222222222222222222";

    /// A Queue with the target at `queue_index`, after Episodes.
    fn queue_with_target_at(queue_index: usize) -> CurrentUserQueue {
        let mut queue: Vec<_> = (0..queue_index).map(|_| episode("hidden")).collect();
        queue.push(track("target", Some(TARGET_ID)));
        CurrentUserQueue {
            currently_playing: None,
            queue,
        }
    }

    /// A Queue Jump to the target, chosen at `queue_index`.
    fn jump(queue_index: usize) -> PlayerRequest {
        PlayerRequest::SkipForward {
            target: crate::state::TrackId::from_id(TARGET_ID).unwrap(),
            queue_index,
        }
    }

    /// An API serving a Queue where a jump to the target takes `skips` skips.
    fn api_with_skips(skips: usize) -> RecordingApi {
        RecordingApi::default().with_queue(queue_with_target_at(skips - 1))
    }

    /// The `on_handled` calls `requests` make, as (is a jump, outcome).
    async fn outcomes(
        api: &impl PlayerApi,
        state: &SharedState,
        requests: Vec<PlayerRequest>,
    ) -> Vec<(bool, Outcome)> {
        let (tx, rx) = flume::unbounded();
        for request in requests {
            tx.send(request).unwrap();
        }
        drop(tx);
        let handled = Mutex::new(vec![]);
        run_player_queue(api, state, &rx, |request, outcome| {
            let is_jump = matches!(request, PlayerRequest::SkipForward { .. });
            handled.lock().unwrap().push((is_jump, outcome));
        })
        .await;
        handled.into_inner().unwrap()
    }

    fn stored_queue_len(state: &SharedState) -> Option<usize> {
        state
            .player
            .read()
            .queue
            .as_ref()
            .map(|queue| queue.queue.len())
    }

    #[tokio::test]
    async fn a_failed_jump_is_handed_on_as_failed() {
        let state = state_with(Some(playing_remote()));

        let handled = outcomes(&FailsSecondCallApi::default(), &state, vec![jump(4)]).await;

        assert_eq!(handled, vec![(true, Outcome::Failed)]);
    }

    #[tokio::test]
    async fn a_jump_that_skipped_is_handed_on_as_succeeded() {
        let state = state_with(Some(playing_remote()));

        let handled = outcomes(&api_with_skips(2), &state, vec![jump(1)]).await;

        assert_eq!(handled, vec![(true, Outcome::Succeeded)]);
    }

    #[tokio::test]
    async fn jump_resolves_its_skips_against_a_fresh_queue_and_stores_it() {
        let state = state_with(Some(playing_remote()));
        // The target was first in the shown Queue; a Track queued since sits ahead of it.
        state.player.write().queue = Some(queue_with_target_at(0));
        let fresh = CurrentUserQueue {
            currently_playing: None,
            queue: vec![
                track("other", Some(OTHER_ID)),
                track("target", Some(TARGET_ID)),
            ],
        };
        let api = RecordingApi::default().with_queue(fresh);

        run(&api, &state, vec![jump(0)]).await;

        let calls = api.calls();
        assert!(
            matches!(
                &calls[..],
                [(PlayerApiCall::Next, _), (PlayerApiCall::Next, _)]
            ),
            "{calls:?}"
        );
        assert_eq!(stored_queue_len(&state), Some(2));
    }

    #[tokio::test]
    async fn jump_to_a_target_no_longer_queued_skips_nothing_but_stores_the_queue() {
        let state = state_with(Some(playing_remote()));
        let fresh = CurrentUserQueue {
            currently_playing: None,
            queue: vec![track("other", Some(OTHER_ID))],
        };
        let api = RecordingApi::default().with_queue(fresh);

        let handled = run(&api, &state, vec![jump(0), PlayerRequest::Shuffle]).await;

        // Only the shuffle is handed on: nothing was sent for the jump.
        assert_eq!(handled, 1);
        assert!(matches!(
            &api.calls()[..],
            [(PlayerApiCall::Shuffle(true), _)]
        ));
        assert_eq!(stored_queue_len(&state), Some(1));
    }

    #[tokio::test]
    async fn jump_whose_queue_fetch_fails_skips_nothing() {
        let state = state_with(Some(playing_remote()));
        let api = RecordingApi::default();

        let handled = outcomes(&api, &state, vec![jump(0)]).await;

        assert_eq!(handled, vec![(true, Outcome::Failed)]);
        assert!(api.calls().is_empty());
    }

    #[tokio::test]
    async fn skip_forward_skips_in_order_before_the_next_request() {
        let state = state_with(Some(playing_remote()));
        let api = api_with_skips(3);

        let handled = run(&api, &state, vec![jump(2), PlayerRequest::Shuffle]).await;

        assert_eq!(handled, 2);
        let calls = api.calls();
        assert!(
            matches!(
                &calls[..],
                [
                    (PlayerApiCall::Next, Some(a)),
                    (PlayerApiCall::Next, _),
                    (PlayerApiCall::Next, _),
                    (PlayerApiCall::Shuffle(true), _)
                ] if a == "dev-1"
            ),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn failed_skip_stops_the_rest_of_the_jump_and_refreshes_playback() {
        let state = state_with(Some(playing_remote()));
        // e.g. a skip rate-limited (429) on both client IDs.
        let api = FailsSecondCallApi::default();

        let handled = run(&api, &state, vec![jump(4)]).await;

        assert_eq!(handled, 1);
        assert!(matches!(
            &api.calls.lock().unwrap()[..],
            [PlayerApiCall::Next, PlayerApiCall::Next]
        ));
    }

    #[tokio::test]
    async fn jump_on_the_integrated_device_skips_locally_without_a_limit() {
        let state = state_with(Some(playing_remote()));
        let api =
            RecordingApi::with_integrated_device("dev-1").with_queue(queue_with_target_at(29));

        let handled = run(&api, &state, vec![jump(29), PlayerRequest::Shuffle]).await;

        assert_eq!(handled, 2);
        assert_eq!(api.local_skips(), vec![30]);
        let calls = api.calls();
        assert!(
            matches!(&calls[..], [(PlayerApiCall::Shuffle(true), _)]),
            "{calls:?}"
        );
        assert_eq!(optimistic(&state).unwrap().volume, Some(40));
    }

    #[tokio::test]
    async fn jump_on_another_device_skips_over_the_web_api() {
        let state = state_with(Some(playing_remote()));
        // e.g. playing on a phone while the integrated client is connected.
        let api =
            RecordingApi::with_integrated_device("integrated").with_queue(queue_with_target_at(1));

        run(&api, &state, vec![jump(1)]).await;

        assert_eq!(api.local_skips(), Vec::<usize>::new());
        let calls = api.calls();
        assert!(
            matches!(
                &calls[..],
                [(PlayerApiCall::Next, Some(a)), (PlayerApiCall::Next, _)] if a == "dev-1"
            ),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn web_api_jump_over_the_limit_is_refused_without_calls_or_a_refresh() {
        let state = state_with(Some(playing_remote()));
        let api = api_with_skips(21);

        let handled = run(&api, &state, vec![jump(20), PlayerRequest::Shuffle]).await;

        // Only the shuffle is handed on: the refused jump has no landing to check.
        assert_eq!(handled, 1);
        assert!(matches!(
            &api.calls()[..],
            [(PlayerApiCall::Shuffle(true), _)]
        ));
    }

    #[tokio::test]
    async fn failed_local_skip_stops_the_jump_without_falling_back_to_the_web_api() {
        let state = state_with(Some(playing_remote()));

        let api = FailingLocalSkipsApi::default();

        let handled = outcomes(&api, &state, vec![jump(2)]).await;

        // Handed on as failed, so playback refreshes but the landing isn't checked.
        assert_eq!(handled, vec![(true, Outcome::Failed)]);
        assert!(api.calls.lock().unwrap().is_empty());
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
        let state = state_with(Some(playing_remote()));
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
