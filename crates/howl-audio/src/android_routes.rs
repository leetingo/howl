//! What Android's outputs are called and how a Choice routes calls to one.
//! From Android 12 (API 31) the app sets the communication device, which
//! carries both directions of a call. Before, the speaker stream opens the
//! chosen output by its id, which cannot bring up Bluetooth's call link, so
//! only built-in, wired and USB outputs are offered there.

use crate::{Device, DeviceKind, DeviceName};

const EARPIECE: i32 = 1;
const SPEAKER: i32 = 2;
const WIRED_HEADSET: i32 = 3;
const WIRED_HEADPHONES: i32 = 4;
const USB_DEVICE: i32 = 11;
const USB_HEADSET: i32 = 22;

/// The outputs an id opens below Android 12.
const BY_ID: [i32; 6] = [
    EARPIECE,
    SPEAKER,
    WIRED_HEADSET,
    WIRED_HEADPHONES,
    USB_DEVICE,
    USB_HEADSET,
];

/// An AudioDeviceInfo, as `app.howl.audio.CallRoute.list` writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Record {
    pub(crate) output: bool,
    pub(crate) id: i32,
    /// AudioDeviceInfo's TYPE_*.
    pub(crate) kind: i32,
    /// The communication device calls use now; always false below
    /// Android 12.
    pub(crate) current: bool,
    pub(crate) address: String,
    /// Empty when it is the phone's model name.
    pub(crate) product: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Listing {
    /// Android 12 or later: the outputs are the communication devices.
    pub(crate) communication: bool,
    pub(crate) records: Vec<Record>,
}

/// Reads CallRoute.list's text: `c` (communication devices) or `e` (ids)
/// on the first line, then a line per device of tab-separated fields:
/// `o` or `i`, id, type, `1` if current, address, product name.
pub(crate) fn parse(text: &str) -> Listing {
    let mut lines = text.lines();
    let communication = lines.next() == Some("c");
    let record = |line: &str| {
        let mut fields = line.splitn(6, '\t');
        let output = match fields.next()? {
            "o" => true,
            "i" => false,
            _ => return None,
        };
        Some(Record {
            output,
            id: fields.next()?.parse().ok()?,
            kind: fields.next()?.parse().ok()?,
            current: fields.next()? == "1",
            address: fields.next()?.to_owned(),
            product: fields.next()?.to_owned(),
        })
    };
    Listing {
        communication,
        records: lines.filter_map(record).collect(),
    }
}

impl Record {
    /// Android gives a device a new id each time it attaches, so the uid
    /// is its type and address, which stay.
    fn uid(&self) -> String {
        format!("{}:{}", self.kind, self.address)
    }

    /// What Android calls it: the product's name, else what it is.
    fn name(&self) -> DeviceName {
        let kind = match self.kind {
            EARPIECE => DeviceKind::Receiver,
            // TYPE_BUILTIN_SPEAKER_SAFE
            SPEAKER | 24 => DeviceKind::Speaker,
            WIRED_HEADSET | WIRED_HEADPHONES => DeviceKind::Wired,
            // TYPE_BUILTIN_MIC
            15 => DeviceKind::Microphone,
            _ if !self.product.is_empty() => return DeviceName::Given(self.product.clone()),
            // SCO, A2DP, LE headset, LE speaker, LE broadcast
            7 | 8 | 26 | 27 | 30 => DeviceKind::Bluetooth,
            USB_DEVICE | USB_HEADSET | 12 => DeviceKind::Usb,
            // TYPE_HEARING_AID, TYPE_BLE_HEARING_AID
            23 | 33 => DeviceKind::HearingAid,
            _ => DeviceKind::Other,
        };
        DeviceName::Kind(kind)
    }

    /// Whether a user can choose it as the output.
    fn offered(&self, listing: &Listing) -> bool {
        self.output && (listing.communication || BY_ID.contains(&self.kind))
    }
}

/// The outputs a user can choose, each once.
pub(crate) fn outputs(listing: &Listing) -> Vec<Device> {
    let mut devices: Vec<Device> = Vec::new();
    for record in listing.records.iter().filter(|r| r.offered(listing)) {
        let uid = record.uid();
        if devices.iter().all(|device| device.uid != uid) {
            devices.push(Device {
                uid,
                name: record.name(),
                default: record.current,
            });
        }
    }
    devices
}

/// What to ask of AudioManager's communication device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Steer {
    Keep,
    Set(i32),
    Clear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The id of the listed output the Choice asks for.
    pub(crate) wanted: Option<i32>,
    pub(crate) steer: Steer,
    /// The id the speaker stream opens, 0 (AAUDIO_UNSPECIFIED) to leave
    /// the pick to Android.
    pub(crate) speaker: i32,
}

/// The plan for the chosen output's uid. `steered` is the device last set
/// and whether its time to become current ran out. A device that calls do
/// not use yet is set again only then: setting Bluetooth starts its call
/// link, which takes seconds, and Android drops a link that fails.
pub(crate) fn plan(output: Option<&str>, listing: &Listing, steered: Option<(i32, bool)>) -> Plan {
    let mut offered = listing.records.iter().filter(|r| r.offered(listing));
    let found = output.and_then(|uid| offered.find(|r| r.uid() == uid));
    let wanted = found.map(|r| r.id);
    if !listing.communication {
        let speaker = wanted.unwrap_or(0);
        let steer = Steer::Keep;
        return Plan {
            wanted,
            steer,
            speaker,
        };
    }
    let current = found.is_some_and(|found| {
        let uid = found.uid();
        listing
            .records
            .iter()
            .any(|r| r.output && r.current && r.uid() == uid)
    });
    let steer = match wanted {
        Some(_) if current => Steer::Keep,
        Some(id) if steered != Some((id, false)) => Steer::Set(id),
        None if steered.is_some() => Steer::Clear,
        _ => Steer::Keep,
    };
    Plan {
        wanted,
        steer,
        speaker: 0,
    }
}

/// The device a stream runs on, `id` as AAudio reports it. A microphone
/// that runs follows the output, so it counts as the default.
pub(crate) fn running(listing: &Listing, output: bool, id: i32, wanted: Option<i32>) -> Device {
    let default = wanted != Some(id);
    if id == 0 {
        return Device {
            uid: String::new(),
            name: DeviceName::Given(String::new()),
            default,
        };
    }
    let found = listing
        .records
        .iter()
        .find(|r| r.output == output && r.id == id);
    match found {
        Some(record) => Device {
            uid: record.uid(),
            name: record.name(),
            default,
        },
        None => Device {
            uid: id.to_string(),
            name: DeviceName::Kind(DeviceKind::Other),
            default,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: &str = "c\n\
        o\t2\t1\t0\t\t\n\
        o\t3\t2\t1\t\t\n\
        o\t9\t7\t0\tAA:BB\tWH-1000XM5\n\
        o\t10\t22\t0\tcard=1\t\n\
        i\t5\t15\t0\tbottom\t\n\
        bad line\n";

    use DeviceKind::{Bluetooth, Microphone, Other, Receiver, Speaker, Usb};

    fn rows(devices: &[Device]) -> Vec<(&str, DeviceName, bool)> {
        devices
            .iter()
            .map(|d| (d.uid.as_str(), d.name.clone(), d.default))
            .collect()
    }

    fn kind(kind: DeviceKind) -> DeviceName {
        DeviceName::Kind(kind)
    }

    fn given(name: &str) -> DeviceName {
        DeviceName::Given(name.into())
    }

    #[test]
    fn the_communication_devices_are_listed_by_type_and_address_with_short_names() {
        let listing = parse(PHONE);
        assert!(listing.communication);
        assert_eq!(listing.records.len(), 5, "the bad line is skipped");
        let want = [
            ("1:", kind(Receiver), false),
            ("2:", kind(Speaker), true),
            ("7:AA:BB", given("WH-1000XM5"), false),
            ("22:card=1", kind(Usb), false),
        ];
        assert_eq!(rows(&outputs(&listing)), want);
        let unnamed = parse("c\no\t9\t7\t0\tAA:BB\t\no\t4\t2\t0\t\t\n");
        let want = [
            ("7:AA:BB", kind(Bluetooth), false),
            ("2:", kind(Speaker), false),
        ];
        assert_eq!(rows(&outputs(&unnamed)), want);
        assert_eq!(parse(""), Listing::default());
    }

    #[test]
    fn below_android_12_only_outputs_an_id_opens_are_offered() {
        let old = PHONE
            .replacen('c', "e", 1)
            .replace("\t1\t\t\n", "\t0\t\t\n");
        let listing = parse(&old);
        assert!(!listing.communication);
        let want = [
            ("1:", kind(Receiver), false),
            ("2:", kind(Speaker), false),
            ("22:card=1", kind(Usb), false),
        ];
        assert_eq!(rows(&outputs(&listing)), want, "no Bluetooth");
        let plan = |uid| plan(Some(uid), &listing, None);
        let speaker = |id: i32| Plan {
            wanted: (id != 0).then_some(id),
            steer: Steer::Keep,
            speaker: id,
        };
        assert_eq!(plan("1:"), speaker(2));
        assert_eq!(plan("7:AA:BB"), speaker(0), "Bluetooth needs Android 12");
        assert_eq!(plan("gone"), speaker(0));
    }

    #[test]
    fn a_choice_sets_the_communication_device_until_calls_use_it_and_no_choice_clears_it() {
        let listing = parse(PHONE);
        let steer = |output, steered| plan(output, &listing, steered).steer;
        assert_eq!(steer(Some("7:AA:BB"), None), Steer::Set(9));
        let waiting = Some((9, false));
        assert_eq!(steer(Some("7:AA:BB"), waiting), Steer::Keep, "set once");
        let failed = Some((9, true));
        assert_eq!(steer(Some("7:AA:BB"), failed), Steer::Set(9), "set again");
        assert_eq!(steer(Some("2:"), None), Steer::Keep, "calls use it");
        assert_eq!(steer(Some("1:"), waiting), Steer::Set(2));
        assert_eq!(steer(None, waiting), Steer::Clear);
        assert_eq!(steer(Some("gone"), waiting), Steer::Clear, "a device gone");
        assert_eq!(steer(None, None), Steer::Keep, "the system's pick");
        let chosen = plan(Some("7:AA:BB"), &listing, None);
        assert_eq!((chosen.wanted, chosen.speaker), (Some(9), 0));
    }

    #[test]
    fn a_running_stream_is_named_from_the_listing() {
        let listing = parse(PHONE);
        let found = running(&listing, true, 9, Some(9));
        assert_eq!(rows(&[found]), [("7:AA:BB", given("WH-1000XM5"), false)]);
        let mic = running(&listing, false, 5, None);
        assert_eq!(rows(&[mic]), [("15:bottom", kind(Microphone), true)]);
        let unknown = running(&Listing::default(), true, 4, None);
        assert_eq!(rows(&[unknown]), [("4", kind(Other), true)]);
        let none = running(&listing, false, 0, None);
        assert_eq!(rows(&[none]), [("", given(""), true)], "no microphone");
    }
}
