//! What iOS's outputs are called and how a Choice steers the session to
//! one. An app cannot route to any port it likes: it can only override the
//! output to the speaker, leave the speaker out of the default route, and
//! prefer an input, which drags the output of the same device along.

use crate::{Choice, Device, DeviceKind, DeviceName};

/// The built-in outputs, which have no port until the route uses them.
pub(crate) const SPEAKER: &str = "speaker";
/// The uid of iOS's receiver (听筒). iOS plays there only with the phone's
/// own microphone, and a chosen input of another device takes the output
/// to that device, so choosing the receiver ends a chosen input.
pub(crate) const RECEIVER: &str = "receiver";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Speaker,
    Receiver,
    Mic,
    /// Headphones, or a headset's microphone.
    Wired,
    /// HFP, A2DP or LE.
    Bluetooth,
    Usb,
    Car,
    Other,
}

/// A port of the session, as the rules here read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Port {
    pub(crate) kind: Kind,
    pub(crate) uid: String,
    pub(crate) name: String,
}

impl Port {
    /// iOS names a built-in or wired port after the phone in its own
    /// language, which the app words in the user's; a Bluetooth, USB or
    /// car port carries the product's name.
    pub(crate) fn label(&self) -> DeviceName {
        let kind = match self.kind {
            Kind::Speaker => DeviceKind::Speaker,
            Kind::Receiver => DeviceKind::Receiver,
            Kind::Mic => DeviceKind::Microphone,
            Kind::Wired => DeviceKind::Wired,
            _ if !self.name.is_empty() => return DeviceName::Given(self.name.clone()),
            Kind::Bluetooth => DeviceKind::Bluetooth,
            Kind::Usb => DeviceKind::Usb,
            Kind::Car => DeviceKind::Car,
            Kind::Other => DeviceKind::Other,
        };
        DeviceName::Kind(kind)
    }

    /// Whether this input belongs to a device that also plays.
    fn plays(&self) -> bool {
        matches!(
            self.kind,
            Kind::Wired | Kind::Bluetooth | Kind::Usb | Kind::Car
        )
    }

    /// Whether this output and `input` are one device. HFP's two sides
    /// share a UID; a headset's output may differ in UID and type (A2DP
    /// beside HFP, headphones beside the headset's microphone).
    fn pairs(&self, input: &Port) -> bool {
        let same = match self.kind {
            Kind::Wired | Kind::Car => true,
            Kind::Bluetooth | Kind::Usb => self.name == input.name,
            _ => false,
        };
        self.uid == input.uid || (self.kind == input.kind && same)
    }
}

/// The uid and the name an output in the list has: a fixed uid for the
/// built-in ones, the input's uid for a device that also records, so it
/// keeps one uid whether or not the route uses it, else the port's own.
fn item(output: &Port, inputs: &[Port]) -> (String, DeviceName) {
    match output.kind {
        Kind::Speaker => (SPEAKER.into(), output.label()),
        Kind::Receiver => (RECEIVER.into(), output.label()),
        _ => match inputs
            .iter()
            .find(|input| input.plays() && output.pairs(input))
        {
            Some(input) => (input.uid.clone(), input.label()),
            None => (output.uid.clone(), output.label()),
        },
    }
}

/// The outputs a user can choose: the receiver, on a phone that has one
/// while no wired headset takes its place, the speaker, each device whose
/// input is available, and each output the route uses besides. The first
/// routed output is the default.
pub(crate) fn outputs(inputs: &[Port], routed: &[Port], receiver: bool) -> Vec<Device> {
    let wired = inputs
        .iter()
        .chain(routed)
        .any(|port| port.kind == Kind::Wired);
    let builtin = |kind| Port {
        kind,
        uid: String::new(),
        name: String::new(),
    };
    let mut ports = Vec::new();
    if receiver && !wired {
        ports.push(item(&builtin(Kind::Receiver), inputs));
    }
    ports.push(item(&builtin(Kind::Speaker), inputs));
    let external = inputs.iter().filter(|input| input.plays());
    ports.extend(external.map(|input| (input.uid.clone(), input.label())));
    ports.extend(routed.iter().map(|output| item(output, inputs)));
    let default = routed.first().map(|output| item(output, inputs).0);
    let mut devices: Vec<Device> = Vec::with_capacity(ports.len());
    for (uid, name) in ports {
        if devices.iter().all(|device| device.uid != uid) {
            let default = default.as_ref() == Some(&uid);
            devices.push(Device { uid, name, default });
        }
    }
    devices
}

/// The Device the route's first output is in `outputs`.
pub(crate) fn routed_output(output: &Port, inputs: &[Port]) -> Device {
    let (uid, name) = item(output, inputs);
    Device {
        uid,
        name,
        default: true,
    }
}

/// What the session does for a Choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Steer {
    /// Override the output to the speaker.
    pub(crate) speaker: bool,
    /// Leave DefaultToSpeaker out, so a route without a headset plays on
    /// the receiver.
    pub(crate) receiver: bool,
    /// The uid of the input to prefer.
    pub(crate) input: Option<String>,
}

/// A chosen device that is not listed counts as no choice. A chosen input
/// wins over the input an output asks for, as iOS cannot honor both: the
/// receiver asks for the built-in microphone, so a headset that is
/// connected gives up the route, and a device that also records asks for
/// its own input, which brings its output along.
pub(crate) fn steer(choice: &Choice, inputs: &[Port], outputs: &[Device]) -> Steer {
    let output = choice.output.as_deref();
    let output = output.filter(|uid| outputs.iter().any(|device| device.uid == *uid));
    let input = |uid: &str| inputs.iter().find(|input| input.uid == uid);
    let asked = match output {
        Some(RECEIVER) => inputs.iter().find(|input| input.kind == Kind::Mic),
        Some(uid) => input(uid),
        None => None,
    };
    let chosen = choice.input.as_deref().and_then(input);
    Steer {
        speaker: output == Some(SPEAKER),
        receiver: output == Some(RECEIVER),
        input: chosen.or(asked).map(|input| input.uid.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(kind: Kind, uid: &str, name: &str) -> Port {
        Port {
            kind,
            uid: uid.into(),
            name: name.into(),
        }
    }

    fn mic() -> Port {
        port(Kind::Mic, "Built-In Microphone", "iPhone Microphone")
    }

    fn hfp() -> Port {
        port(Kind::Bluetooth, "AA:BB-tsco", "AirPods")
    }

    use DeviceKind::{Car, Microphone, Receiver, Speaker, Usb, Wired};

    fn uids(devices: &[Device]) -> Vec<(&str, DeviceName, bool)> {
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

    fn choice(input: Option<&str>, output: Option<&str>) -> Choice {
        Choice {
            input: input.map(Into::into),
            output: output.map(Into::into),
            ..Choice::default()
        }
    }

    #[test]
    fn a_phone_alone_offers_the_receiver_and_the_speaker_and_names_them() {
        let speaker = port(Kind::Speaker, "Speaker", "Speaker");
        let listed = outputs(&[mic()], std::slice::from_ref(&speaker), true);
        let want = [
            (RECEIVER, kind(Receiver), false),
            (SPEAKER, kind(Speaker), true),
        ];
        assert_eq!(uids(&listed), want);
        let receiver = port(Kind::Receiver, "Receiver", "Receiver");
        let ipad = outputs(&[mic()], &[speaker], false);
        assert_eq!(uids(&ipad), [(SPEAKER, kind(Speaker), true)], "no receiver");
        let routed = outputs(&[mic()], &[receiver], true);
        assert_eq!(uids(&routed)[0], (RECEIVER, kind(Receiver), true));
        assert_eq!(mic().label(), kind(Microphone));
    }

    #[test]
    fn a_headset_keeps_one_item_whether_or_not_the_route_uses_it() {
        let speaker = port(Kind::Speaker, "Speaker", "Speaker");
        let inputs = [mic(), hfp()];
        let off = outputs(&inputs, &[speaker], true);
        let on = outputs(&inputs, &[hfp()], true);
        let a2dp = port(Kind::Bluetooth, "AA:BB-a2dp", "AirPods");
        let a2dp = outputs(&inputs, &[a2dp], true);
        let headset = |default| ("AA:BB-tsco", given("AirPods"), default);
        assert_eq!(uids(&off)[2], headset(false));
        assert_eq!(uids(&on)[2], headset(true));
        assert_eq!(uids(&a2dp), uids(&on), "A2DP output beside the HFP input");
        assert_eq!(on.len(), 3);
    }

    #[test]
    fn a_wired_headset_hides_the_receiver_and_routed_outputs_without_inputs_join() {
        let wired_mic = port(Kind::Wired, "Wired Microphone", "Headset Microphone");
        let phones = port(Kind::Wired, "Wired Headphones", "Headphones");
        let listed = outputs(&[mic(), wired_mic], std::slice::from_ref(&phones), true);
        let want = [
            (SPEAKER, kind(Speaker), false),
            ("Wired Microphone", kind(Wired), true),
        ];
        assert_eq!(uids(&listed), want);
        let plain = outputs(&[mic()], &[phones], true);
        let want = [
            (SPEAKER, kind(Speaker), false),
            ("Wired Headphones", kind(Wired), true),
        ];
        assert_eq!(uids(&plain), want, "headphones without a microphone");
        let unnamed = port(Kind::Usb, "usb-1", "");
        let airplay = port(Kind::Other, "airplay-1", "客厅");
        let listed = outputs(&[mic(), unnamed], &[airplay], false);
        let want = [
            (SPEAKER, kind(Speaker), false),
            ("usb-1", kind(Usb), false),
            ("airplay-1", given("客厅"), true),
        ];
        assert_eq!(uids(&listed), want);
    }

    #[test]
    fn the_routed_output_is_reported_as_the_list_names_it() {
        let car_mic = port(Kind::Car, "car-in", "");
        let car = port(Kind::Car, "car-out", "");
        let inputs = [mic(), car_mic];
        let listed = outputs(&inputs, std::slice::from_ref(&car), true);
        let routed = routed_output(&car, &inputs);
        assert_eq!(listed.iter().find(|d| d.default), Some(&routed));
        assert_eq!(uids(&[routed]), [("car-in", kind(Car), true)]);
    }

    #[test]
    fn each_output_steers_the_session_its_own_way() {
        let inputs = [mic(), hfp()];
        let speaker = port(Kind::Speaker, "Speaker", "Speaker");
        let listed = outputs(&inputs, &[speaker], true);
        let steered = |input, output| steer(&choice(input, output), &inputs, &listed);
        let want = |speaker, receiver, input: Option<&str>| Steer {
            speaker,
            receiver,
            input: input.map(Into::into),
        };
        let mic = Some("Built-In Microphone");
        let headset = Some("AA:BB-tsco");
        assert_eq!(steered(None, None), want(false, false, None), "the system");
        assert_eq!(steered(None, Some(SPEAKER)), want(true, false, None));
        assert_eq!(steered(None, Some(RECEIVER)), want(false, true, mic));
        assert_eq!(steered(None, headset), want(false, false, headset));
        assert_eq!(
            steered(None, Some("gone")),
            want(false, false, None),
            "an output that is gone"
        );
        assert_eq!(
            steered(mic, headset),
            want(false, false, mic),
            "the chosen input wins"
        );
        assert_eq!(
            steered(Some("gone"), Some(RECEIVER)),
            want(false, true, mic)
        );
        let ipad = outputs(&inputs, &[], false);
        let on_ipad = steer(&choice(None, Some(RECEIVER)), &inputs, &ipad);
        assert_eq!(on_ipad, want(false, false, None), "a receiver it lacks");
    }
}
