//! Each channel's voice quality, as an admin's settings show it.

use howl_client::VoiceQuality;

use crate::language::Word;
use crate::strings;

pub fn voice_quality_label(quality: VoiceQuality) -> Word {
    match quality {
        VoiceQuality::Standard => strings::VOICE_STANDARD,
        VoiceQuality::High => strings::VOICE_HIGH,
        VoiceQuality::Highest => strings::VOICE_HIGHEST,
    }
}
