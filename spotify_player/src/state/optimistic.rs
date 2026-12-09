//! FORK-owned: the update a player request makes to `PlayerState`'s optimistic snapshot.
//! Lives in the state layer so `state` doesn't depend on `client`.

use rspotify::model::RepeatState;

use super::PlaybackMetadata;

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

/// What to do with `PlayerState`'s optimistic playback once the calls succeed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OptimisticUpdate {
    /// The request invalidates the optimistic playback; wait for the next refresh.
    Clear,
    Patch(PlaybackMetadataPatch),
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
}
