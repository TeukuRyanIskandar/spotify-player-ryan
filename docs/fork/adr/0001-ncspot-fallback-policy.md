# Retry with the ncspot Client ID only when another client ID can succeed

Spotify gives newly registered developer apps 403s on library endpoints and 503s on
some reads, so a request made with the user's App Client ID can fail where the same
request with the ncspot Client ID works. Upstream retries every 4xx with the ncspot
Client ID and never retries a 5xx. The fork replaces that rule: it retries only when a
different client ID could plausibly succeed, so that a mutation that may have been
applied is never sent again, and errors about the user's account or device reach the
user unchanged instead of being replaced by a second, misleading failure.

## Decision

A failed App Client ID request is retried once with the ncspot Client ID when:

- the status is 502, 503 or 504 and the method is GET; or
- the status is 4xx and the error is not an account- or device-level player error.

A 4xx on a URL starting with `me/player` counts as a player error, and is returned to
the user, when the error body's `reason` is in `PLAYER_ERROR_REASONS`, when its message
starts with "Player command failed", or when the method is not GET. These 4xx still
fall back, even on `me/player` URLs: 401, 429, and errors whose message reports an
insufficient client scope or that the user is not registered with the app (both are
specific to the App Client ID).

Everything else is returned without a retry: 5xx on POST/PUT/DELETE, other 5xx such as
500, and transport errors.

The rule lives in `spotify_player/src/client/fallback_policy.rs` (`decide`); the
upstream-owned `spotify.rs` only calls `fallback_policy::route`. ncspot-only GET
endpoints (`ncspot_only_get_endpoints`) are a separate upstream mechanism and bypass
this policy.

## Consequences

- A mutation is never repeated after a gateway error that might have applied it.
- A GET under `me/player` that fails without a player error (for example
  `me/player/recently-played`) still falls back, since ncspot can serve those reads.
- When upstream changes its own fallback rule, port the change into `decide` rather
  than into `spotify.rs` (see `UPSTREAM_SYNC.md`).
