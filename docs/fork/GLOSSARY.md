# spotify-player (fork)

The words this fork uses for what the terminal client plays, shows and controls.
Each term names the type that implements it. Where that type keeps an upstream name
that disagrees with the term, the upstream name is kept on purpose: the fork syncs
upstream by cherry-pick, and renaming upstream-owned code would make those picks
conflict (see `UPSTREAM_SYNC.md`).

## Playback

**Remote Playback**:
What Spotify last reported as playing (item, device, progress, play state), as
fetched. It is never edited locally.
Code name: `CurrentPlaybackContext` (rspotify), held by `PlayerState`, read via
`remote_playback()`.
_Avoid_: playback (unqualified), server state

**Optimistic Playback**:
The local overlay of playback settings (device, volume, play/pause, repeat, shuffle,
mute) that a Player Request is assumed to have changed before the next fetch confirms
it. The player shows Remote Playback with this overlay applied.
Code name: `PlaybackMetadata` (upstream name, kept for sync), held in
`PlayerState`'s `optimistic` field; `retrieve_current_playback`'s
`reset_buffered_playback` parameter (upstream name, kept for sync) resyncs it.
_Avoid_: buffered playback, buffer, playback metadata

**Optimistic Update**:
How one Player Request changes the Optimistic Playback: either patch some settings or
clear it until the next fetch.
Code name: `OptimisticUpdate` (`Clear` | `Patch(PlaybackMetadataPatch)`).
_Avoid_: buffer update

**Player Request**:
A command to the player (next, skip forward, pause, seek, volume, shuffle, transfer, start
playback).
Player Requests run one at a time, each planned against the Optimistic Playback the
previous one left.
Code name: `PlayerRequest`.
_Avoid_: player command, playback request

**Playback Request**:
What to start playing: a Context with an optional offset, or an explicit list of
Playables with an optional offset.
Code name: `Playback` (upstream name, kept for sync).
_Avoid_: playback (unqualified)

## Content

**Playable**:
Something the player can play: a Track or an Episode.
Code name: `PlayableItem` / `PlayableId` (rspotify).
_Avoid_: song, media

**Context**:
A collection that playback can run through: a Playlist, Album, Artist (top tracks), Show
or Tracks Collection.
Code name: `Context` / `ContextId`.
_Avoid_: source, container

**Tracks Collection**:
A Context that is a plain track list without a Spotify URI of its own: Liked Tracks,
Top Tracks, Recently Played Tracks, or a Radio seeded from an item. It has an
identifying URI and a display title.
Code name: `TracksId` (`uri`, and `kind`, the upstream name kept for sync, holds the
title).
_Avoid_: tracks kind, virtual playlist

**Library Item**:
A Track, Album, Artist, Playlist or Show that the user can save to (or remove from)
their library.
Code name: `Item` / `ItemId`.
_Avoid_: saved item, entity

## Queue

**Queue**:
Spotify's own play queue for the current user, as fetched.
Code name: `PlayerState::queue` (`CurrentUserQueue`, rspotify).
_Avoid_: custom queue, up next

**Queue Jump**:
Playing a Track further down the Queue by skipping forward until it plays, so the Queue
items after it are kept. When it runs, it fetches the Queue again and counts its skips there:
one per item up to and including the target, hidden items (Episodes, local files) included;
a target queued twice uses the occurrence nearest the chosen row. A target no longer queued
is not jumped to. When the Integrated Player is the active Device, a Queue Jump skips locally
on it, with no limit. Otherwise it skips over the Web API, at most 20 times; a longer one is
refused.
Code name: `client::queue_jump` (`jump_to`, `resolve_skips`, `skip_route`,
`check_skip_limit`, `MAX_WEB_API_SKIPS`, `LandingChecks`), sent as
`PlayerRequest::SkipForward { target, queue_index }` and resolved and routed in
`player_queue::execute_player_request`.
_Avoid_: play from queue, queue play

**Custom Queue**:
An app-managed queue for playing a long Context in batches. Upstream work in progress:
tested but not wired in, so it plays no part in playback.
Code name: `CustomQueue`.
_Avoid_: queue (unqualified)

## Clients and devices

**App Client ID**:
The Spotify developer client ID the user configures (`client_id`), used first for every
Web API request.
Code name: `WebApiClient`'s `primary` field (upstream name, kept for sync);
`app_client` in `fallback_policy`.
_Avoid_: primary client, custom client, user client

**ncspot Client ID**:
ncspot's registered client ID, and the default App Client ID. When the user configures
a different App Client ID, the ncspot Client ID is used only for ncspot-only endpoints
and for retries the ncspot fallback policy allows (ADR 0001).
Code name: `WebApiClient`'s `fallback` field and `ncspot()` (upstream names, kept for
sync); `ncspot` in `fallback_policy`.
_Avoid_: fallback client, secondary client

**Integrated Player**:
The librespot-based Spotify Connect device this app runs itself (the `streaming`
feature), as opposed to other Devices it controls remotely.
Code name: `streaming.rs`; shown as "(integrated)" in the device list.
_Avoid_: local player, streaming client, embedded player

**Device**:
A Spotify Connect endpoint that can play, including the Integrated Player.
Code name: `Device`.
_Avoid_: speaker, output
