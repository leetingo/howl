//! What a platform's Duplex lists, takes and reports, so a client core
//! names devices the same way on every platform.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Input,
    Output,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DeviceError {
    #[error("the system has no voice processing unit")]
    NoVoiceProcessing,
    #[error("no {0:?} device")]
    NoDevice(Direction),
    /// The system gave the audio to something else for now, such as a
    /// phone call or Siri.
    #[error("the system holds the audio")]
    Interrupted,
    /// A system call failed: an OSStatus on Apple platforms, an HRESULT on
    /// Windows, an aaudio_result_t on Android.
    #[error("{step} failed with status {status} ({status:#010x})")]
    Os { step: &'static str, status: i32 },
}

/// A device a Duplex can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// Stays the same across reconnects and restarts; save this, not the
    /// name.
    pub uid: String,
    pub name: DeviceName,
    /// Whether the system default resolves to this device now.
    pub default: bool,
    /// Where an output plays, as its type says; `Unknown` for an input.
    pub playback: Playback,
}

/// Where an output plays, by the type the system gives it, never by its
/// name: whether a microphone nearby hears it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Playback {
    /// Into the room: the device's own speaker, a speaker of its own
    /// (Bluetooth LE, AirPlay), a car's.
    Loudspeaker,
    /// At the ear: headphones, a headset, the phone's earpiece, a hearing
    /// aid.
    Ear,
    /// The type does not tell: a Windows `Speakers` endpoint, which also
    /// serves the 3.5 mm jack; Bluetooth that may be a headset or a
    /// speaker; USB; a display.
    #[default]
    Unknown,
}

/// What a device is called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceName {
    /// As the system names it: a product's name, or a desktop system's
    /// name of a device.
    Given(String),
    /// A part of the phone, or a device the phone's system names after
    /// its kind in its own language: the app words it in the user's.
    Kind(DeviceKind),
}

impl DeviceName {
    /// The name as the system gives it; `None` for a kind.
    pub fn given(&self) -> Option<&str> {
        match self {
            DeviceName::Given(name) => Some(name),
            DeviceName::Kind(_) => None,
        }
    }
}

/// A device that a phone names by what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Speaker,
    /// The earpiece.
    Receiver,
    /// The phone's own microphone.
    Microphone,
    /// Headphones, or a headset with its microphone.
    Wired,
    Bluetooth,
    Usb,
    Car,
    HearingAid,
    Other,
}

/// What the owner picked for the audio path: the devices a Duplex should
/// use, by UID, and whether it removes the speaker's echo. None follows the
/// system default. A chosen device that is missing falls back to the
/// default until it returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub input: Option<String>,
    pub output: Option<String>,
    /// Off for headphones, whose speaker the microphone does not hear.
    pub cancel_echo: bool,
}

impl Default for Choice {
    fn default() -> Self {
        Self {
            input: None,
            output: None,
            cancel_echo: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceEvent {
    /// What `devices` returns now. Comes on the first successful listing,
    /// then each time a device comes or goes or a default changes.
    ///
    /// On macOS, Windows and Android, this comes before audio starts; on
    /// macOS and Windows, if the first listing fails, `Failed` comes first
    /// with no `Devices` until a listing succeeds. On iOS, the session
    /// activates and audio starts before `Devices` is sent, though
    /// `Devices` still precedes `Switched`.
    Devices {
        inputs: Vec<Device>,
        outputs: Vec<Device>,
    },
    /// Audio runs on these devices. Comes when audio starts, after each
    /// switch, after a `choose` that keeps the devices, and when what the
    /// system says of a running device changes, such as `playback`.
    Switched { input: Device, output: Device },
    /// Audio runs on `output` alone: `error` says why the microphone does
    /// not, and the callback hears silence. Comes when that begins, when
    /// the output or the error changes, and after a `choose` that changes
    /// nothing. The Duplex looks for the microphone again every second, and
    /// `Switched` says that it runs. iOS never sends it.
    SpeakerOnly { output: Device, error: DeviceError },
    /// Audio stopped, or could not start. Comes when audio fails, after a
    /// `choose` that fails, and when the error changes. The Duplex tries
    /// again every second until audio runs.
    Failed(DeviceError),
    /// The user took the microphone from the app, or gave it back. Without
    /// it the callback hears silence, and the speaker plays on. The
    /// microphone counts as allowed until this says otherwise, so this
    /// comes on a change, and for a microphone still denied after each
    /// `choose`, after a `Switched` or a `SpeakerOnly`.
    /// Windows says it only by refusing to open the microphone.
    Microphone { allowed: bool },
}
