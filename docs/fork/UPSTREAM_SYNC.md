# Upstream sync

How this fork pulls changes from `aome510/spotify-player`. Nothing flows the other way.

Remotes: `origin` is the fork, `upstream` is `aome510/spotify-player`.

## One-time setup

```sh
git config rerere.enabled true
```

`rerere` records how each conflict was resolved and replays it the next time the same
conflict appears, so a fork edit only has to be re-resolved once.

## Current policy: cherry-pick

Phase 4 of `architecture-plan.md` has landed and Phase 5 diverges the fork structurally,
so wholesale merges are no longer cheap. Sync by reviewing upstream commits and
cherry-picking only wanted fixes. Two local tags track this:

- `fork-diverge-1`: the fork `master` commit where syncing switched from merging to
  cherry-picking. The upstream commit last merged is an ancestor of it. It never moves.
- `upstream-reviewed`: the last upstream commit already reviewed. It moves forward after
  every review. Pushing either tag to `origin` is optional.

```sh
git switch master
git pull --ff-only origin master
git fetch upstream
git switch -c chore/upstream-sync-$(date +%Y%m%d)
# Upstream commits not yet reviewed:
git log --no-merges --reverse upstream-reviewed..upstream/master
git cherry-pick -x <sha>...
# After the sync branch merges, mark the last upstream commit reviewed (taken or not):
git tag -f upstream-reviewed <last-reviewed-upstream-sha>
```

- `-x` records `(cherry picked from commit <sha>)` in each message, so
  `git log --grep "cherry picked from"` lists what has been taken.
- Cherry-picked commits get new SHAs, so the range only shrinks when
  `upstream-reviewed` is moved. If the tag is missing (e.g. a fresh clone and it was
  never pushed), recreate it from the newest `cherry picked from` SHA or the last
  review's notes.
- Skip upstream commits that only touch code the fork has replaced; port the fix by hand
  instead if it still applies (e.g. a fallback rule change goes into
  `fallback_policy::decide`).
- Resolve conflicts and re-verify touch points as below, then run the checks.

### Resolving conflicts

- **`Cargo.lock`**: take upstream's version, then re-resolve the patched crates:

  ```sh
  git checkout --theirs Cargo.lock
  cargo update -p librespot-core -p rspotify-model
  ```

  All `librespot-*` crates come from the same git source, so updating `librespot-core`
  re-resolves the whole set. Rerun the checks below afterwards.
- **Other files**: keep the fork side of every `FORK:`-marked hunk unless upstream has
  made it obsolete (see the revert conditions in each marker).

With cherry-picks, `Cargo.lock` conflicts are rarer: take a dependency bump only when the
fix needs it, and re-resolve the patched crates the same way.

### Re-verify fork touch points

```sh
git grep -n "FORK:"
```

Each hit is a fork edit inside an upstream-owned file. For each one, confirm it still
applies and that its revert condition has not been met. In particular, if upstream now
ships a librespot release containing librespot#1870 and #1683, or an rspotify-model
release containing ramsayleung/rspotify#550, revert the matching `[patch.crates-io]`
entry in `Cargo.toml` together with every `FORK:` edit that names it.

Fork deltas without markers (Markdown, so marked here instead):

- `README.md` and `docs/config.md`: the ncspot fallback description reflects the fork's
  fallback policy in `spotify_player/src/client/fallback_policy.rs`.

`spotify_player/src/client/spotify.rs` keeps only marked hooks into that fork-owned
module: the rspotify import (upstream's `fallback_status` dropped), the
`fallback_policy` import, one `fallback_policy::route` call in each of
`api_get/post/put/delete`, the test helper `client` made `pub(super)`, and one
`#[path]` mod declaration including the fork-owned `fallback_routing_tests.rs`. If upstream
changes those `api_*` arms, keep the `route` calls; if upstream changes its own
fallback rule, port the change into `fallback_policy::decide`, not `spotify.rs`.

The current-playing page's Queue fallback (`g space` with no Context) keeps only marked
hooks into the fork-owned `spotify_player/src/client/queue_jump.rs`: its `mod` declaration
in `client/mod.rs`, the initial table state in `event/mod.rs`
(`Command::CurrentlyPlayingContextPage`), the table state reset in
`client/handlers.rs` (`handle_page_change_event`), the render branch and
`render_queue_fallback_page` in `ui/page.rs`, and the command and action branches plus
`handle_command_for_queue_fallback` and the fork-added `tests` module in
`event/window.rs`. All three branches ask `queue_jump::shows_queue`, so other pages without
an id keep upstream's behaviour. `ChooseSelected` sends a Queue Jump as the
`PlayerRequest::SkipForward { target, queue_index }` variant in `client/request.rs`, and the
`run_player_queue` closure in `client/handlers.rs` (`start_client_handler`) hands every
handled player request and its outcome to `queue_jump::LandingChecks`. The fork-owned
`player_queue.rs` implements `PlayerApi::current_queue` for `AppClient` with upstream's
`current_user_queue`, and `integrated_device_id` and `skip_locally` (`streaming` only) by
reading upstream's `AppClient::stream_conn` and `spotify.session()`; if upstream renames or
restructures those, update that impl.
`README.md` describes `g space` and Enter-to-jump accordingly. Upstream's `CustomQueue` / `custom-queue-plans` work may take over queueing:
on each sync, check whether it does, and if so revisit this fallback rather than keep both.

`spotify_player/src/client/mod.rs` re-fetches the queue after an add to it: the
`AppClient::refresh_queue_after_add` helper and its calls in the `AddPlayableToQueue` and
`AddAlbumToQueue` arms of `handle_request`; the `AddAlbumToQueue` arm also stops at a failed
add without `?` so the re-fetch still runs. Upstream re-fetches only when another Playable
starts. If upstream starts re-fetching after an add, drop the helper and both calls and
restore upstream's `?` loop.

Every Queue fetch stores its result through the fork-owned
`spotify_player/src/state/queue_fetch.rs` (`fetch_queue`), which drops a fetch that finished
after one that started later. Its hooks: the `mod`/`pub use` lines in `state/mod.rs`, the
`PlayerState::queue_fetches` field in `state/player.rs`, the `GetCurrentUserQueue` arm and
`refresh_queue_after_add` in `client/mod.rs`, and the Queue Jump's fetch in `player_queue.rs`.
If upstream adds another write to `PlayerState::queue`, route it through `fetch_queue` too.

To list every fork delta, marked or not:

```sh
git diff upstream/master --stat
```

### Checks

All must pass before merging the sync branch into `master`:

```sh
cargo fmt --all -- --check
cargo test --no-default-features --features rodio-backend,media-control,image,notify,fzf
cargo clippy --all-targets --no-default-features --features rodio-backend,media-control,image,notify,fzf -- -D warnings
cargo clippy --no-default-features -- -D warnings
```

## Historical policy (fallback): merge

Until Phase 4 landed, the fork synced by merging upstream wholesale. Use this only if
a full resync is ever worth the conflicts (e.g. before a large upstream refactor that
cherry-picks can't follow), and expect Phase 5's changes to conflict:

```sh
git switch master
git pull --ff-only origin master
git fetch upstream
git switch -c chore/upstream-sync-$(date +%Y%m%d)
git merge upstream/master
```

Resolve conflicts, re-verify touch points and run the checks as above. After such a
merge, move `upstream-reviewed` to the merged upstream commit
(`git tag -f upstream-reviewed upstream/master`).
