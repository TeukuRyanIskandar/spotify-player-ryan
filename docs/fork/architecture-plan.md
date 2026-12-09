# Fork architecture plan

Source: architecture review of `master` @ `dbc3a62` (2026-12-09).
Policy: this fork is maintained independently. No upstream PRs. Upstream
(`aome510/spotify-player`) is pulled occasionally for fixes.

Each phase is one or more small branches (`refactor/...`, `fix/...`), merged into
`master` only after the CI-equivalent checks in `AGENTS.md` pass:

```sh
cargo fmt --all
cargo test   --no-default-features --features rodio-backend,media-control,image,notify,fzf
cargo clippy --no-default-features --features rodio-backend,media-control,image,notify,fzf -- -D warnings
cargo clippy --no-default-features -- -D warnings
# add `daemon` to the feature list when touching streaming.rs
```

Work test-first (`tdd` skill) wherever a pure function is introduced.

---

## Phase 0: Fork hygiene (S, no code risk)

Goal: make every later upstream pull cheaper.

1. `git config rerere.enabled true` in the clone (records conflict resolutions).
2. Add `// FORK:` markers to the existing fork edits in upstream-owned files:
   - `src/client/spotify.rs`: fallback block (`is_gateway_error` .. `read_error_body`).
     (Phase 4 moved it to `src/client/fallback_policy.rs`.)
   - `src/client/middleware.rs`: `rebuild_response` extraction.
   - `src/streaming.rs:100–105, :176`: librespot-rev-dependent changes. Comment must say
     "revert together with the `[patch.crates-io] librespot` entry in Cargo.toml".
   - `Cargo.toml` `[patch.crates-io]` block (already documents revert conditions).
3. Add `docs/fork/UPSTREAM_SYNC.md`: the pull procedure.
   - `git fetch upstream && git merge upstream/master` (until Phase 5; then cherry-pick).
   - `Cargo.lock` conflict: take upstream's, then
     `cargo update -p librespot-core -p rspotify-model`, rerun checks.
   - `git grep -n "FORK:"` lists every fork touch point to re-verify.
4. Fix the known clippy failure at `src/state/queue.rs:596`
   (`assert!(q.remaining_tracks().is_empty())` → whatever clippy suggests, likely
   `assert_eq!(q.remaining_tracks(), &[])` or the `is_empty` lint allow). One-line,
   test-only; acceptable conflict risk.

Done when: `git grep FORK:` lists all fork deltas; all four check commands are green.

---

## Phase 1: Remove panic paths (R8) (S)

Branch: `fix/watcher-null-ids`

- `src/client/handlers.rs:76`: `track.id.clone().expect("null track_id")`.
  Local files have `id: None` → panics the player-event watcher.
  Change: `let Some(id) = track.id.clone() else { return Ok(()) };` (restructure the
  match into a `let ... else`).
- `src/client/handlers.rs:102`: `queue_item.id().expect("null track_id") != id`.
  Change to `queue_item.id().is_none_or(|qid| qid != id)` (a queue item with no id
  counts as "needs refresh").
- `src/state/player.rs:40, :68, :71`: `playback_last_updated_time.unwrap()` and
  `playback.progress.unwrap()`. Replace with `?`/`unwrap_or_default` so a
  `playback` without timestamp degrades to zero elapsed instead of panicking.
  (Phase 4 then makes that state unrepresentable.)

Tests: unit test `handle_playback_change_event` is blocked on `State::new` (fixed in
Phase 2), so for this phase add tests only for `PlayerState::playback_progress` /
`current_playback` with `playback_last_updated_time = None`.

---

## Phase 2: Test seams (R11, R5, R6) (M)

These unblock tests for `event/`, the player logic and the race fix.

### 2a. `State::for_test` (R11) (S)

Branch: `refactor/state-test-ctor`

- `src/state/mod.rs`: add `#[cfg(test)] pub fn for_test(ui: UIState, player: PlayerState, data: AppData) -> Self`
  that touches neither `config::get_config()` nor the filesystem.
- `src/state/data.rs`: add `#[cfg(test)] AppData::empty()` (no cache folder).
- Leave the 50 existing `get_config()` call sites alone. New pure functions take
  `&KeymapConfig` / `&AppConfig` as parameters instead of reading the global.

### 2b. Pure key-sequence resolution (R5) (S)

Branch: `refactor/key-resolution`

- New `src/event/key_resolver.rs`, FORK-owned:
  ```rust
  pub struct KeyInput { pub sequence: KeySequence, pub count: Option<usize> }
  pub struct Pending { pub attempted: KeySequence, pub count: Option<usize>, /* key */ }
  /// Extend the pending input with `key`: reset the sequence if no keymap prefix matches.
  pub fn push_key(prev: &KeyInput, key: Key, keymap: &KeymapConfig) -> Pending;
  impl Pending {
      /// Next pending input after `attempted` was (or wasn't) handled; `count` is the
      /// pre-dispatch count prefix.
      pub fn resolve(self, handled: bool) -> KeyInput;
  }
  ```
  `Pending::resolve` holds the count-prefix arithmetic currently at `event/mod.rs:169–194`.
- `src/event/mod.rs:121–196` becomes: lock ui → `push_key` → dispatch `pending.attempted`
  with `pending.count` (unchanged otherwise) → `pending.resolve(handled)` → write back.
  Mark with `// FORK:`.
- Tests: prefix reset, multi-key sequences (`g g`), count prefix `1 2 j` = 12, leading
  `0` ignored, count cleared after a handled command, digit inside a pending sequence.

### 2c. Split player-request plan from execution (R6) (M)

Branch: `refactor/player-request-plan`

- New `src/client/player_plan.rs` (FORK-owned):
  ```rust
  pub enum PlayerApiCall { Next, Previous, Resume, Pause, Seek(chrono::Duration),
                           Repeat(RepeatState), Shuffle(bool), Volume(u8),
                           Transfer { device_id: String, force_play: bool }, Start(Playback) }
  /// Only the fields a request changes, so it can be applied under the write lock
  /// without clobbering concurrent `is_playing` updates (Phase 3).
  pub struct PlaybackMetadataPatch { pub is_playing: Option<bool>,
      pub repeat_state: Option<RepeatState>, pub shuffle_state: Option<bool>,
      pub volume: Option<u32>, pub mute: Option<MuteChange> }
  pub enum MuteChange { Mute { restore_volume: u32 }, Unmute }
  impl PlaybackMetadataPatch { pub fn apply(&self, playback: &mut PlaybackMetadata); }
  /// `Clear`: Transfer/Start invalidate `buffered_playback` until the next refresh.
  pub enum BufferUpdate { Clear, Patch(PlaybackMetadataPatch) }
  pub struct Plan { pub device_id: Option<String>, pub calls: Vec<PlayerApiCall>,
                    pub buffer: BufferUpdate }
  /// Pure: what to call (in order, on `device_id`) and how to update the buffer.
  pub fn plan(req: PlayerRequest, current: Option<&PlaybackMetadata>) -> anyhow::Result<Plan>;
  ```
  `Vec` because `StartPlayback` issues start + shuffle.
- `AppClient::handle_player_request` (`client/mod.rs`) keeps its signature for now: it plans,
  runs each call through a private `execute_player_call`, then returns `None` for
  `Clear` or the given snapshot with the patch applied. Phase 3 changes the callers.
- Tests (pure, no network): repeat cycle Off→Track→Context→Off; mute stores volume and
  unmute restores it; `Volume` clears mute; `Resume`/`Pause` no-ops issue no call;
  `ResumePause` toggles; Start re-sends shuffle (override or current); Transfer/Start
  clear the buffer; non-Transfer/Start request without playback errors; `apply`.

---

## Phase 3: Serialize player requests (R3) (M)

Branch: `fix/serialize-player-requests`. Depends on 2c.

Problem (line refs at `f362667`): `start_client_handler` (`client/handlers.rs:29–42`) spawns
a task per request. `ClientRequest::Player` (`client/mod.rs:441–445`) reads `buffered_playback`, awaits
the API, writes it back. Two quick toggles both read the same value → lost update.
The CLI path (`cli/client.rs:458–485`) duplicates this outside the channel.

Change:
1. In `start_client_handler`, route `ClientRequest::Player(_)` into a dedicated
   `flume` channel consumed by one task that handles them **sequentially**; all other
   requests keep spawning concurrently.
2. Inside that task: read `buffered_playback` *at the start of each request* (after
   the previous one finished), `plan`, execute, then write back.
3. Don't clobber concurrent `is_playing` updates from `streaming.rs:281/290`: write back
   only the fields the plan changed. `plan` already returns a `BufferUpdate` (2c):
   under the write lock, `Clear` sets `buffered_playback = None` and `Patch(p)` runs
   `p.apply` on the current `buffered_playback` (if any). `handle_player_request`
   should then return the `BufferUpdate` instead of an `Option<PlaybackMetadata>`.
   As the "(if any)" implies, if `buffered_playback` became `None` while the request was
   in flight (e.g. a reconnect reset it), the patch is dropped. `master` wrote back the
   patched snapshot it read at the start, resurrecting a buffer another task had cleared.
4. CLI: `cli::start_socket` (`main.rs:134`) gains a `client_pub` param; when an app
   instance exists, `handle_playback_request` sends `ClientRequest::Player(req)` rather
   than spawning its own task. The no-state (one-shot CLI) path stays synchronous.
5. Optional coalescing: drop queued `GetCurrentPlayback` duplicates (unbounded channel
   piles them up). Only if profiling shows it matters. Skipped in the landed change.

Landed shape (fork-owned `client/player_queue.rs`):
```rust
pub trait PlayerApi: Sync {   // AppClient's impl lives here; tests use a recording fake
    fn execute(&self, call: PlayerApiCall, device_id: Option<&str>)
        -> impl Future<Output = Result<()>> + Send;
}
/// plan + execute; used directly by the one-shot CLI (which has no buffer).
pub async fn execute_player_request<A: PlayerApi>(api: &A, request: PlayerRequest,
    playback: Option<&PlaybackMetadata>) -> Result<BufferUpdate>;
/// Sequential consumer; `on_handled` runs `update_playback_non_blocking` in production.
pub async fn run_player_queue<A: PlayerApi>(api: &A, state: &SharedState,
    requests: &flume::Receiver<PlayerRequest>, on_handled: impl Fn());
```
`AppClient::handle_player_request` and `execute_player_call` are gone; the channel is
created inside `start_client_handler`, and `handle_request`'s `Player` arm now errors
(it is unreachable while the routing exists).

Also landed on this branch:
- Relative volume: `PlayerRequest::VolumeChange { offset: i32 }`. Volume keys, mouse
  scroll and CLI `volume --offset` send it, and `plan` resolves it against the buffered
  volume at plan time, clamped to 0..=100, with the same patch as `Volume`. Repeated
  presses within one round trip now add up. An unknown buffered volume plans a no-op.
  CLI absolute `volume` still sends `Volume`.
- Panic isolation: `run_player_queue` catches a panic from one request (`catch_unwind`
  in place, not a spawned task, so order is kept), logs it, refreshes playback
  (`on_handled`, since an API call may already have taken effect) and goes on.

Accepted behaviour change: a request sent while a `StartPlayback`/`TransferPlayback` is
in flight (e.g. `Next` or `PlayPause` pressed right after picking a track or device)
now waits for it. Those requests clear the buffer, so the waiting request fails with
"no playback found" until the next refresh refills it. Before, it acted at once on the
old device, which is less correct. Volume keys and scroll without a playback now log
that error too, where before they did nothing.

Tests: with `State::for_test` + a fake executor (trait `PlayerApi` with a recording
impl, or wiremock), send `ResumePause` twice back-to-back and assert final
`is_playing` = original and two API calls issued in order (pause, resume).

Manual check: mash `space` / volume keys while playing on a remote device and on the
integrated player; state in the playback bar must match the actual device.

---

## Phase 4: Isolate fallback policy (R1 + R2) (S–M)

Branch: `refactor/fallback-policy-module`

- Move from `src/client/spotify.rs:258–456` into new `src/client/fallback_policy.rs`:
  `is_gateway_error`, `client_error_skips_fallback`, `ErrorBody`/`ErrorEnvelope`,
  `PLAYER_ERROR_REASONS`, `read_error_body`, `log_fallback`.
- Expose one pure fn:
  `pub fn decide(method: &Method, url: &str, status: StatusCode, body: Option<&ErrorBody>) -> FallbackDecision`
  with `enum FallbackDecision { Fallback, Return(Reason) }`, plus an async adapter
  `pub async fn evaluate(method, url, ClientError) -> Result<(StatusCode, Option<ErrorBody>), ClientError>`.
- Collapse the four `api_get/post/put/delete` arms (`spotify.rs:480–539`) into one
  private helper:
  ```rust
  async fn route<F, Fut>(&self, method: Method, url: &str, call: F) -> ClientResult<String>
  where F: Fn(&PkceWebApiClient) -> Fut, Fut: Future<Output = ClientResult<String>>;
  ```
  (Check `maybe_async` compatibility; if the macro gets in the way, a `macro_rules!`
  helper is acceptable.)
- Move the 21 wiremock tests: pure `decide` cases to `fallback_policy.rs`, routing
  cases stay with `WebApiClient`.
- Result: upstream's `WebApiClient` diff shrinks to the `route` helper + one module
  import, both `// FORK:`-marked.

Landed shape (fork-owned `client/fallback_policy.rs`). The module's only interface is
`route`; `decide` is its internal, unit-tested seam:
```rust
/// Runs `call` with `primary`; on error, if `decide` allows it, once more with `fallback`.
pub(super) async fn route<'a, C, F, Fut>(primary: &'a C, fallback: Option<&'a C>,
    method: Method, url: &str, call: F) -> ClientResult<String>
where F: Fn(&'a C) -> Fut, Fut: Future<Output = ClientResult<String>>;

enum FallbackDecision { Fallback, Return(Reason) }
enum Reason { ServerErrorOnMutation, NotRetryable, PlayerError, PlayerCommand }
fn decide(method: &Method, url: &str, status: StatusCode, body: Option<&ErrorBody>)
    -> FallbackDecision;
/// Unwraps the `ClientError`, reads the body of 4xx responses only, applies `decide`
/// and logs.
async fn evaluate(method: &Method, url: &str, error: ClientError) -> Outcome;
/// `Return`'s status error still has a readable body.
enum Outcome { RetryWithNcspot, Return(ClientError) }
```
Differences from the plan:
- `route` is a generic free function in the fork module, not a `WebApiClient` method,
  so `spotify.rs` keeps no fork logic. It is generic over the client type `C`, which
  ties the closure's future to the client borrow `'a` without a higher-ranked bound.
  `maybe_async` didn't get in the way: the crate builds rspotify in async mode, and
  `route` is a plain `async fn` called from inside the `#[maybe_async]` impl. A
  `macro_rules!` helper wasn't needed. (If the fork ever enables rspotify's sync mode,
  `route` needs a sync twin.)
- `evaluate` also logs and returns an `Outcome` (first landed as `Result<(), ClientError>`
  with `Ok` meaning retry; renamed in review), so `FallbackDecision` and `ErrorBody` stay
  private. The policy rules are written down once, on `decide`'s doc.
- `spotify.rs` was reset to upstream and then given only the marked hooks: the
  rspotify import (drops `HttpError`/`ClientError`, used only by upstream's removed
  `fallback_status`), the module import, four `route` calls, and (after review) one
  `#[cfg(test)] #[path = "fallback_routing_tests.rs"] mod fallback_routing;` plus a
  `pub(super)` on the tests' `client` helper. The routing tests first landed nested in
  `spotify.rs`; moving them to the fork-owned `client/fallback_routing_tests.rs` cut
  `git diff upstream/master --stat -- spotify_player/src/client/spotify.rs` (at time of
  landing) from 259 lines (196+, 63-) to 119 (55+, 64-). A `#[path]` inside the inline `tests` module
  would resolve under a nonexistent `client/spotify/tests/` directory, hence the top-level
  mod and the `pub(super)`. The ncspot-only GET shortcut is upstream's and stays
  in `api_get`. Upstream's 7 tests are back to upstream's text (`server_error_does_not_use_fallback`
  again only asserts `is_err`; `decide` covers the 500 status).
- Tests: 21 → 26 for this area. In `spotify.rs`, upstream's 7. In
  `fallback_routing_tests.rs`, 8 end-to-end routing tests through `WebApiClient`
  (gateway GET falls back, 503 on POST/PUT/DELETE doesn't, a 4xx player command doesn't,
  the fallback's 503 is returned, no fallback client; added in review: a primary 500
  returns status 500 with no fallback call, a player error reason on a `me/player`
  mutation returns with its body readable and no fallback call, a 429 with
  `retry-after: 0` on `PUT me/player/play` falls back once). In `fallback_policy.rs`, 8 `decide`
  tests covering every former wiremock policy case and all 19 rows of the old
  classification table, plus 3 `evaluate` tests (non-HTTP error returned, 4xx body parsed,
  returned response body still readable) that need no mock server.
- Error-path refresh (landed with this branch, a Phase 3 follow-up):
  `run_player_queue` now calls `on_handled` after a failed request too, not only after
  success or a panic. A multi-call plan (`StartPlayback` then `Shuffle`) can fail after
  its first call took effect, leaving the buffer stale. Tested with a fake `PlayerApi`
  that fails the second call.

---

## Phase 5: Deeper refactors (R4, R7). Switch sync mode first.

Switch done: `docs/fork/UPSTREAM_SYNC.md` now makes reviewing upstream commits and
`git cherry-pick -x` of wanted fixes the current policy. The old merge procedure stays
there as a historical fallback. Two local tags, created after the Phase 4 branch merges:
`fork-diverge-1` on that merge commit (fixed; the last merged upstream commit is its
ancestor) and `upstream-reviewed` at the then-current `upstream/master` (moved forward
after each review; reviews cover `upstream-reviewed..upstream/master`).

### 5a. `PlayerState` mutation interface (R4) (M)

Branch: `refactor/player-state-api`

- `src/state/player.rs`: make `playback`, `playback_last_updated_time`,
  `buffered_playback` private. Store `playback` and its timestamp together:
  `remote: Option<(CurrentPlaybackContext, Instant)>` so a playback without a
  timestamp can't exist.
- Methods:
  - `set_remote_playback(Option<CurrentPlaybackContext>)`: client/mod.rs:1665–1685
  - `apply_patch(PlaybackMetadataPatch)`: Phase 3 writer, cli
  - `set_playing(bool)`: streaming.rs:275, 284
  - `reset_optimistic()`: client/mod.rs:227
  - Readers: `current_playback()`, `currently_playing()`, `playback_progress()`,
    `optimistic()`.
- Migrate writers one at a time. Compiler errors on the now-private fields are the checklist.
- Tests: progress estimation with paused/playing, optimistic overlay precedence,
  `set_playing` without a buffer is a no-op.

Landed shape (`state/player.rs`, upstream-owned, `// FORK:`-marked; after the review
fixes below):
```text
pub struct PlayerState {
    pub devices, pub queue, pub currently_playing_tracks_id, pub custom_queue, // unchanged
    remote: Option<RemoteFetch>,            // None until the first successful fetch
    optimistic: Option<PlaybackMetadata>,   // was `buffered_playback`
    local_play_state_at: Option<Instant>,   // when the optimistic `is_playing` was last
                                            // set locally; None if it came from a fetch
}
/// How long a local play/pause outranks a fetch that disagrees.
const LOCAL_PLAY_STATE_GRACE: Duration = 2s;
struct RemoteFetch { playback: Option<CurrentPlaybackContext>, progress: ProgressAnchor }
/// Set from each fetch, re-based on every effective play/pause flip.
struct ProgressAnchor { position: Option<Duration>, at: Instant, playing: bool }

pub enum RemoteUpdate { NewItem, NotNewItem }   // new item: URI differs (name if id-less)

// Writers
/// Store a fetch; rebuild the optimistic snapshot on device or item change, or when only
/// one of the two exists (resync: always), carrying mute + restore volume over. Otherwise
/// keep it, but adopt the remote `is_playing` once the last local play/pause is older than
/// `LOCAL_PLAY_STATE_GRACE`.
pub fn refresh_remote_playback(&mut self, Option<CurrentPlaybackContext>) -> RemoteUpdate;
pub fn resync_remote_playback(&mut self, Option<CurrentPlaybackContext>) -> RemoteUpdate;
pub fn apply_buffer_update(&mut self, BufferUpdate);  // Clear, or patch if a snapshot exists
pub fn set_playing(&mut self, bool);                  // no-op without a snapshot
pub fn reset_optimistic(&mut self);
// Readers
pub fn current_playback(&self) -> Option<CurrentPlaybackContext>; // remote + overlay + progress
pub fn currently_playing(&self) -> Option<&PlayableItem>;
pub fn playback_progress(&self) -> Option<Duration>;              // missing progress -> None;
                                                                  // anchor + time spent playing
pub fn optimistic(&self) -> Option<&PlaybackMetadata>;
pub fn remote_playback(&self) -> Option<&CurrentPlaybackContext>; // raw, no overlay
pub fn awaiting_first_fetch(&self) -> bool;                       // UI loading spinner
pub fn playing_context_id(&self) -> Option<ContextId>;            // unchanged
```
Differences from the plan:
- `remote` is `Option<RemoteFetch>`, not `Option<(CurrentPlaybackContext, Instant)>`:
  `retrieve_current_playback` stamped the time even when nothing was playing, and the
  playback bar shows a loading spinner only until the first fetch. A fetch that found
  nothing playing must stay distinct from "not fetched yet".
- The optimistic-snapshot reconciliation (old `client/mod.rs` `retrieve_current_playback`
  body: item-name change detection, `needs_update`, mute/volume carry-over) moved into
  `refresh_/resync_remote_playback`;
  `retrieve_current_playback` is now fetch, one call, then the new-track handling.
- `apply_patch` became `apply_buffer_update(BufferUpdate)`, so `Clear` and the
  "drop the patch if the snapshot is gone" rule live in `PlayerState` too.
  `BufferUpdate`, `PlaybackMetadataPatch` and `MuteChange` live in `state/optimistic.rs`
  (see review fixes).
- Extra readers the compiler asked for: `remote_playback()` (UI pages, device popup,
  media control, reconnect check need the raw remote, not the overlay) and
  `awaiting_first_fetch()`.
- `media_control.rs` no longer `expect`s a playback inside the `currently_playing()`
  branch; Playing/Paused and the position both come from `current_playback()` (review
  fix 7).
- Writers migrated (one commit each where practical): `client/mod.rs`
  `retrieve_current_playback` (refresh) and `initialize_playback` (reconnect reset);
  `client/player_queue.rs` `handle_player_request`; `streaming.rs` Playing/Paused.
- Tests: pure `PlayerState` tests (35 in `state/player.rs` after the review fixes below;
  covering overlay precedence, `set_playing` with/without a snapshot, patch on Some/None, `Clear`, reset, first fetch seeds the snapshot, `None`
  clears it but ends the wait, same item/device keeps it, resync/new item/device change
  rebuild it, mute restore volume kept, no mute takes the remote volume). Progress tests
  use private `*_at(.., Instant)` seams (`set_remote_playback_at`, `set_playing_at`,
  `apply_buffer_update_at`, `reset_optimistic_at`, `playback_progress_at`,
  `current_playback_at`). "Playing without an update
  time" was removed: unrepresentable now. `handlers.rs` and `player_queue.rs` tests build
  state through `resync_remote_playback`; the JSON `track` (and later `artist`) helpers
  live in `test_support`.

Review fixes (same branch, after the landed shape above):
1. Layering: `state` no longer depends on `client`. `BufferUpdate`,
   `PlaybackMetadataPatch` (with `apply`) and `MuteChange` moved from
   `client/player_plan.rs` into the fork-owned `state/optimistic.rs`; `player_plan`
   imports them from `state`, and the `client/mod.rs` re-exports are gone.
2. `set_remote_playback(.., resync_optimistic: bool) -> bool` split into
   `refresh_remote_playback` / `resync_remote_playback`, both returning
   `RemoteUpdate::{NewItem, SameItem}` (`SameItem` later renamed `NotNewItem`, fix 5);
   callers no longer need `let _ =`. Behaviour unchanged.
3. Progress drift fix: progress is a `ProgressAnchor` (position, instant, playing) reset
   by each fetch and re-based whenever the effective `is_playing` (optimistic if any,
   else remote) flips, so only time spent playing counts. A first attempt (3e7ff89)
   applied the current optimistic `is_playing` to the whole interval since the last
   fetch, which, with `playback_refresh_duration_in_ms = 0`, jumped progress forward by a
   long pause on resume and snapped it back on a late pause; the re-based anchor replaced it.
4. `ui/playback.rs` no longer panics when Spotify reports a playing item without a
   progress; the bar renders at 0. Its render test uses a test-only
   `config::init_default_config_for_test()`.
5. New-item detection compares the playing item's URI, falling back to the name only
   for id-less (local) tracks; upstream compared names, so consecutive different tracks
   sharing a name skipped the new-track notification and cover refresh.
   `RemoteUpdate::SameItem` is renamed `NotNewItem` (it also covers "nothing playing").
6. `ui/playback.rs` `{genres}` looks genres up via `artists.first()` and renders
   "no genre" for an artist-less track; upstream indexed `artists[0]` and panicked.
7. `media_control.rs` takes Playing/Paused from `current_playback()`, the same
   effective `is_playing` the progress uses (it read the remote `is_playing`).
8. Grace-window reconciliation: a refresh of the same item and device kept the optimistic
   `is_playing`, so a pause or resume from another device never landed (progress crept
   then snapped back on every fetch; media control reported the stale state). The
   snapshot now records when its `is_playing` was last set locally (a patch setting it,
   or `set_playing`); a refresh adopts the remote `is_playing` unless that change is
   younger than `LOCAL_PLAY_STATE_GRACE` (2s). The client's follow-up refetches reconcile
   a command Spotify hadn't applied yet. Known limitation (accepted: rare and
   self-correcting): grace is measured from when a fetch result is stored, not when the
   request was sent, so a GET sent before a local pause whose response lands more than 2s
   later briefly re-adopts the stale state until the next refetch.
9. By convention, all writes to `remote`/`optimistic` go through a private
   `update(now, f)` that runs `f` and then re-bases the anchor, so writers don't each
   have to remember the re-base.

### 5b. `AppClient` surface (R7): **Deferred**

Branch: `refactor/app-client-surface` (reset to master; nothing landed).

Considered, all three parts deferred:
1. Delete `impl Deref for AppClient` (in `client/mod.rs`, `Target = WebApiClient`) and
   give every raw `rspotify` call an explicit `AppClient` method.
2. Split `client/mod.rs` into `impl AppClient` submodules (playback, library, context,
   notify), with `mod.rs` keeping the struct, construction, session and `handle_request`.
3. A `trait SpotifyApi` over the explicit surface, so `handle_request` can run against a
   fake.

Why deferred: sync cost, with close to no benefit.
- `client/mod.rs` has the most upstream churn of any file (24 commits since 2025-12).
  The Deref removal was written and reviewed (about +134/−62 across `client/mod.rs` and
  `cli/client.rs`, ~68 call sites). Then it was dropped: 12 of the last 26 upstream
  commits to those two files touch raw-call lines it rewrites, so about half of future
  cherry-picks would conflict. The split (2) moves every line, so it would conflict with
  all of them.
- Deref is not a silent-bug risk today. `AppClient` and `WebApiClient` share only three
  method names (`search`, `track`, `current_user_followed_artists`), and each pair
  differs in arity. Calling the wrong one does not compile, so Deref cannot quietly pick
  the wrong method.
- If `handle_request` tests are ever wanted, prefer small per-area traits (for example
  the `PlayerApi` seam that `player_queue` already uses) over one large `SpotifyApi`.
  They are cheaper to fake and do not need the Deref removal or the split first.

Revisit when:
- the fork stops cherry-picking upstream (sync cost goes away), or
- upstream splits `client/mod.rs` or drops the `Deref` itself (then follow its shape).

Possible zero-conflict middle ground, not done: a fork-only `AppClient::api_client()`
accessor that new fork code uses instead of Deref, leaving upstream call sites
alone. Not done because no fork code needs it yet.

---

## Phase 6: Domain language (R10) + glossary + ADR (S)

Branch: `docs/domain-model`. Use the `domain-modeling` skill.

### Renames (each its own commit, compiler-driven)
- `TracksId.kind` → `TracksId.title` (`state/model.rs:52`, `state/ui/page.rs:285`,
  `client/mod.rs:609`, constructors in `state/constant.rs`, `event/mod.rs:480`).
- `WebApiClient`: `fallback` field + `ncspot()` method → one name, `ncspot`
  (`ncspot_client`). `primary` → `app_client`. Update log messages.
- Defer renames of `Playback` / `PlaybackMetadata` until Phase 5a lands; then:
  `state::Playback` → `PlaybackRequest`, `buffered_playback`/`PlaybackMetadata` →
  `OptimisticPlayback`.
- Remaining "buffer"/"buffered" wording for the optimistic snapshot → "optimistic":
  `PlayerState::apply_buffer_update`, `BufferUpdate` (and `Plan.buffer`), the
  `reset_buffered_playback` param of `retrieve_current_playback` (`client/mod.rs`
  ~1560), comments in `cli/client.rs` (~474, ~482), `client/mod.rs` (~241),
  `client/player_plan.rs` (`Plan` doc, ~25), `client/player_queue.rs` (~2, ~49) and the
  `buffered` test helper there, `state/optimistic.rs` (`BufferUpdate::Clear` doc) and
  `PlayerState::current_playback`'s doc.
- Optional: `TracksId.uri` stringly-typed kinds → `enum TracksCollection { Liked, Top, Recent, Radio(seed) }`.

### `docs/fork/GLOSSARY.md`
Terms: Remote Playback, Optimistic Playback, Playback Request, Playable
(Track | Episode), Library Item, Context, Tracks Collection, Queue (Spotify's) vs
Custom Queue (unused upstream WIP), App Client ID, ncspot Client ID, Integrated
Player (librespot). Each: one-line definition, the type that implements it,
names to avoid.

### `docs/fork/adr/0001-ncspot-fallback-policy.md`
Decision: fall back to the ncspot client ID only for (a) GET on 502/503/504, and
(b) 4xx not caused by account/device-level player errors (`PLAYER_ERROR_REASONS`,
"Player command failed", non-GET `me/player*`). 401, 429, scope and
"not registered" errors still fall back. Context: new developer apps get 403/503
on library endpoints. Consequences: mutations never retried on 5xx; player errors
surface to the user instead of a misleading second failure.

Then update `AGENTS.md` (fork section): "state is written by client, event, cli
and streaming", link the glossary/ADR, and the `// FORK:` convention.

Checklist:
- [x] `AGENTS.md` module table: add `client/player_plan.rs`, `client/player_queue.rs`,
      `event/key_resolver.rs`, `state/test_support.rs`.
- [x] `AGENTS.md` concurrency-model section: player requests (TUI, media control, CLI
      with a running app) run one at a time in `player_queue`. Every other
      `ClientRequest` still gets its own task.

Landed shape (branch `docs/domain-model`). The renames went through the same sync-cost
lens that deferred 5b: rename where the lines are fork-owned (`//! FORK-owned:` files,
fork-added items, hunks the fork already diverges on); elsewhere keep the upstream name
and record the domain term in the glossary as "upstream name, kept for sync". Measured
with `git diff upstream-reviewed -- <file>` (fork divergence) and
`git log upstream/master --since=2025-12 -- <file>` (upstream churn).

Done (one commit each, compiler-driven):
- `BufferUpdate` → `OptimisticUpdate` (`state/optimistic.rs`, `player_plan`,
  `player_queue`, fork-added lines of `state/player.rs`).
- `PlayerState::apply_buffer_update(_at)` → `apply_optimistic_update(_at)` (fork-added).
- `Plan.buffer` → `Plan.optimistic` (`player_plan`, `player_queue`).
- "buffer"/"buffered" wording → "optimistic" in comments, doc comments and test names in
  `player_queue` (incl. the `buffered` test helper, now `optimistic`), `player_plan`,
  `client/request.rs` (FORK comment) and `cli/client.rs` (fork-diverged line). The two
  FORK comments that name upstream's own `buffered_playback` field keep that name.

Reverted after review: `retrieve_current_playback`'s `reset_buffered_playback` →
`resync_optimistic`, the "reset the buffered playback" comment above `reset_optimistic()`
in `client/mod.rs`, and `PlayerState::current_playback`'s `# Note` doc in
`state/player.rs`. These lines were identical to upstream before this branch, so they
are back to upstream's text (and `client/mod.rs`'s diff vs upstream matches `master`'s)
to keep AGENTS.md's "leave upstream names alone" rule exception-free. The glossary
records `reset_buffered_playback` as an upstream name kept for sync. For scale,
`state/player.rs` is +919/−34 vs `upstream-reviewed`, with 2 upstream commits since
2025-12.
- Extra, not in the list above: `fallback_policy::route`'s `primary`/`fallback` params →
  `app_client`/`ncspot` (fork-owned), so the fork module uses the glossary's
  App Client ID / ncspot Client ID terms while `WebApiClient` keeps upstream's.

Deferred (glossary records each as "upstream name, kept for sync"):
- `TracksId.kind` → `title`: every site is upstream-owned with no fork divergence
  (`state/model.rs` 7 upstream commits since 2025-12, `state/ui/page.rs` 5,
  `event/mod.rs` 9, `client/mod.rs` 24, `state/constant.rs`).
- `state::Playback` → `PlaybackRequest`: used in about 10 files, mostly upstream-owned
  (`cli/client.rs`, `cli/mod.rs`, `event/window.rs`, `media_control.rs`, `state/model.rs`,
  `client/mod.rs`, `client/request.rs`).
- `PlaybackMetadata` → `OptimisticPlayback`: most uses are fork-owned, but the type is
  defined and implemented in upstream-owned `state/model.rs` and used in `ui/playback.rs`
  (14 upstream commits since 2025-12), `ui/mod.rs` and `cli/client.rs`. The fork's
  `PlayerState` field is already named `optimistic`.
- `WebApiClient` `primary`/`fallback`/`ncspot()` → `app_client`/`ncspot`: about 50
  upstream-owned lines in `client/spotify.rs` (fields, the `BaseClient` forwarding,
  upstream's tests), and the file is upstream's active ncspot-fallback area (#1077,
  #1079 since 2025-12). Only the fork's `route` call sites there are FORK-marked.
- Optional `TracksCollection` enum: same reason as `TracksId.kind`, and more invasive.

Revisit all of these under 5b's triggers (the fork stops cherry-picking, or upstream
renames them itself).

Docs: `docs/fork/GLOSSARY.md`, `docs/fork/adr/0001-ncspot-fallback-policy.md` (checked
against `fallback_policy::decide`). `AGENTS.md` is upstream-owned (upstream renamed it
from CLAUDE.md), so the fork section is one appended block delimited by
`<!-- FORK: ... -->` / `<!-- /FORK -->`: glossary/ADR/sync links, the `FORK:` marker
convention, the fork-owned module table (also `fallback_policy`, `optimistic`), the
player-queue concurrency note and the full check list (adds `clippy --all-targets`, the
`daemon` clippy run and the release build). The upstream sections are untouched, so
their module table and check list stay upstream's; the fork section says it wins.

---

## R9: `CustomQueue` (decision, no work now)

`state/queue.rs` (660 lines, tested, no callers) + `custom_queue` config (defaults
`true`, does nothing). It's upstream WIP. **Keep it untouched** so upstream's wiring
lands cleanly if it ever comes. Re-check at each sync. If upstream abandons it by the
Phase 5 switch, delete module + config option in one commit.

---

## Order and dependencies

```
0 hygiene ─► 1 panics ─► 2a ─┬─► 2b
                             └─► 2c ─► 3 race
                   4 fallback module (independent, any time after 0)
3 + 4 ─► [switch to cherry-pick] ─► 5a (done) ─► 6 (done; some renames deferred)
                                      5b (deferred, see 5b for revisit triggers)
```

| Phase | Items | Effort | Pull-conflict exposure |
|---|---|---|---|
| 0 | hygiene, clippy | S | none |
| 1 | R8 | S | low |
| 2 | R11, R5, R6 | M | low–medium (new files + thin call sites) |
| 3 | R3 | M | medium (handlers.rs, cli/client.rs, main.rs) |
| 4 | R1, R2 | S–M | lowers it |
| 5a | R4 | M | high: done after switching to cherry-pick (**done**) |
| 5b | R7 | M–L | high: **deferred** (sync cost, see 5b) |
| 6 | R10, glossary, ADR | S | low: **done**; renames in upstream-owned code **deferred** (sync cost, see 6) |

---

## Backlog (found during execution)

- **Done:** Local files never got desktop notifications: `handle_new_playback_event`
  (`client/mod.rs`) stopped at "missing image" (or "missing album id") before
  notifying. Upstream stops at "missing image" too, and unwraps the album id and first
  album artist past it. The cover URL and cache path now come from the fork-owned
  `client/new_playback.rs` (`new_playback_cover`); a cover-less item is notified
  without an icon. The notify enable checks moved into
  `notify_new_playback_if_enabled` there, shared by both paths, and
  `notify_new_playback` takes `Option<&Path>` (FORK-marked). Unit tests cover
  `new_playback_cover` only (track with a cover, local track, track with a cover URL
  but no album id, episode with and without a show image, unknown item); the notify
  path itself is untested.
- **Done:** Tests in `client/handlers.rs` pin end detection in
  `handle_playback_change_event`: an ended local track sends `GetCurrentPlayback`
  once; after it, a Spotify track's end still sends one, whether that track is first
  seen mid-play or already ended; and the same track ending, playing mid-way and
  ending again sends a second one (this pins the `ended_playable_uri` reset, and
  fails without it). No bug found.
- **Known edge cases (not fixed):**
  - Local tracks have no id, so their end key is `local:{name}:{duration_ms}`.
    Consecutive identical local tracks (same name and duration) share one end key: if
    the second is first seen already ended, with no mid-play tick in between to reset
    the key, its end sends no `GetCurrentPlayback`.
  - A track with a cover image URL but no album id gets `NoCover` (the cache filename
    needs the album id), so it is notified without an icon even though a cover
    exists. Pinned by `track_with_cover_but_no_album_id_is_notified_without_a_cover`.
