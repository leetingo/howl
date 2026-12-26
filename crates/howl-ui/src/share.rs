//! Screen sharing as every app shows it: who shares in the room and
//! whose badge watches them, the share button and where its pick goes,
//! a phone's choices of its screen or its camera, the share this user
//! watches and the main area around it, and why a share or a watch ended.
//! Apps render these and send `core`'s intents.

use howl_client::{
    CanShare, ChannelId, Lens, Member, Pick, Playback, Room, Server, ServerKey, ShareBitrate,
    ShareFps, ShareId, ShareKind, ShareLayer, ShareProblem, ShareQuality, ShareSource, Shareable,
    Sharing, UserId, WatchGoal, WatchLayers, relay_bitrates, relay_quality,
};

use crate::language::Word;
use crate::scene::{self, Phase};
use crate::strings;

/// Whether this device may watch `share`, `sharer`'s, in `room` once this
/// user is in its channel: another person's share, with room for one more
/// watcher or watched by this user already, on a device that `decodes` a
/// share, while this user is in voice there, as the server lets no one
/// out of it watch. Every 观看 and badge asks this, so no press ends in a
/// share the server refuses or this device cannot show.
pub fn may_watch(room: &Room, sharer: UserId, share: &Sharing, decodes: bool) -> bool {
    let watched = room.watch.as_ref().is_some_and(|w| w.share == share.id);
    decodes && scene::in_voice(room) && sharer != room.me && (!share.full || watched)
}

/// Whether the badge on `m`'s row watches them when pressed: `may_watch`
/// their share, which runs in this user's channel, while this user is in
/// its voice. Otherwise the badge only shows.
pub fn can_watch(room: &Room, m: &Member, decodes: bool) -> bool {
    let here = scene::me(room)
        .filter(|me| me.in_voice)
        .map(|me| me.channel);
    (m.sharing.as_ref())
        .is_some_and(|s| Some(s.channel) == here && may_watch(room, m.id, s, decodes))
}

/// Whether 共享声音 shows for a share of `source`, or with none for the
/// next share: where the device carries the sound of a screen or a
/// window, and never for a camera, which has none.
pub fn offers_share_sound(can: CanShare, source: Option<&ShareSource>) -> bool {
    can.sound && !matches!(source, Some(ShareSource::Camera(_)))
}

/// What a screen reader hears of the badge on the row of `m`, who
/// shares: what a press does where it `watches`, else what it is.
pub fn badge_label(watches: bool, m: &Member) -> String {
    match m.sharing {
        Some(s) if watches => {
            let name = scene::full_name(&m.name, m.suffix.as_deref(), false);
            strings::watch_of(&title_of(&name, s.kind))
        }
        _ => strings::LIVE.get().to_owned(),
    }
}

/// What `m`, named `name`, shares now, as a live tile says it: a screen
/// or a window, or a camera.
pub fn shares(name: &str, m: &Member) -> String {
    match m.sharing.as_ref().map(|s| s.kind) {
        Some(ShareKind::Camera) => strings::shares_camera(name),
        Some(ShareKind::Window) => strings::shares_window(name),
        Some(ShareKind::Screen) | None => strings::shares_screen(name),
    }
}

/// What a screen reader hears of the tile of `m`'s share: what they,
/// named `name`, share, and the game they play.
pub fn tile_label(name: &str, m: &Member) -> String {
    let shares = shares(name, m);
    match &m.playing {
        Some(game) => strings::spoken(&[&shares, &strings::playing(scene::game_name(game))]),
        None => shares,
    }
}

/// The name of `name`'s share of this kind, as a title.
fn title_of(name: &str, kind: ShareKind) -> String {
    match kind {
        ShareKind::Camera => strings::camera_of(name),
        ShareKind::Window => strings::window_of(name),
        ShareKind::Screen => strings::screen_of(name),
    }
}

/// The call bar's share key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareButton {
    /// Opens the picker, for the call's channel.
    Start,
    /// Ends this user's share, on whatever server it is; also while that
    /// server's link is down.
    Stop(ServerKey),
    /// The call's channel holds as many shares as it may, so a share
    /// would be refused; the button does nothing until one ends.
    Full,
    /// This device cannot share; the button does nothing and says why.
    Unsupported,
    /// No call online to share in, or not yet known whether this device
    /// can share.
    Off,
}

impl ShareButton {
    /// What pressing does.
    pub fn label(self) -> Word {
        match self {
            ShareButton::Start
            | ShareButton::Full
            | ShareButton::Unsupported
            | ShareButton::Off => strings::SHARE_SCREEN,
            ShareButton::Stop(_) => strings::STOP_SHARE,
        }
    }

    pub fn enabled(self) -> bool {
        matches!(self, ShareButton::Start | ShareButton::Stop(_))
    }

    /// On while this user shares, as a toggle that is pressed.
    pub fn on(self) -> bool {
        matches!(self, ShareButton::Stop(_))
    }
}

/// Whether a device that `can` share this has anything to share: a
/// screen or a window, where it captures and encodes them, or a camera.
pub fn starts(can: CanShare) -> bool {
    can.screen || can.cameras > 0
}

/// The button over all `servers` and the `call` the panel shows, on a
/// device that `starts` a share (`None` until that is known): 停止共享
/// from the moment the user shares anywhere, before the server answers,
/// as one share at a time is all the core keeps; else 共享屏幕 while the
/// call is online and this user in its voice, on a device that can share,
/// unless the room says this user's channel takes no more shares.
pub fn share_button(
    servers: &[Server],
    call: Option<&Server>,
    starts: Option<bool>,
) -> ShareButton {
    if let Some(key) = my_share(servers) {
        return ShareButton::Stop(key);
    }
    let online = call.filter(|s| Phase::of(Some(s)) == Phase::Online);
    let Some(room) = online.and_then(|s| s.room.as_ref()) else {
        return ShareButton::Off;
    };
    if !scene::in_voice(room) {
        return ShareButton::Off;
    }
    match starts {
        None => ShareButton::Off,
        Some(false) => ShareButton::Unsupported,
        Some(true) if room.takes_share() => ShareButton::Start,
        Some(true) => ShareButton::Full,
    }
}

/// The server this user shares on, from the moment they ask, as one
/// share at a time is all the core keeps.
pub fn my_share(servers: &[Server]) -> Option<ServerKey> {
    my_source(servers).map(|(key, _)| key)
}

/// What this user shares, and on which server, from the moment they ask:
/// the one share the core keeps.
pub fn my_source(servers: &[Server]) -> Option<(ServerKey, &ShareSource)> {
    (servers.iter()).find_map(|s| Some((s.key, s.room.as_ref()?.share.as_ref()?)))
}

/// Why the picker failed (`picker`), else why a share or a watch ended on
/// any server, the call's first.
pub fn went_wrong(
    servers: &[Server],
    call: Option<&Server>,
    picker: Option<ShareProblem>,
) -> Option<ShareProblem> {
    let ended = |s: &Server| s.room.as_ref().and_then(|r| r.share_problem);
    (picker.or_else(|| call.and_then(ended))).or_else(|| servers.iter().find_map(ended))
}

/// The line beside the share button: `went_wrong`, else why the button
/// does nothing, naming the system that shares where `can` (`None` until
/// known) says this one is too old. `None` while all is well.
pub fn share_line(
    servers: &[Server],
    call: Option<&Server>,
    can: Option<CanShare>,
    picker: Option<ShareProblem>,
) -> Option<Word> {
    if let Some(problem) = went_wrong(servers, call, picker) {
        return Some(problem_line(problem));
    }
    match share_button(servers, call, can.map(starts)) {
        ShareButton::Full => Some(problem_line(ShareProblem::TooManyShares)),
        ShareButton::Unsupported if can.is_some_and(|c| c.system_too_old) => {
            Some(strings::SHARE_NEEDS_WINDOWS_11)
        }
        ShareButton::Unsupported => Some(problem_line(ShareProblem::Unsupported)),
        _ => None,
    }
}

/// Why a share or a watch ended or never began, as one short line.
pub fn problem_line(problem: ShareProblem) -> Word {
    match problem {
        ShareProblem::TooManyShares => strings::SHARE_TOO_MANY_SHARES,
        ShareProblem::TooManyWatchers => strings::SHARE_TOO_MANY_WATCHERS,
        ShareProblem::NotSharing => strings::SHARE_NOT_SHARING,
        ShareProblem::Unreachable => strings::SHARE_UNREACHABLE,
        ShareProblem::RelayFull => strings::SHARE_RELAY_FULL,
        ShareProblem::TooSlow => strings::SHARE_TOO_SLOW,
        ShareProblem::NoPermission => strings::SHARE_NO_PERMISSION,
        ShareProblem::NoCamera => strings::SHARE_NO_CAMERA,
        ShareProblem::NoWindow => strings::SHARE_NO_WINDOW,
        ShareProblem::NoScreen => strings::SHARE_NO_SCREEN,
        ShareProblem::NoChannel => strings::SHARE_NO_CHANNEL,
        ShareProblem::Unsupported => strings::SHARE_UNSUPPORTED,
        ShareProblem::Stopped => strings::SHARE_STOPPED,
        ShareProblem::Failed => strings::SHARE_FAILED,
    }
}

/// One choice of a phone's share button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PhoneShare {
    /// The system's picker of the phone's own screen.
    Screen,
    /// The front camera, after the system asks the first time.
    Camera,
    /// The other camera of the share.
    SwitchLens,
    Stop,
}

impl PhoneShare {
    pub fn label(self) -> Word {
        match self {
            PhoneShare::Screen => strings::SCREEN,
            PhoneShare::Camera => strings::CAMERA,
            PhoneShare::SwitchLens => strings::SWITCH_LENS,
            PhoneShare::Stop => strings::STOP_SHARE,
        }
    }
}

/// The call a room page of server `page` shares in: the call, while it is
/// that server's. Another server's page starts no share.
pub fn page_call(page: Option<ServerKey>, call: Option<&Server>) -> Option<&Server> {
    call.filter(|c| page == Some(c.key))
}

/// What the share button on a room page of server `page` offers, on a
/// phone that `can` share: what may start a share in `call`, or while
/// this user shares anywhere, what changes or stops it. Any choice opens
/// the button's menu, with the share's options; none disables the
/// button, which shows on a phone that can share at all, so the bar never
/// moves. A camera share switches lenses where it is, even while the
/// channel is full, as it stays one share; only a phone with two cameras
/// has another lens.
pub fn phone_choices(
    servers: &[Server],
    page: Option<ServerKey>,
    call: Option<&Server>,
    can: CanShare,
) -> Vec<PhoneShare> {
    let call = page_call(page, call);
    match share_button(servers, call, Some(starts(can))) {
        ShareButton::Stop(_) => {
            let switch = shares_camera(servers) && can.cameras > 1;
            let switch = switch.then_some(PhoneShare::SwitchLens);
            switch.into_iter().chain([PhoneShare::Stop]).collect()
        }
        ShareButton::Start => {
            let screen = can.screen.then_some(PhoneShare::Screen);
            let camera = (can.cameras > 0).then_some(PhoneShare::Camera);
            screen.into_iter().chain(camera).collect()
        }
        ShareButton::Full | ShareButton::Unsupported | ShareButton::Off => Vec::new(),
    }
}

/// Whether this user shares a camera, on any server: the phone's share
/// button then shows the camera.
pub fn shares_camera(servers: &[Server]) -> bool {
    matches!(my_source(servers), Some((_, ShareSource::Camera(_))))
}

/// Whether a phone's screen stays on with no touch: a watched share's
/// picture moves, or this user shares a camera, which stops in the back.
pub fn keeps_screen_on(servers: &[Server]) -> bool {
    let plays = |s: &Server| s.room.as_ref().and_then(watch).is_some_and(|w| w.plays());
    shares_camera(servers) || servers.iter().any(plays)
}

/// The camera share after `SwitchLens`: the other lens.
pub fn switched(source: &ShareSource) -> Option<ShareSource> {
    match source {
        ShareSource::Camera(Lens::Front) => Some(ShareSource::Camera(Lens::Back)),
        ShareSource::Camera(Lens::Back) => Some(ShareSource::Camera(Lens::Front)),
        _ => None,
    }
}

pub fn quality_label(quality: ShareQuality) -> Word {
    match quality {
        ShareQuality::Original => strings::ORIGINAL,
        ShareQuality::P1080 => strings::P1080,
        ShareQuality::P720 => strings::P720,
    }
}

/// The frame rate menu of a device that sends at most `most` pictures a
/// second, slowest first.
pub fn fps_choices(most: u32) -> Vec<ShareFps> {
    (ShareFps::ALL.into_iter())
        .filter(|f| f.fps() <= most)
        .collect()
}

/// The choice the frame rate menu marks: the one chosen where the device
/// sends it, else the most it sends, which a share then goes at.
pub fn fps_shown(chosen: ShareFps, most: u32) -> ShareFps {
    let choices = fps_choices(most);
    if choices.contains(&chosen) {
        chosen
    } else {
        choices.last().copied().unwrap_or_default()
    }
}

pub fn fps_label(fps: ShareFps) -> String {
    strings::fps(fps.fps())
}

/// The bitrate menu, 自动 first.
pub fn bitrate_choices() -> Vec<ShareBitrate> {
    ShareBitrate::ALL.into()
}

pub fn bitrate_label(bitrate: ShareBitrate) -> String {
    match bitrate.mbps() {
        Some(mbps) => strings::mbps(f64::from(mbps)),
        None => strings::AUTO.get().to_owned(),
    }
}

/// A layer of a watched share by its lines, as the quality menu names a
/// size: 720p.
pub fn layer_label(layer: ShareLayer) -> String {
    format!("{}p", layer.width.min(layer.height))
}

/// One choice of the 观看画质 menu: the layer's place to give
/// `Core::watch_layer`, `None` for 自动.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerChoice {
    pub layer: Option<u8>,
    pub label: String,
    pub checked: bool,
}

/// The 观看画质 menu: 自动, which names the layer that comes while it is
/// chosen, then each layer offered, largest first, the one chosen
/// checked. Empty while the sharer offers one layer or none, as there is
/// nothing to choose.
pub fn layer_menu(layers: &WatchLayers) -> Vec<LayerChoice> {
    if layers.offered.len() < 2 {
        return Vec::new();
    }
    let places = (0..layers.offered.len()).map(|n| Some(n as u8));
    std::iter::once(None)
        .chain(places)
        .map(|layer| LayerChoice {
            layer,
            label: match layer {
                Some(n) => layer_label(layers.offered[usize::from(n)]),
                None if layers.chosen.is_none() => layer_shown(layers),
                None => strings::AUTO.get().to_owned(),
            },
            checked: layer == layers.chosen,
        })
        .collect()
}

/// What the 观看画质 menu shows as chosen: the layer, or on 自动 what
/// comes, as 自动（720p）.
pub fn layer_shown(layers: &WatchLayers) -> String {
    let label = |n: u8| layers.offered.get(usize::from(n)).map(|l| layer_label(*l));
    match layers.chosen {
        Some(n) => label(n).unwrap_or_else(|| strings::AUTO.get().to_owned()),
        None => match layers.getting.and_then(label) {
            Some(getting) => strings::auto_getting(&getting),
            None => strings::AUTO.get().to_owned(),
        },
    }
}

/// The relay bitrates an admin may choose, in bits per second: each
/// largest picture a share through the relay may send starts at one.
const RELAY_CHOICES: [u32; 11] = [
    2_000_000, 2_500_000, 3_000_000, 4_000_000, 5_000_000, 6_500_000, 8_000_000, 10_000_000,
    12_000_000, 15_000_000, 20_000_000,
];

/// The relay bitrates the menu offers on a server whose relayed lanes take
/// at most `ceiling` each: those `relay_bitrates` lets an admin set.
pub fn relay_choices(ceiling: u32) -> Vec<u32> {
    let allowed = relay_bitrates(ceiling);
    (RELAY_CHOICES.into_iter())
        .filter(|b| allowed.contains(b))
        .collect()
}

/// A relay bitrate as its row shows it.
pub fn relay_label(bitrate: u32) -> String {
    strings::mbps(f64::from(bitrate) / 1e6)
}

/// A relay bitrate as its menu offers it, with the largest picture a share
/// through the relay sends at it.
pub fn relay_choice(bitrate: u32) -> String {
    strings::relay_choice(
        &relay_label(bitrate),
        quality_label(relay_quality(bitrate)).get(),
    )
}

/// The quality menu of a share of a source `size` pixels large: 原始,
/// then each size that would shrink it, largest first, as a share is
/// never scaled up. With no size known, every choice.
pub fn qualities(size: Option<(u32, u32)>) -> Vec<ShareQuality> {
    (ShareQuality::ALL.into_iter())
        .filter(|q| *q == ShareQuality::Original || size.is_none_or(|(w, h)| q.shrinks(w, h)))
        .collect()
}

/// The choice the menu marks: the one `chosen` where it shrinks the
/// source, else 原始, which it then equals.
pub fn quality_shown(chosen: ShareQuality, size: Option<(u32, u32)>) -> ShareQuality {
    if qualities(size).contains(&chosen) {
        chosen
    } else {
        ShareQuality::Original
    }
}

/// Who watches this user's share in `room`, by name in the order every
/// list shows people; empty while this user does not share there.
pub fn watchers(room: &Room) -> Vec<String> {
    if room.share.is_none() {
        return Vec::new();
    }
    let mut watching: Vec<Member> = (room.members.iter())
        .filter(|m| room.watchers.contains(&m.id))
        .cloned()
        .collect();
    scene::in_order(&mut watching);
    (watching.iter())
        .map(|m| scene::full_name(&m.name, m.suffix.as_deref(), false))
        .collect()
}

/// Who watches this user's share, on whatever server it is; `None` while
/// this user shares nowhere.
pub fn my_watchers(servers: &[Server]) -> Option<Vec<String>> {
    let (key, _) = my_source(servers)?;
    let room = servers.iter().find(|s| s.key == key)?.room.as_ref()?;
    Some(watchers(room))
}

/// One tile of the app's picker of what to share, on a device whose
/// system has none: its name, and what 共享 shares once it is chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareChoice {
    pub pick: Pick,
    pub label: String,
}

/// The app's picker: each window by its title, or else its app, and a
/// lone screen as 屏幕 1. Of several screens, each by its name, or else
/// its place, with 主屏 for the main one and its size. All in the order
/// listed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShareChoices {
    pub screens: Vec<ShareChoice>,
    pub windows: Vec<ShareChoice>,
}

pub fn choices(all: Vec<Shareable>) -> ShareChoices {
    let mut choices = ShareChoices::default();
    let screens = (all.iter())
        .filter(|s| !matches!(s.source, ShareSource::Window(_)))
        .count();
    for s in all {
        let pick = Pick {
            source: s.source,
            width: s.width,
            height: s.height,
        };
        match pick.source {
            ShareSource::Window(_) => {
                let label = if s.title.is_empty() { s.app } else { s.title };
                choices.windows.push(ShareChoice { pick, label });
            }
            _ => {
                let place = strings::screen_number(choices.screens.len() + 1);
                let label = match screens {
                    1 => place,
                    _ => {
                        let name = if s.title.is_empty() { &place } else { &s.title };
                        strings::screen_among(name, s.main, (s.width, s.height))
                    }
                };
                choices.screens.push(ShareChoice { pick, label });
            }
        }
    }
    choices
}

/// Where 共享屏幕 was pressed. The pick shares there only: the core takes
/// none made after the user left that channel or the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked {
    pub server: ServerKey,
    pub(crate) channel: ChannelId,
}

impl Asked {
    /// Where the views put this user in `call` (`scene::destination`);
    /// `None` without a room.
    pub fn of(call: &Server) -> Option<Asked> {
        Some(Asked {
            server: call.key,
            channel: scene::destination(call.room.as_ref()?)?,
        })
    }

    /// Whether this user is still there, online and in its voice, among
    /// `servers`; the room stays while a link retries, so it alone does
    /// not say. A login may land in another channel and then go back, as
    /// one to a server before wire revision 5 lands in the first, so the
    /// channel a move goes to counts as there.
    pub fn holds(self, servers: &[Server]) -> bool {
        let server = servers.iter().find(|s| s.key == self.server);
        let online = server.filter(|s| Phase::of(Some(s)) == Phase::Online);
        let room = online
            .and_then(|s| s.room.as_ref())
            .filter(|r| scene::in_voice(r));
        room.and_then(scene::destination) == Some(self.channel)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watch {
    /// Whose share this user asked to watch.
    pub sharer: UserId,
    /// Whose pictures the watch's screen shows: `sharer`'s, or until
    /// that lane opens, those of the share watched before.
    pub shows: UserId,
    /// The name of whom it shows, as the room shows it, or as it showed
    /// the sharer while they are away.
    pub name: String,
    /// What it shows.
    pub kind: ShareKind,
    /// Of the share asked for.
    pub state: WatchState,
    pub layers: WatchLayers,
    /// The size of its picture, in one of its layers; `None` until a
    /// picture came.
    pub size: Option<ShareLayer>,
    /// Where what it shows plays.
    pub playback: Playback,
    /// How many whole seconds behind live it can go now.
    pub reach: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchState {
    /// Asked for, or back after a dropped link: the picture comes once
    /// a path carries the share.
    Connecting,
    Live,
    /// The sharer's camera stopped while their app is in the background;
    /// the last picture stays until it goes on.
    Paused,
}

impl WatchState {
    /// The line over the picture's place while there is no new picture.
    pub fn line(self) -> Option<Word> {
        match self {
            WatchState::Connecting => Some(strings::CONNECTING),
            WatchState::Live => None,
            WatchState::Paused => Some(strings::PAUSED),
        }
    }
}

impl Watch {
    pub fn title(&self) -> String {
        title_of(&self.name, self.kind)
    }

    /// Whether its picture stands upright: not wider than high. One whose
    /// size is not known lies.
    pub fn upright(&self) -> bool {
        self.size.is_some_and(|s| s.width <= s.height)
    }

    /// Whether the user holds the picture still.
    pub fn paused(&self) -> bool {
        matches!(self.playback, Playback::Behind { paused: true, .. })
    }

    /// Whether its picture moves: not held still by the user, nor waiting
    /// for the sharer or a link.
    pub fn plays(&self) -> bool {
        self.state == WatchState::Live && !self.paused()
    }

    /// How far behind live it plays, as the mark over the picture says
    /// it: `-0:20`; `None` live.
    pub fn behind(&self) -> Option<String> {
        match self.playback {
            Playback::Live => None,
            Playback::Behind { seconds, .. } => Some(scrub::label(seconds)),
        }
    }

    /// What a screen reader hears of the picture's place: the title, and
    /// why no picture shows, each once.
    pub fn label(&self) -> String {
        let title = self.title();
        match self.state.line() {
            Some(line) if line.get() != title => strings::spoken(&[&title, line.get()]),
            _ => title,
        }
    }
}

/// The progress line of a watch: `MAX_REACH` seconds across whatever is
/// kept, live at its right end.
pub mod scrub {
    use howl_client::MAX_REACH;

    /// Where `seconds` behind live is, from 0 at the line's left end to 1
    /// at its right. The part left of `Watch::reach` is out of reach.
    pub fn fraction(seconds: u32) -> f64 {
        1.0 - f64::from(seconds.min(MAX_REACH)) / f64::from(MAX_REACH)
    }

    /// The seconds behind live of a press or a drag at `fraction` of the
    /// line, also past its ends, to give `Transport::To`: at most `reach`.
    pub fn seconds(fraction: f64, reach: u32) -> u32 {
        let back = (1.0 - fraction.clamp(0.0, 1.0)) * f64::from(MAX_REACH);
        (back.round() as u32).min(reach)
    }

    /// `seconds` behind live, as the mark over the picture and a drag's
    /// target say it: `-0:20`.
    pub fn label(seconds: u32) -> String {
        format!("-{}:{:02}", seconds / 60, seconds % 60)
    }
}

/// What the main area shows of the watch this user asked for in `room`,
/// from the moment they ask until it ends: Connecting until a path
/// carries the share, and while the share is not known to run, as after
/// this user's or the sharer's dropped link.
pub fn watch(room: &Room) -> Option<Watch> {
    room.watch.as_ref().map(|goal| watch_of(room, goal))
}

/// `watch` of a `share` this user just asked for, as the core says it
/// next; `None` once no one in `room` shares it.
pub fn watch_asked(room: &Room, share: ShareId) -> Option<Watch> {
    let sharer = |m: &&Member| m.sharing.is_some_and(|s| s.id == share);
    let m = room.members.iter().find(sharer)?;
    let goal = WatchGoal {
        share,
        sharer: m.id,
        kind: m.sharing?.kind,
        name: m.name.clone(),
        suffix: m.suffix.clone(),
        size: None,
    };
    Some(watch_of(room, &goal))
}

fn watch_of(room: &Room, goal: &WatchGoal) -> Watch {
    let member = |id| room.members.iter().find(|m| m.id == id);
    let running = (member(goal.sharer).and_then(|m| m.sharing)).filter(|s| s.id == goal.share);
    let feed = room.watching;
    let state = match running {
        None => WatchState::Connecting,
        Some(_) if feed.is_none_or(|f| f.sharer != goal.sharer || !f.ready) => {
            WatchState::Connecting
        }
        Some(s) if s.paused => WatchState::Paused,
        Some(_) => WatchState::Live,
    };
    let shows = feed.map_or(goal.sharer, |f| f.sharer);
    let kind = match member(shows).and_then(|m| m.sharing) {
        Some(s) if shows != goal.sharer || running.is_some() => s.kind,
        _ => goal.kind,
    };
    Watch {
        sharer: goal.sharer,
        shows,
        name: match member(shows) {
            Some(m) => scene::full_name(&m.name, m.suffix.as_deref(), false),
            None => scene::full_name(&goal.name, goal.suffix.as_deref(), false),
        },
        kind,
        state,
        layers: room.watch_layers.clone(),
        size: goal.size,
        playback: room.playback,
        reach: room.reach,
    }
}

/// What becomes of a watch a notification's 观看 asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pending {
    /// Its sharer, in this user's channel now, on a device that may
    /// watch it. Boxed: a member is far larger than the other cases.
    Watch(Box<Member>),
    /// Not yet: this user is not in its channel yet, or the server has
    /// not listed its shares since the link came back.
    Wait,
    /// The share ended, or this device may not watch it.
    Forget,
}

/// What becomes of the watch of `share` on `server` that a notification
/// asked for, on a device that `decodes` a share.
pub fn pending(servers: &[Server], server: ServerKey, share: ShareId, decodes: bool) -> Pending {
    let room = (servers.iter().find(|s| s.key == server)).and_then(|s| s.room.as_ref());
    // Out of voice no watch comes: 加入语音 later must not start one.
    let Some(room) = room.filter(|r| scene::in_voice(r)) else {
        return Pending::Forget;
    };
    let sharer = (room.members.iter()).find(|m| m.sharing.is_some_and(|s| s.id == share));
    match sharer {
        Some(m) if can_watch(room, m, decodes) => Pending::Watch(Box::new(m.clone())),
        Some(m)
            if m.sharing
                .is_some_and(|s| may_watch(room, m.id, &s, decodes)) =>
        {
            Pending::Wait
        }
        None if !room.shares_known => Pending::Wait,
        _ => Pending::Forget,
    }
}

/// The watch on a server other than the one in `view`, which the voice
/// panel or the call bar names, so a press goes back to it. `None` finds
/// a watch anywhere.
pub fn watch_away(servers: &[Server], view: Option<ServerKey>) -> Option<(ServerKey, Watch)> {
    (servers.iter())
        .filter(|s| Some(s.key) != view)
        .find_map(|s| Some((s.key, watch(s.room.as_ref()?)?)))
}

/// The shares of the channel the stage shows, but the watched one, which
/// has a tile, and this user's, which has a preview. Neither needs an
/// invitation to watch.
pub fn live_notes(room: &Room) -> Vec<Member> {
    let Some(here) = scene::stage_channel(room) else {
        return Vec::new();
    };
    let mut live: Vec<Member> = (room.members.iter())
        .filter(|m| m.sharing.is_some_and(|s| s.channel == here) && m.id != room.me)
        .filter(|m| room.watch.as_ref().is_none_or(|w| w.sharer != m.id))
        .cloned()
        .collect();
    scene::in_order(&mut live);
    live
}

#[cfg(test)]
mod tests {
    use howl_client::{DEFAULT_RELAY_BITRATE, Failure, Feed, MAX_SHARES, RELAY_BITRATES, Status};

    use super::*;
    use crate::fixture::{self, ME};

    /// `super::share_line` as it reads now, on a device that `starts` a
    /// share by its screen, and is else as `can`.
    fn share_line(
        servers: &[Server],
        call: Option<&Server>,
        starts: Option<bool>,
        can: CanShare,
        picker: Option<ShareProblem>,
    ) -> Option<&'static str> {
        let can = starts.map(|screen| CanShare { screen, ..can });
        super::share_line(servers, call, can, picker).map(Word::get)
    }

    #[test]
    fn a_tile_says_the_share_and_the_game() {
        let mut m = fixture::member(2, 1);
        m.sharing = Some(fixture::sharing(2, 1));
        let shares = shares("老许", &m);
        assert_eq!(tile_label("老许", &m), shares);
        m.playing = Some(howl_client::Playing {
            name: "Dota 2".into(),
            name_zh: None,
            icon: None,
            wide: None,
        });
        let both = strings::spoken(&[&shares, &strings::playing("Dota 2")]);
        assert_eq!(tile_label("老许", &m), both);
    }

    #[test]
    fn every_relay_choice_is_one_a_server_takes_and_each_picture_has_one() {
        assert!(RELAY_CHOICES.iter().all(|b| RELAY_BITRATES.contains(b)));
        assert!(RELAY_CHOICES.is_sorted());
        assert!(RELAY_CHOICES.contains(&DEFAULT_RELAY_BITRATE));
        let mut pictures: Vec<_> = RELAY_CHOICES.map(relay_quality).into();
        pictures.dedup();
        assert_eq!(pictures.len(), 3, "{pictures:?}");
    }

    #[test]
    fn the_relay_choices_stop_at_the_servers_ceiling() {
        assert_eq!(relay_choices(*RELAY_BITRATES.end()), RELAY_CHOICES);
        assert_eq!(
            relay_choices(5_000_000),
            [2_000_000, 2_500_000, 3_000_000, 4_000_000, 5_000_000]
        );
        assert_eq!(relay_choices(7_000_000).last(), Some(&6_500_000));
        assert!(relay_choices(1_000_000).is_empty());
    }

    #[test]
    fn a_relay_bitrate_reads_in_mbps_with_its_picture() {
        assert_eq!(relay_label(2_500_000), "2.5 Mbps");
        assert_eq!(relay_label(20_000_000), "20 Mbps");
        assert_eq!(relay_choice(2_500_000), "2.5 Mbps（720p）");
        assert_eq!(relay_choice(12_000_000), "12 Mbps（原始）");
    }

    fn member(id: u8, channel: u32, sharing: bool) -> Member {
        Member {
            sharing: sharing.then(|| fixture::sharing(id, channel)),
            ..fixture::member(id, channel)
        }
    }

    fn room(members: Vec<Member>) -> Room {
        fixture::room(members)
    }

    fn server(key: u8, room: Room) -> Server {
        Server {
            label: format!("s{key}"),
            ..fixture::server(ServerKey([key; 32]), Status::Online, Some(room))
        }
    }

    fn retrying(mut s: Server) -> Server {
        s.status = Status::Retrying {
            attempt: 1,
            retry_at_ms: 0,
            error: Failure::Dropped,
        };
        s
    }

    fn shareable(source: ShareSource, app: &str, title: &str) -> Shareable {
        Shareable {
            source,
            app: app.into(),
            title: title.into(),
            width: 1920,
            height: 1080,
            main: false,
        }
    }

    /// The chat names the shares in this user's channel that this user
    /// does not watch: not its own, not one in another channel, not the
    /// watched one.
    #[test]
    fn the_chat_names_the_shares_here_this_user_does_not_watch() {
        let mut r = room(vec![
            member(1, 1, true),
            member(3, 1, true),
            member(2, 1, true),
            member(4, 2, true),
            member(5, 1, false),
        ]);
        let names =
            |r: &Room| -> Vec<String> { live_notes(r).into_iter().map(|m| m.name).collect() };
        assert_eq!(names(&r), ["m2", "m3"]);
        r.watch = Some(goal(3, ShareKind::Screen));
        assert_eq!(names(&r), ["m2"]);
    }

    /// Several screens are told apart by name, 主屏 and size; a lone
    /// screen needs none of it.
    #[test]
    fn the_picker_tells_several_screens_apart() {
        let screens = |all: Vec<Shareable>| -> Vec<String> {
            (choices(all).screens.into_iter())
                .map(|c| c.label)
                .collect()
        };
        let main = Shareable {
            main: true,
            width: 2560,
            height: 1440,
            ..shareable(ShareSource::Screen(9), "", "DELL U2720Q")
        };
        assert_eq!(
            screens(vec![
                shareable(ShareSource::Screen(5), "", "DELL U2720Q"),
                main.clone(),
                shareable(ShareSource::Screen(2), "", ""),
            ]),
            [
                "DELL U2720Q · 1920×1080",
                "DELL U2720Q · 主屏 · 2560×1440",
                "屏幕 3 · 1920×1080"
            ]
        );
        let alone = vec![main, shareable(ShareSource::Window(7), "notepad", "a")];
        assert_eq!(screens(alone), ["屏幕 1"]);
    }

    #[test]
    fn the_picker_names_a_lone_screen_by_place_and_windows_by_title() {
        let all = vec![
            shareable(ShareSource::Screen(5), "", ""),
            shareable(ShareSource::Window(7), "notepad", "笔记.txt - 记事本"),
            shareable(ShareSource::Window(8), "game", ""),
        ];
        let choices = choices(all);
        fn section(all: &[ShareChoice]) -> Vec<(&str, ShareSource)> {
            (all.iter())
                .map(|c| (c.label.as_str(), c.pick.source.clone()))
                .collect()
        }
        assert_eq!(
            section(&choices.screens),
            [("屏幕 1", ShareSource::Screen(5))]
        );
        assert_eq!(
            section(&choices.windows),
            [
                ("笔记.txt - 记事本", ShareSource::Window(7)),
                ("game", ShareSource::Window(8))
            ]
        );
        assert_eq!(
            (
                choices.windows[0].pick.width,
                choices.windows[0].pick.height
            ),
            (1920, 1080)
        );
    }

    /// Only another person who shares is watched from their badge, and
    /// only on a device that shows a share: elsewhere the badge says what
    /// it is, not what a press would do.
    #[test]
    fn a_badge_watches_another_sharer_on_a_device_that_decodes() {
        let r = room(vec![
            member(1, 1, true),
            member(2, 1, true),
            member(3, 1, false),
        ]);
        let watchable = |decodes| -> Vec<_> {
            (r.members.iter())
                .filter(|m| m.sharing.is_some())
                .map(|m| (m.id, can_watch(&r, m, decodes)))
                .collect()
        };
        assert_eq!(watchable(true), [(ME, false), (UserId([2; 32]), true)]);
        assert_eq!(watchable(false), [(ME, false), (UserId([2; 32]), false)]);
        let mut xu = Member {
            name: "老许".into(),
            ..r.members[1].clone()
        };
        assert_eq!(badge_label(true, &xu), "观看老许的屏幕");
        assert_eq!(badge_label(false, &xu), "直播");
        let of_kind = |kind| {
            Some(Sharing {
                kind,
                ..fixture::sharing(2, 1)
            })
        };
        xu.sharing = of_kind(ShareKind::Camera);
        assert_eq!(badge_label(true, &xu), "观看老许的摄像头");
        // One window shows as a window, never as the whole screen.
        xu.sharing = of_kind(ShareKind::Window);
        assert_eq!(badge_label(true, &xu), "观看老许的窗口");
        assert_eq!(shares("老许", &xu), "老许 正在共享窗口");
    }

    /// The button stops from the request on, and does nothing while the
    /// others in this user's channel hold the channel's shares; shares in
    /// another channel do not count.
    #[test]
    fn the_share_button_follows_the_request_and_the_channels_limit() {
        let mut others: Vec<_> = (2..)
            .take(MAX_SHARES)
            .map(|id| member(id, 1, true))
            .collect();
        others.push(member(1, 1, false));
        let mut full = server(1, room(others.clone()));
        let button = |s: &Server| share_button(std::slice::from_ref(s), Some(s), Some(true));
        assert_eq!(button(&full), ShareButton::Full);
        assert!(!button(&full).enabled());
        let line = |s: &Server| {
            share_line(
                std::slice::from_ref(s),
                Some(s),
                Some(true),
                CanShare::default(),
                None,
            )
        };
        assert_eq!(line(&full), Some("频道内的共享已满"));
        full.room.as_mut().unwrap().share = Some(ShareSource::Screen(1));
        assert_eq!(
            button(&full),
            ShareButton::Stop(full.key),
            "already sharing"
        );
        assert_eq!(line(&full), None);

        others[0] = member(2, 2, true);
        let open = server(1, room(others));
        assert_eq!(button(&open), ShareButton::Start);
        assert_eq!(ShareButton::Start.label(), "共享屏幕");
        assert_eq!(ShareButton::Stop(open.key).label(), "停止共享");
    }

    /// A share stops from the call bar of any call, and while its link
    /// is down; a share starts only in a call online.
    #[test]
    fn a_share_stops_from_any_call_and_starts_only_online() {
        let mut a = server(1, room(vec![member(1, 1, true)]));
        a.room.as_mut().unwrap().share = Some(ShareSource::Screen(1));
        let b = server(2, room(vec![member(1, 1, false)]));
        let all = [a.clone(), b.clone()];
        assert_eq!(
            share_button(&all, Some(&b), Some(true)),
            ShareButton::Stop(a.key)
        );
        let down = [retrying(a.clone()), b.clone()];
        let stop = share_button(&down, Some(&down[0]), Some(true));
        assert_eq!(stop, ShareButton::Stop(a.key));
        assert!(stop.enabled() && stop.on());

        let off = retrying(b.clone());
        let start = share_button(std::slice::from_ref(&off), Some(&off), Some(true));
        assert_eq!(start, ShareButton::Off);
        assert!(!start.enabled());
        assert_eq!(share_button(&[], None, Some(true)), ShareButton::Off);
    }

    /// The picker's problem comes first, then the call's, then any other
    /// server's.
    #[test]
    fn the_pickers_problem_comes_before_the_rooms() {
        let mut a = server(1, room(vec![member(1, 1, false)]));
        let mut b = server(2, room(vec![member(1, 1, false)]));
        let line = |all: &[Server], b: &Server| {
            share_line(all, Some(b), Some(true), CanShare::default(), None)
        };
        assert_eq!(line(&[a.clone(), b.clone()], &b), None);
        a.room.as_mut().unwrap().share_problem = Some(ShareProblem::Unreachable);
        assert_eq!(line(&[a.clone(), b.clone()], &b), Some("无法连接到对方"));
        b.room.as_mut().unwrap().share_problem = Some(ShareProblem::TooManyWatchers);
        let all = [a, b.clone()];
        assert_eq!(line(&all, &b), Some("观看人数已满"));
        assert_eq!(
            share_line(
                &all,
                Some(&b),
                Some(true),
                CanShare::default(),
                Some(ShareProblem::NoPermission)
            ),
            Some("没有屏幕录制权限")
        );
    }

    /// The button reads what this device can do, never its platform: on
    /// one that cannot share, 共享屏幕 does nothing and says why, and
    /// until that is known the button only waits. A share on its way
    /// still stops.
    #[test]
    fn the_share_button_offers_a_share_only_on_a_device_that_encodes() {
        let s = server(1, room(vec![member(1, 1, false)]));
        let all = std::slice::from_ref(&s);
        let button = |encodes| share_button(all, Some(&s), encodes);
        let line = |encodes| share_line(all, Some(&s), encodes, CanShare::default(), None);
        assert_eq!(button(Some(true)), ShareButton::Start);
        assert_eq!(line(Some(true)), None);
        assert_eq!(button(Some(false)), ShareButton::Unsupported);
        assert!(!button(Some(false)).enabled());
        assert_eq!(button(Some(false)).label(), "共享屏幕");
        assert_eq!(line(Some(false)), Some("此设备不支持屏幕共享"));
        let old = CanShare {
            system_too_old: true,
            ..CanShare::default()
        };
        assert_eq!(
            share_line(all, Some(&s), Some(false), old, None),
            Some("需要 Windows 11"),
            "Windows before build 20348"
        );
        assert_eq!(button(None), ShareButton::Off);
        assert_eq!(line(None), None, "no reason before the probe answers");

        let off = retrying(s.clone());
        let off_all = std::slice::from_ref(&off);
        assert_eq!(
            share_line(off_all, Some(&off), Some(false), old, None),
            None
        );
        let mut sharing = s.clone();
        sharing.room.as_mut().unwrap().share = Some(ShareSource::Screen(1));
        let sharing_all = std::slice::from_ref(&sharing);
        assert_eq!(
            share_button(sharing_all, Some(&sharing), Some(false)),
            ShareButton::Stop(sharing.key)
        );
    }

    /// A device that encodes but captures nothing, such as Windows before
    /// build 20348, has nothing to share: the button and the line read
    /// what it may capture, not only that it encodes.
    #[test]
    fn a_device_that_captures_nothing_offers_no_share() {
        let s = server(1, room(vec![member(1, 1, false)]));
        let all = std::slice::from_ref(&s);
        let can = |screen, cameras| CanShare {
            screen,
            cameras,
            ..CanShare::default()
        };
        assert!(!starts(can(false, 0)));
        assert!(starts(can(true, 0)) && starts(can(false, 1)));
        let old = CanShare {
            system_too_old: true,
            ..can(false, 0)
        };
        let line = super::share_line(all, Some(&s), Some(old), None).map(Word::get);
        assert_eq!(line, Some("需要 Windows 11"));
        assert_eq!(
            super::share_line(all, Some(&s), Some(can(true, 0)), None),
            None
        );
    }

    /// A pick shares only where 共享屏幕 was pressed: also while a login
    /// that landed in another channel goes back there, but not after the
    /// user moved or chose another channel, nor out of voice, nor while
    /// the call retries, nor after they left it.
    #[test]
    fn a_pick_holds_only_in_the_channel_where_it_was_asked() {
        let mut s = server(1, room(vec![member(1, 1, false)]));
        let asked = Asked::of(&s).unwrap();
        assert!(asked.holds(std::slice::from_ref(&s)));
        s.room.as_mut().unwrap().members[0].channel = ChannelId(2);
        assert!(!asked.holds(std::slice::from_ref(&s)), "moved");
        s.room.as_mut().unwrap().going = Some(ChannelId(1));
        assert!(asked.holds(std::slice::from_ref(&s)), "going back");
        s.room.as_mut().unwrap().members[0].channel = ChannelId(1);
        s.room.as_mut().unwrap().going = Some(ChannelId(2));
        assert!(!asked.holds(std::slice::from_ref(&s)), "going away");
        s.room.as_mut().unwrap().going = None;
        s.room.as_mut().unwrap().members[0].in_voice = false;
        assert!(!asked.holds(std::slice::from_ref(&s)), "out of voice");
        s.room.as_mut().unwrap().members[0].in_voice = true;
        let mut s = retrying(s);
        assert!(!asked.holds(std::slice::from_ref(&s)), "offline");
        s.room = None;
        assert!(!asked.holds(std::slice::from_ref(&s)), "left");
        assert!(!asked.holds(&[]), "removed");
        assert_eq!(Asked::of(&s), None);
    }

    fn goal(n: u8, kind: ShareKind) -> WatchGoal {
        WatchGoal {
            share: fixture::sharing(n, 1).id,
            sharer: UserId([n; 32]),
            kind,
            name: format!("m{n}"),
            suffix: None,
            size: None,
        }
    }

    fn feed(n: u8, ready: bool) -> Option<Feed> {
        Some(Feed {
            sharer: UserId([n; 32]),
            ready,
        })
    }

    /// The watch shows from the request: connecting until a path carries
    /// the share, not as soon as its lane opens; live then. A screen
    /// reader hears each line once.
    #[test]
    fn a_watch_connects_then_shows_its_share() {
        let mut r = room(vec![member(1, 1, false), member(2, 1, true)]);
        assert_eq!(watch(&r), None, "not asked");
        r.watch = Some(goal(2, ShareKind::Screen));
        let state = |r: &Room| watch(r).map(|w| w.state);
        assert_eq!(state(&r), Some(WatchState::Connecting));
        assert_eq!(watch(&r).unwrap().label(), "m2的屏幕，正在连接");
        r.watching = feed(2, false);
        assert_eq!(state(&r), Some(WatchState::Connecting), "a lane, no path");
        r.watching = feed(2, true);
        assert_eq!(state(&r), Some(WatchState::Live));
        assert_eq!(watch(&r).unwrap().title(), "m2的屏幕");
        assert_eq!(watch(&r).unwrap().label(), "m2的屏幕");
        r.members[1].sharing = Some(Sharing {
            kind: ShareKind::Camera,
            paused: true,
            ..fixture::sharing(2, 1)
        });
        assert_eq!(state(&r), Some(WatchState::Paused));
        assert_eq!(watch(&r).unwrap().label(), "m2的摄像头，已暂停");
    }

    /// From the press on 观看, before the core says so, the watch asked for
    /// shows as the core will say it, and none once its share ended.
    #[test]
    fn a_watch_asked_for_shows_as_the_core_will_say_it() {
        let mut r = room(vec![
            member(1, 1, false),
            member(2, 1, true),
            member(3, 1, true),
        ]);
        let share = fixture::sharing(3, 1).id;
        for (goal_before, feed_before) in [(None, None), (Some(2), feed(2, true))] {
            r.watch = goal_before.map(|n| goal(n, ShareKind::Screen));
            r.watching = feed_before;
            let asked = watch_asked(&r, share);
            r.watch = Some(goal(3, ShareKind::Screen));
            assert_eq!(asked, watch(&r));
        }
        r.members[2].sharing = None;
        assert_eq!(watch_asked(&r, share), None);
    }

    /// A picture wider than high lies, as one does until its size comes.
    #[test]
    fn a_watch_says_whether_its_picture_stands_upright() {
        let mut r = room(vec![member(1, 1, false), member(2, 1, true)]);
        for (size, upright) in [
            (None, false),
            (Some((1920, 1080)), false),
            (Some((1080, 1920)), true),
            (Some((1000, 1000)), true),
        ] {
            r.watch = Some(WatchGoal {
                size: size.map(|(width, height)| ShareLayer { width, height }),
                ..goal(2, ShareKind::Screen)
            });
            assert_eq!(watch(&r).unwrap().upright(), upright, "{size:?}");
        }
    }

    /// The mark over the picture says how far behind live the watch
    /// plays, in minutes and seconds, and whether the user holds it.
    #[test]
    fn a_watch_says_how_far_behind_live_it_plays() {
        let mut r = room(vec![member(1, 1, false), member(2, 1, true)]);
        r.watch = Some(goal(2, ShareKind::Screen));
        r.watching = feed(2, true);
        let w = |r: &Room| watch(r).unwrap();
        assert_eq!((w(&r).behind(), w(&r).paused()), (None, false));
        for (seconds, said) in [(0, "-0:00"), (20, "-0:20"), (60, "-1:00")] {
            r.playback = Playback::Behind {
                seconds,
                paused: true,
            };
            assert_eq!(
                (w(&r).behind().as_deref(), w(&r).paused()),
                (Some(said), true)
            );
        }
        r.playback = Playback::Behind {
            seconds: 9,
            paused: false,
        };
        assert_eq!(
            (w(&r).behind().as_deref(), w(&r).paused()),
            (Some("-0:09"), false)
        );
    }

    /// The watch passes on how far back it can go. Its progress line is a
    /// minute across, live at its right end, and a drag stops at what is
    /// kept and at the line's ends.
    #[test]
    fn the_progress_line_reaches_back_to_what_is_kept() {
        let mut r = room(vec![member(1, 1, false), member(2, 1, true)]);
        r.watch = Some(goal(2, ShareKind::Screen));
        r.reach = 25;
        let reach = watch(&r).unwrap().reach;
        assert_eq!([60, 45, 0].map(scrub::fraction), [0.0, 0.25, 1.0]);
        for (at, back) in [(1.0, 0), (0.99, 1), (0.75, 15), (0.5, 25), (0.0, 25)] {
            assert_eq!(scrub::seconds(at, reach), back, "at {at}");
        }
        assert_eq!([-0.5, 1.5].map(|f| scrub::seconds(f, 60)), [60, 0]);
        assert_eq!(scrub::seconds(0.2, 0), 0, "nothing kept");
        for s in 0..=60 {
            assert_eq!(scrub::seconds(scrub::fraction(s), 60), s, "round trip");
        }
        assert_eq!([7, 60].map(scrub::label), ["-0:07", "-1:00"]);
    }

    /// Back after a dropped link, the server has not listed its shares
    /// yet; or the sharer's link dropped, and the core waits for them to
    /// share again. The watch connects, keeps the kind it had, not a
    /// screen, and the sharer's name, also once they left.
    #[test]
    fn a_watch_connects_while_its_share_is_not_known_to_run() {
        let mut r = room(vec![member(1, 1, false), member(2, 1, false)]);
        r.shares_known = false;
        r.watch = Some(goal(2, ShareKind::Camera));
        let w = watch(&r).unwrap();
        assert_eq!(w.state, WatchState::Connecting);
        assert_eq!(w.title(), "m2的摄像头");
        r.shares_known = true;
        r.members.pop();
        let w = watch(&r).unwrap();
        assert_eq!(w.state, WatchState::Connecting);
        assert_eq!(w.label(), "m2的摄像头，正在连接");
    }

    /// While a new watch connects, the screen still shows the share watched
    /// before, so the watch names that one, never the new sharer over the
    /// old sharer's pictures.
    #[test]
    fn a_watch_names_whose_pictures_show() {
        let mut r = room(vec![
            member(1, 1, false),
            member(2, 1, true),
            member(3, 1, true),
        ]);
        r.members[2].sharing = Some(Sharing {
            kind: ShareKind::Camera,
            ..fixture::sharing(3, 1)
        });
        r.watch = Some(goal(3, ShareKind::Camera));
        r.watching = feed(2, true);
        let w = watch(&r).unwrap();
        assert_eq!((w.sharer, w.shows), (UserId([3; 32]), UserId([2; 32])));
        assert_eq!(w.state, WatchState::Connecting);
        assert_eq!(w.label(), "m2的屏幕，正在连接");
        r.watching = feed(3, true);
        let w = watch(&r).unwrap();
        assert_eq!((w.shows, w.state), (UserId([3; 32]), WatchState::Live));
        assert_eq!(w.title(), "m3的摄像头");
    }

    /// Every 观看 asks one rule: another person's share in this user's
    /// channel, with room for one more watcher or watched by this user
    /// already, on a device that decodes.
    #[test]
    fn a_full_share_or_one_elsewhere_is_not_watched() {
        let mut r = room(vec![
            member(1, 1, false),
            member(2, 1, true),
            member(3, 2, true),
        ]);
        let can = |r: &Room, n: usize| can_watch(r, &r.members[n], true);
        assert!(can(&r, 1));
        assert!(!can(&r, 2), "in another channel");
        r.members[1].sharing.as_mut().unwrap().full = true;
        assert!(!can(&r, 1), "full");
        r.watch = Some(goal(2, ShareKind::Screen));
        assert!(can(&r, 1), "watched by this user already");
    }

    /// A notification's 观看 watches once this user is in the share's
    /// channel; it waits while the server has not listed its shares, and
    /// is forgotten once the share ended or is full.
    #[test]
    fn a_watch_a_notification_asked_for_waits_then_watches_or_is_forgotten() {
        let two = fixture::sharing(2, 1).id;
        let at = |r: Room| [server(1, r)];
        let key = ServerKey([1; 32]);
        let away = at(room(vec![member(1, 2, false), member(2, 1, true)]));
        assert_eq!(pending(&away, key, two, true), Pending::Wait);
        let here = at(room(vec![member(1, 1, false), member(2, 1, true)]));
        assert!(
            matches!(pending(&here, key, two, true), Pending::Watch(m) if m.id == UserId([2; 32]))
        );
        assert_eq!(
            pending(&here, key, two, false),
            Pending::Forget,
            "no decoder"
        );
        let mut unlisted = room(vec![member(1, 1, false)]);
        unlisted.shares_known = false;
        assert_eq!(pending(&at(unlisted), key, two, true), Pending::Wait);
        let ended = at(room(vec![member(1, 1, false), member(2, 1, false)]));
        assert_eq!(pending(&ended, key, two, true), Pending::Forget);
        // Out of voice no watch comes, so 加入语音 later starts none.
        let mut out = room(vec![member(1, 2, false), member(2, 1, true)]);
        out.members[0].in_voice = false;
        assert_eq!(pending(&at(out.clone()), key, two, true), Pending::Forget);
        // Nor once the server lists the shares.
        out.members.truncate(1);
        out.shares_known = false;
        assert_eq!(pending(&at(out), key, two, true), Pending::Forget);
    }

    /// Out of voice this user watches nothing, as the server lets no one
    /// out of it watch: no 观看 shows. The stage shows the shares of the
    /// channel whose chat shows.
    #[test]
    fn out_of_voice_nothing_is_watched_and_the_stage_shows_the_viewed_channels_shares() {
        let mut r = room(vec![
            member(1, 1, false),
            member(2, 1, true),
            member(3, 2, true),
        ]);
        let share = r.members[1].sharing.unwrap();
        assert!(may_watch(&r, UserId([2; 32]), &share, true));
        r.members[0].in_voice = false;
        assert!(!may_watch(&r, UserId([2; 32]), &share, true));
        let names =
            |r: &Room| -> Vec<String> { live_notes(r).into_iter().map(|m| m.name).collect() };
        assert_eq!(names(&r), ["m2"], "this user's channel while it shows");
        r.viewing = Some(ChannelId(2));
        assert_eq!(names(&r), ["m3"]);
    }

    /// 共享声音 shows only where the device carries a screen's or a
    /// window's sound, and never for a camera's share.
    #[test]
    fn the_share_sound_switch_shows_only_where_the_sound_goes() {
        let can = |sound| CanShare {
            screen: true,
            sound,
            cameras: 1,
            system_too_old: false,
        };
        let camera = ShareSource::Camera(Lens::Back);
        assert!(offers_share_sound(can(true), None), "before a share");
        assert!(offers_share_sound(can(true), Some(&ShareSource::Window(3))));
        assert!(offers_share_sound(can(true), Some(&ShareSource::Screen(0))));
        assert!(!offers_share_sound(can(true), Some(&camera)));
        assert!(!offers_share_sound(can(false), None), "a device without it");
        assert!(!offers_share_sound(
            can(false),
            Some(&ShareSource::Screen(0))
        ));
    }

    /// A phone offers what it can share, its screen first; one that can
    /// share nothing shows no button. A camera share switches lenses or
    /// stops, from any call and while its channel is full, and only
    /// stops on a phone with one camera; a screen share only stops.
    #[test]
    fn a_phone_offers_its_screen_and_camera_and_switches_lenses() {
        let s = server(1, room(vec![member(1, 1, false)]));
        let all = std::slice::from_ref(&s);
        let can = |screen, cameras| CanShare {
            screen,
            sound: screen,
            cameras,
            system_too_old: false,
        };
        let offered =
            |all: &[Server], can| phone_choices(all, Some(all[0].key), Some(&all[0]), can);
        use PhoneShare::{Camera, Screen, Stop, SwitchLens};
        assert_eq!(offered(all, can(true, 2)), [Screen, Camera]);
        let other = server(2, room(vec![member(1, 1, false)]));
        assert_eq!(
            phone_choices(all, Some(other.key), Some(&s), can(true, 2)),
            [],
            "another server's page"
        );
        assert_eq!(offered(all, can(true, 1)), [Screen, Camera]);
        assert_eq!(offered(all, can(false, 2)), [Camera], "before iOS 27");
        assert_eq!(offered(all, can(false, 0)), []);
        assert_eq!(Screen.label(), "屏幕");
        let off = retrying(s.clone());
        assert_eq!(offered(&[off], can(true, 2)), [], "the call is down");

        let mut sharing = s.clone();
        let front = ShareSource::Camera(Lens::Front);
        sharing.room.as_mut().unwrap().share = Some(front.clone());
        let all = [sharing.clone()];
        assert!(shares_camera(&all));
        assert_eq!(offered(&all, can(true, 2)), [SwitchLens, Stop]);
        assert_eq!(offered(&all, can(true, 1)), [Stop], "one camera");
        let back = switched(&front).unwrap();
        assert_eq!(back, ShareSource::Camera(Lens::Back));
        assert_eq!(switched(&back), Some(front));

        sharing.room.as_mut().unwrap().share = Some(ShareSource::Screen(0));
        assert!(!shares_camera(std::slice::from_ref(&sharing)));
        assert_eq!(offered(&[sharing], can(true, 2)), [Stop]);
        assert_eq!(switched(&ShareSource::Screen(0)), None);
    }

    /// The screen stays on while a watched picture moves, on any server,
    /// and while this user shares a camera; a held picture, a share of the
    /// screen and a call alone let it turn off.
    #[test]
    fn a_moving_watch_and_a_camera_share_keep_the_screen_on() {
        let call = server(1, room(vec![member(1, 1, false)]));
        let kept = |r: Room| keeps_screen_on(&[call.clone(), server(2, r)]);
        let mut r = room(vec![member(1, 1, false), member(2, 1, true)]);
        assert!(!kept(r.clone()));
        r.watch = Some(goal(2, ShareKind::Screen));
        assert!(!kept(r.clone()), "no picture yet");
        r.watching = feed(2, true);
        assert!(kept(r.clone()));
        r.playback = Playback::Behind {
            seconds: 9,
            paused: true,
        };
        assert!(!kept(r.clone()), "held");
        r.watch = None;
        r.share = Some(ShareSource::Camera(Lens::Back));
        assert!(kept(r.clone()));
        r.share = Some(ShareSource::Screen(0));
        assert!(!kept(r));
    }

    /// The call's strip names a watch on a server out of view, and nothing
    /// for the one in view.
    #[test]
    fn a_watch_out_of_view_is_named_in_the_voice_panel() {
        let mut r = room(vec![member(1, 1, false), member(2, 1, true)]);
        r.watch = Some(goal(2, ShareKind::Screen));
        let (a, b) = (server(1, r), server(2, room(vec![member(1, 1, false)])));
        let all = [a.clone(), b.clone()];
        let (key, away) = watch_away(&all, Some(b.key)).unwrap();
        assert_eq!((key, away.name.as_str()), (a.key, "m2"));
        assert_eq!(watch_away(&all, Some(a.key)), None);
    }

    /// The menu offers 原始 and each size that would shrink the source, as
    /// a share is never scaled up; a choice that would not shrink it shows
    /// as 原始, which it then is.
    #[test]
    fn the_quality_menu_offers_only_sizes_that_shrink_the_source() {
        use ShareQuality::*;
        let labels = |size| -> Vec<_> { qualities(size).into_iter().map(quality_label).collect() };
        assert_eq!(labels(Some((3840, 2160))), ["原始", "1080p", "720p"]);
        assert_eq!(labels(Some((2560, 1440))), ["原始", "1080p", "720p"]);
        assert_eq!(labels(Some((3440, 1440))), ["原始", "1080p", "720p"]);
        assert_eq!(labels(Some((1280, 720))), ["原始"]);
        // A box holds an upright picture on its side.
        assert_eq!(labels(Some((2160, 3840))), ["原始", "1080p", "720p"]);
        assert_eq!(labels(Some((1080, 1920))), ["原始", "720p"]);
        assert_eq!(labels(Some((700, 1000))), ["原始"]);
        assert_eq!(labels(None).len(), 3, "an unknown size, every choice");
        assert_eq!(quality_shown(P1080, Some((2560, 1440))), P1080);
        assert_eq!(quality_shown(P1080, Some((1920, 1080))), Original);
        assert_eq!(quality_shown(P720, Some((1280, 720))), Original);
    }

    /// The frame rate menu offers only what the device sends; a choice it
    /// does not send shows as the most it does. The bitrate menu starts
    /// at 自动, and the watch quality menu names each layer by its lines.
    #[test]
    fn the_frame_rate_bitrate_and_layer_menus() {
        use howl_client::{ShareBitrate, ShareFps, ShareLayer};
        let labels = |most| -> Vec<_> { fps_choices(most).into_iter().map(fps_label).collect() };
        assert_eq!(labels(120), ["15 fps", "30 fps", "60 fps", "120 fps"]);
        assert_eq!(labels(60), ["15 fps", "30 fps", "60 fps"]);
        assert_eq!(fps_shown(ShareFps::F120, 60), ShareFps::F60);
        assert_eq!(fps_shown(ShareFps::F30, 60), ShareFps::F30);
        let rates: Vec<_> = bitrate_choices().into_iter().map(bitrate_label).collect();
        assert_eq!(
            rates,
            ["自动", "2 Mbps", "4 Mbps", "8 Mbps", "16 Mbps", "30 Mbps"]
        );
        assert_eq!(ShareBitrate::default(), ShareBitrate::Auto);
        let offered = [(1920, 1080), (1280, 720), (360, 640)]
            .map(|(width, height)| ShareLayer { width, height })
            .to_vec();
        let mut layers = WatchLayers {
            offered,
            getting: Some(1),
            chosen: None,
        };
        let menu = layer_menu(&layers);
        let names: Vec<_> = menu.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(names, ["自动（720p）", "1080p", "720p", "360p"]);
        assert_eq!(menu[2].layer, Some(1));
        let checked: Vec<_> = menu.iter().filter(|c| c.checked).collect();
        assert_eq!(checked, [&menu[0]], "自动 is chosen");
        assert_eq!(layer_shown(&layers), "自动（720p）");

        layers.chosen = Some(2);
        assert_eq!(layer_shown(&layers), "360p");
        let menu = layer_menu(&layers);
        assert!(menu[3].checked);
        assert_eq!(menu[0].label, "自动", "names what comes only while chosen");

        layers.getting = None;
        layers.chosen = None;
        assert_eq!(layer_shown(&layers), "自动", "nothing comes yet");
        layers.offered.truncate(1);
        assert_eq!(layer_menu(&layers), [], "one layer, nothing to choose");
    }

    /// The sharer hears who watches by name, in list order; nothing while
    /// this user shares nowhere.
    #[test]
    fn the_watchers_are_named_while_this_user_shares() {
        let mut r = room(vec![
            member(1, 1, true),
            member(3, 1, false),
            member(2, 1, false),
        ]);
        r.watchers = vec![UserId([3; 32]), UserId([2; 32])];
        assert_eq!(watchers(&r), Vec::<String>::new(), "not sharing");
        assert_eq!(my_watchers(&[server(1, r.clone())]), None);
        r.share = Some(ShareSource::Window(7));
        assert_eq!(watchers(&r), ["m2", "m3"]);
        let all = [server(1, room(vec![])), server(2, r)];
        assert_eq!(my_watchers(&all), Some(vec!["m2".into(), "m3".into()]));
        let names = |n: usize| -> Vec<String> { (0..n).map(|i| format!("m{i}")).collect() };
        assert_eq!(strings::watched_by(&names(0)), "无人观看");
        assert_eq!(strings::watched_by(&names(1)), "m0 正在观看");
        assert_eq!(strings::watched_by(&names(2)), "m0、m1 正在观看");
        assert_eq!(strings::watched_by(&names(3)), "m0、m1 等 3 人正在观看");
        assert_eq!(strings::watched_by_all(&names(3)), "m0、m1、m2 正在观看");
    }
}
