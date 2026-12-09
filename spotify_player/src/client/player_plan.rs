//! FORK-owned: pure planning of a `PlayerRequest` into Spotify API calls and the update to
//! `PlayerState`'s optimistic snapshot, so the logic is testable without a network client.

use anyhow::{Context as _, Result};
use rspotify::model::RepeatState;

use super::PlayerRequest;
use crate::state::{Playback, PlaybackMetadata};

/// One Spotify player API call.
#[derive(Clone, Debug)]
pub enum PlayerApiCall {
    Next,
    Previous,
    Resume,
    Pause,
    Seek(chrono::Duration),
    Repeat(RepeatState),
    Shuffle(bool),
    Volume(u8),
    Transfer { device_id: String, force_play: bool },
    Start(Playback),
}

/// The optimistic playback fields a request changes; `None` fields are left untouched.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaybackMetadataPatch {
    pub is_playing: Option<bool>,
    pub repeat_state: Option<RepeatState>,
    pub shuffle_state: Option<bool>,
    pub volume: Option<u32>,
    pub mute: Option<MuteChange>,
}

/// A change to `PlaybackMetadata::mute_state`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MuteChange {
    /// Muted; `restore_volume` is the volume to restore on unmute.
    Mute {
        restore_volume: u32,
    },
    Unmute,
}

impl PlaybackMetadataPatch {
    /// Overwrites the fields this patch sets and leaves the rest of `playback` untouched.
    pub fn apply(&self, playback: &mut PlaybackMetadata) {
        if let Some(is_playing) = self.is_playing {
            playback.is_playing = is_playing;
        }
        if let Some(repeat_state) = self.repeat_state {
            playback.repeat_state = repeat_state;
        }
        if let Some(shuffle_state) = self.shuffle_state {
            playback.shuffle_state = shuffle_state;
        }
        if let Some(volume) = self.volume {
            playback.volume = Some(volume);
        }
        match self.mute {
            Some(MuteChange::Mute { restore_volume }) => playback.mute_state = Some(restore_volume),
            Some(MuteChange::Unmute) => playback.mute_state = None,
            None => {}
        }
    }
}

/// What to do with `PlayerState`'s optimistic snapshot once the calls succeed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BufferUpdate {
    /// The request invalidates the buffered playback; wait for the next refresh.
    Clear,
    Patch(PlaybackMetadataPatch),
}

/// The API calls for a request, issued in order against `device_id`, and the buffer update.
#[derive(Clone, Debug)]
pub struct Plan {
    pub device_id: Option<String>,
    pub calls: Vec<PlayerApiCall>,
    pub buffer: BufferUpdate,
}

/// Plans `request` against the current playback.
///
/// Errors when `request` needs an active playback (anything but `TransferPlayback` and
/// `StartPlayback`) and `current` is `None`.
pub fn plan(request: PlayerRequest, current: Option<&PlaybackMetadata>) -> Result<Plan> {
    let device_id = current.and_then(|p| p.device_id.clone());
    match request {
        PlayerRequest::TransferPlayback(device_id, force_play) => {
            return Ok(Plan {
                device_id: None,
                calls: vec![PlayerApiCall::Transfer {
                    device_id,
                    force_play,
                }],
                buffer: BufferUpdate::Clear,
            });
        }
        PlayerRequest::StartPlayback(playback, shuffle) => {
            let mut calls = vec![PlayerApiCall::Start(playback)];
            // The integrated client ignores the initial shuffle state of a new playback,
            // so shuffle is re-sent explicitly.
            if let Some(current) = current {
                calls.push(PlayerApiCall::Shuffle(
                    shuffle.unwrap_or(current.shuffle_state),
                ));
            }
            return Ok(Plan {
                device_id,
                calls,
                buffer: BufferUpdate::Clear,
            });
        }
        _ => {}
    }

    let current = current.context("no playback found")?;
    let mut patch = PlaybackMetadataPatch::default();
    let calls = match request {
        PlayerRequest::NextTrack => vec![PlayerApiCall::Next],
        PlayerRequest::PreviousTrack => vec![PlayerApiCall::Previous],
        PlayerRequest::SeekTrack(position) => vec![PlayerApiCall::Seek(position)],
        // The guarded no-op arms must precede the combined arm below, which would otherwise
        // also toggle a `Resume` while playing or a `Pause` while paused.
        PlayerRequest::Resume if current.is_playing => vec![],
        PlayerRequest::Pause if !current.is_playing => vec![],
        PlayerRequest::Resume | PlayerRequest::Pause | PlayerRequest::ResumePause => {
            patch.is_playing = Some(!current.is_playing);
            if current.is_playing {
                vec![PlayerApiCall::Pause]
            } else {
                vec![PlayerApiCall::Resume]
            }
        }
        PlayerRequest::Repeat => {
            let next = match current.repeat_state {
                RepeatState::Off => RepeatState::Track,
                RepeatState::Track => RepeatState::Context,
                RepeatState::Context => RepeatState::Off,
            };
            patch.repeat_state = Some(next);
            vec![PlayerApiCall::Repeat(next)]
        }
        PlayerRequest::Shuffle => {
            patch.shuffle_state = Some(!current.shuffle_state);
            vec![PlayerApiCall::Shuffle(!current.shuffle_state)]
        }
        PlayerRequest::Volume(volume) => set_volume(&mut patch, volume),
        PlayerRequest::VolumeChange { offset } => change_volume(&mut patch, current.volume, offset),
        PlayerRequest::ToggleMute => match current.mute_state {
            None => {
                patch.mute = Some(MuteChange::Mute {
                    restore_volume: current.volume.unwrap_or_default(),
                });
                vec![PlayerApiCall::Volume(0)]
            }
            Some(volume) => {
                patch.mute = Some(MuteChange::Unmute);
                vec![PlayerApiCall::Volume(volume as u8)]
            }
        },
        PlayerRequest::TransferPlayback(..) | PlayerRequest::StartPlayback(..) => {
            anyhow::bail!("`TransferPlayback` and `StartPlayback` should be handled earlier")
        }
    };
    Ok(Plan {
        device_id,
        calls,
        buffer: BufferUpdate::Patch(patch),
    })
}

/// Offsets `volume` by `offset`, clamped to 0..=100, which also unmutes. An unknown
/// volume plans no call: there is nothing to offset from.
fn change_volume(
    patch: &mut PlaybackMetadataPatch,
    volume: Option<u32>,
    offset: i32,
) -> Vec<PlayerApiCall> {
    let Some(volume) = volume else {
        return vec![];
    };
    let volume = (i64::from(volume) + i64::from(offset)).clamp(0, 100);
    set_volume(patch, u8::try_from(volume).expect("clamped to 0..=100"))
}

/// Sets an absolute volume, which also unmutes.
fn set_volume(patch: &mut PlaybackMetadataPatch, volume: u8) -> Vec<PlayerApiCall> {
    patch.volume = Some(u32::from(volume));
    patch.mute = Some(MuteChange::Unmute);
    vec![PlayerApiCall::Volume(volume)]
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn paused() -> PlaybackMetadata {
        PlaybackMetadata {
            is_playing: false,
            ..playing()
        }
    }

    fn patch(plan: &Plan) -> &PlaybackMetadataPatch {
        match &plan.buffer {
            BufferUpdate::Patch(p) => p,
            BufferUpdate::Clear => panic!("expected a patch, got Clear"),
        }
    }

    #[test]
    fn next_previous_and_seek_only_call_the_api() {
        let offset = chrono::Duration::milliseconds(1500);
        let next = plan(PlayerRequest::NextTrack, Some(&playing())).unwrap();
        let previous = plan(PlayerRequest::PreviousTrack, Some(&playing())).unwrap();
        let seek = plan(PlayerRequest::SeekTrack(offset), Some(&playing())).unwrap();

        assert!(matches!(next.calls[..], [PlayerApiCall::Next]));
        assert!(matches!(previous.calls[..], [PlayerApiCall::Previous]));
        assert!(matches!(seek.calls[..], [PlayerApiCall::Seek(d)] if d == offset));
        for plan in [next, previous, seek] {
            assert_eq!(plan.device_id.as_deref(), Some("dev-1"));
            assert_eq!(patch(&plan), &PlaybackMetadataPatch::default());
        }
    }

    #[test]
    fn resume_when_paused_resumes_and_marks_playing() {
        let plan = plan(PlayerRequest::Resume, Some(&paused())).unwrap();
        assert!(matches!(plan.calls[..], [PlayerApiCall::Resume]));
        assert_eq!(patch(&plan).is_playing, Some(true));
    }

    #[test]
    fn resume_when_already_playing_is_a_no_op() {
        let plan = plan(PlayerRequest::Resume, Some(&playing())).unwrap();
        assert!(plan.calls.is_empty());
        assert_eq!(patch(&plan), &PlaybackMetadataPatch::default());
    }

    #[test]
    fn pause_when_playing_pauses_and_marks_paused() {
        let plan = plan(PlayerRequest::Pause, Some(&playing())).unwrap();
        assert!(matches!(plan.calls[..], [PlayerApiCall::Pause]));
        assert_eq!(patch(&plan).is_playing, Some(false));
    }

    #[test]
    fn pause_when_already_paused_is_a_no_op() {
        let plan = plan(PlayerRequest::Pause, Some(&paused())).unwrap();
        assert!(plan.calls.is_empty());
        assert_eq!(patch(&plan), &PlaybackMetadataPatch::default());
    }

    #[test]
    fn resume_pause_toggles() {
        let plan_from_playing = plan(PlayerRequest::ResumePause, Some(&playing())).unwrap();
        assert!(matches!(
            plan_from_playing.calls[..],
            [PlayerApiCall::Pause]
        ));
        assert_eq!(patch(&plan_from_playing).is_playing, Some(false));

        let plan_from_paused = plan(PlayerRequest::ResumePause, Some(&paused())).unwrap();
        assert!(matches!(
            plan_from_paused.calls[..],
            [PlayerApiCall::Resume]
        ));
        assert_eq!(patch(&plan_from_paused).is_playing, Some(true));
    }

    #[test]
    fn request_needing_playback_errors_without_one() {
        let err = plan(PlayerRequest::NextTrack, None).unwrap_err();
        assert_eq!(format!("{err:#}"), "no playback found");
    }

    #[test]
    fn repeat_cycles_off_track_context_off() {
        let mut playback = playing();
        let mut seen = vec![];
        for _ in 0..3 {
            let plan = plan(PlayerRequest::Repeat, Some(&playback)).unwrap();
            let [PlayerApiCall::Repeat(state)] = plan.calls[..] else {
                panic!("expected one Repeat call, got {:?}", plan.calls);
            };
            patch(&plan).apply(&mut playback);
            assert_eq!(playback.repeat_state, state);
            seen.push(state);
        }
        assert_eq!(
            seen,
            [RepeatState::Track, RepeatState::Context, RepeatState::Off]
        );
    }

    #[test]
    fn shuffle_toggles() {
        let plan = plan(PlayerRequest::Shuffle, Some(&playing())).unwrap();
        assert!(matches!(plan.calls[..], [PlayerApiCall::Shuffle(true)]));
        assert_eq!(patch(&plan).shuffle_state, Some(true));
    }

    #[test]
    fn volume_sets_volume_and_clears_mute() {
        let muted = PlaybackMetadata {
            mute_state: Some(40),
            ..playing()
        };
        let plan = plan(PlayerRequest::Volume(70), Some(&muted)).unwrap();
        assert!(matches!(plan.calls[..], [PlayerApiCall::Volume(70)]));

        let mut playback = muted;
        patch(&plan).apply(&mut playback);
        assert_eq!(playback.volume, Some(70));
        assert_eq!(playback.mute_state, None);
    }

    #[test]
    fn volume_change_offsets_the_current_volume_and_clears_mute() {
        let muted = PlaybackMetadata {
            mute_state: Some(40),
            ..playing()
        };
        let up = plan(PlayerRequest::VolumeChange { offset: 15 }, Some(&muted)).unwrap();
        assert!(matches!(up.calls[..], [PlayerApiCall::Volume(55)]));
        let mut playback = muted;
        patch(&up).apply(&mut playback);
        assert_eq!(playback.volume, Some(55));
        assert_eq!(playback.mute_state, None);

        let down = plan(
            PlayerRequest::VolumeChange { offset: -15 },
            Some(&playing()),
        )
        .unwrap();
        assert!(matches!(down.calls[..], [PlayerApiCall::Volume(25)]));
    }

    #[test]
    fn volume_change_clamps_to_0_and_100() {
        let up = plan(PlayerRequest::VolumeChange { offset: 70 }, Some(&playing())).unwrap();
        assert!(matches!(up.calls[..], [PlayerApiCall::Volume(100)]));
        assert_eq!(patch(&up).volume, Some(100));

        let down = plan(
            PlayerRequest::VolumeChange { offset: -41 },
            Some(&playing()),
        )
        .unwrap();
        assert!(matches!(down.calls[..], [PlayerApiCall::Volume(0)]));
        assert_eq!(patch(&down).volume, Some(0));

        let extreme = plan(
            PlayerRequest::VolumeChange { offset: i32::MIN },
            Some(&playing()),
        )
        .unwrap();
        assert!(matches!(extreme.calls[..], [PlayerApiCall::Volume(0)]));
    }

    #[test]
    fn volume_change_without_known_volume_is_a_no_op() {
        let unknown_volume = PlaybackMetadata {
            volume: None,
            ..playing()
        };
        let plan = plan(
            PlayerRequest::VolumeChange { offset: 5 },
            Some(&unknown_volume),
        )
        .unwrap();
        assert!(plan.calls.is_empty());
        assert_eq!(patch(&plan), &PlaybackMetadataPatch::default());
    }

    #[test]
    fn toggle_mute_round_trip_restores_the_volume() {
        let mut playback = playing();

        let mute = plan(PlayerRequest::ToggleMute, Some(&playback)).unwrap();
        assert!(matches!(mute.calls[..], [PlayerApiCall::Volume(0)]));
        patch(&mute).apply(&mut playback);
        assert_eq!(playback.mute_state, Some(40));

        let unmute = plan(PlayerRequest::ToggleMute, Some(&playback)).unwrap();
        assert!(matches!(unmute.calls[..], [PlayerApiCall::Volume(40)]));
        patch(&unmute).apply(&mut playback);
        assert_eq!(playback, playing());
    }

    #[test]
    fn toggle_mute_without_known_volume_remembers_zero() {
        let unknown_volume = PlaybackMetadata {
            volume: None,
            ..playing()
        };
        let plan = plan(PlayerRequest::ToggleMute, Some(&unknown_volume)).unwrap();
        assert!(matches!(plan.calls[..], [PlayerApiCall::Volume(0)]));
        assert_eq!(
            patch(&plan).mute,
            Some(MuteChange::Mute { restore_volume: 0 })
        );
    }

    #[test]
    fn empty_patch_leaves_playback_unchanged() {
        let mut playback = playing();
        PlaybackMetadataPatch::default().apply(&mut playback);
        assert_eq!(playback, playing());
    }

    #[test]
    fn patch_overwrites_only_its_fields() {
        let mut playback = PlaybackMetadata {
            mute_state: Some(40),
            ..playing()
        };
        PlaybackMetadataPatch {
            is_playing: Some(false),
            repeat_state: Some(RepeatState::Context),
            shuffle_state: Some(true),
            volume: Some(10),
            mute: Some(MuteChange::Unmute),
        }
        .apply(&mut playback);
        assert_eq!(
            playback,
            PlaybackMetadata {
                device_name: "speaker".to_string(),
                device_id: Some("dev-1".to_string()),
                volume: Some(10),
                is_playing: false,
                repeat_state: RepeatState::Context,
                shuffle_state: true,
                mute_state: None,
            }
        );
    }

    fn some_playback() -> Playback {
        Playback::URIs(vec![], None)
    }

    #[test]
    fn transfer_clears_the_buffer_and_needs_no_playback() {
        let request = PlayerRequest::TransferPlayback("dev-2".to_string(), true);
        let plan = plan(request, None).unwrap();
        assert!(matches!(
            &plan.calls[..],
            [PlayerApiCall::Transfer { device_id, force_play: true }] if device_id == "dev-2"
        ));
        assert_eq!(plan.buffer, BufferUpdate::Clear);
    }

    #[test]
    fn start_without_playback_only_starts() {
        let plan = plan(
            PlayerRequest::StartPlayback(some_playback(), Some(true)),
            None,
        )
        .unwrap();
        assert_eq!(plan.device_id, None);
        assert!(matches!(plan.calls[..], [PlayerApiCall::Start(_)]));
        assert_eq!(plan.buffer, BufferUpdate::Clear);
    }

    #[test]
    fn start_reapplies_the_current_shuffle_on_the_current_device() {
        let shuffled = PlaybackMetadata {
            shuffle_state: true,
            ..playing()
        };
        let plan = plan(
            PlayerRequest::StartPlayback(some_playback(), None),
            Some(&shuffled),
        )
        .unwrap();
        assert_eq!(plan.device_id.as_deref(), Some("dev-1"));
        assert!(matches!(
            plan.calls[..],
            [PlayerApiCall::Start(_), PlayerApiCall::Shuffle(true)]
        ));
        assert_eq!(plan.buffer, BufferUpdate::Clear);
    }

    #[test]
    fn start_with_shuffle_override_applies_the_override() {
        let request = PlayerRequest::StartPlayback(some_playback(), Some(true));
        let plan = plan(request, Some(&playing())).unwrap();
        assert!(matches!(
            plan.calls[..],
            [PlayerApiCall::Start(_), PlayerApiCall::Shuffle(true)]
        ));
        assert_eq!(plan.buffer, BufferUpdate::Clear);
    }
}
