# Upstream sync

How this fork pulls changes from `aome510/spotify-player`. Nothing flows the other way.

Remotes: `origin` is the fork, `upstream` is `aome510/spotify-player`.

## One-time setup

```sh
git config rerere.enabled true
```

`rerere` records how each conflict was resolved and replays it the next time the same
conflict appears, so a fork edit only has to be re-resolved once.

## Current policy: merge

Until Phase 4 of `architecture-plan.md` lands, sync by merging upstream wholesale:

```sh
git switch master
git pull --ff-only origin master
git fetch upstream
git switch -c chore/upstream-sync-$(date +%Y%m%d)
git merge upstream/master
```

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
`api_get/post/put/delete`, and the nested `fallback_routing` test module. If upstream
changes those `api_*` arms, keep the `route` calls; if upstream changes its own
fallback rule, port the change into `fallback_policy::decide`, not `spotify.rs`.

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

## After Phase 4: cherry-pick

Once Phase 4 is done (before starting Phase 5), the fork diverges structurally and
wholesale merges stop being cheap. Then:

1. Tag the switch point: `git tag fork-diverge-1`.
2. Review new upstream commits: `git log --oneline master..upstream/master`.
3. Take only wanted fixes with `git cherry-pick -x <sha>`.
4. Update this file to make cherry-pick the current policy.
