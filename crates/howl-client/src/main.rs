use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::BufRead;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use howl_client::{
    Action, AdminChange, Audio, ChannelId, Client, Codec, Delivery, DeviceVideo, Hash, ImageError,
    Img, ImgState, Invite, NoticeKind, Reach, Room, Sent, ServerKey, ShareBitrate, ShareFps,
    ShareId, ShareProblem, ShareQuality, ShareSource, ShareStats, Source, Status, Threshold,
    Update, UserId, Via, config_dir, parse_key, read_image,
};
use howl_proto::cli;

mod device;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod screen;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[path = "no_screen.rs"]
mod screen;

#[derive(Default)]
struct Args {
    list_devices: bool,
    list_windows: bool,
    server: Option<String>,
    server_key: Option<[u8; 32]>,
    invite: Option<Invite>,
    name: Option<String>,
    config: PathBuf,
    tone: bool,
    meter: bool,
    input: Option<String>,
    output: Option<String>,
    silent: bool,
    share: Option<ShareSource>,
    /// Left out, the saved quality holds.
    quality: Option<ShareQuality>,
    /// Left out, the saved frame rate and bitrate hold.
    fps: Option<ShareFps>,
    bitrate: Option<ShareBitrate>,
    layer: Option<u8>,
    stats: bool,
    codec: Option<Codec>,
    watch: Option<String>,
    preview: bool,
    window: bool,
    report: Option<Duration>,
}

fn help() -> String {
    format!(
        "\
Joins the call on a Howl server and prints who is online

Usage: howl-client [OPTIONS]

Options:
      --list-devices             Lists the input and output devices, marking the defaults with *, and exits
      --list-windows             Lists the displays and windows --share screen:N and window:N may show, and exits (macOS and Windows)
      --server <SERVER>          host:port
      --server-key <SERVER_KEY>  The server key in hex, as the server prints it
      --invite <INVITE>          A howl:// invite link, in place of --server and --server-key
      --name <NAME>              Your name
      --config <CONFIG>          Holds your identity; made when missing [default: {config:?}]
      --tone                     Sends a 440 Hz test tone, 200 ms of each second, instead of the microphone
      --meter                    Prints the Unix time in ms each time the microphone (or tone) or the speaker turns loud
      --input <INPUT>            Overrides the microphone for this run only (not saved): a name, part of one, or a UID from --list-devices. Without it, uses the saved device or follows the system default
      --output <OUTPUT>          Overrides the speaker for this run only (not saved), as for --input
      --silent                   Opens no audio device: chat, presence and video only
      --share <SHARE>            Shares with your channel: `test`, stamped test pictures at 1080p60, `test:WIDTHxHEIGHT@FPS`, `window:NUMBER`, a window by its window server number, or `screen:NUMBER`, a display by its number
      --quality <QUALITY>        The largest picture a share sends, saved for the next runs: original, 1080p or 720p. Without it, the saved one (at first 1080p)
      --fps <FPS>                The pictures a second a share sends, saved for the next runs: 15, 30, 60 or 120, at most what the device makes. Without it, the saved one (at first 60)
      --bitrate <BITRATE>        The most a share's largest layer sends, saved for the next runs: auto, or 2, 4, 8, 16 or 30 Mbit/s. Without it, the saved one (at first auto)
      --layer <LAYER>            The layer of the watched share to get, 0 the largest; without it, the largest the path carries
      --stats                    Prints, each second, the stats of the share you send and the one you watch
      --codec <CODEC>            Encodes only this codec, h264 or h265, where the device has it, and decodes only it and h264, which every sharer takes. A share held to h265 takes no watcher that decodes only h264
      --watch <WATCH>            Watches this user's share whenever they share in your channel
      --preview                  Shows your own share's top layer as it goes out, beside the share you watch. --window shows both in its window; --report without --window counts each apart, its lines start with `video preview:`
      --window                   Shows the share you watch in a window (macOS)
      --report <SECONDS>         Prints, each SECONDS, how many pictures the window showed, or without --window each decoder gave, and how long each took from its stamp; without --window also each new picture size (macOS and Windows)
  -h, --help                     Print help

Type a line to say it in your channel, or /mute, /unmute, /sound off, /sound on, /join <channel id>, /input [NAME], /output [NAME] (no NAME: the system default), /invite [admin], /members, /admin <key>, /unadmin <key>, /remove <key>, /server-name <name>, /share SOURCE (as for --share), /share off, /watch NAME, /watch off, /preview on, /preview off, /attach <file> (a picture if it is one), /open-image <hash>, /avatar <file>|none, /server-avatar <file>|none, /server-icon <file>|none, /channel-icon <channel id> <file>|none, /threshold auto|<dBFS>, /meter on, /meter off or /quit.
",
        config = config_dir(),
    )
}

/// Reads the command line `args`, the program's name first: `None` for
/// --help.
fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Option<Args>, cli::Error> {
    use cli::Arg::*;
    let mut args = cli::Args::new(args, &[]);
    let mut a = Args {
        config: config_dir(),
        ..Args::default()
    };
    while let Some(arg) = args.next_arg()? {
        match arg {
            Short('h') | Long("help") => return Ok(None),
            Long("list-devices") => a.list_devices = true,
            Long("list-windows") => a.list_windows = true,
            Long("server") => a.server = Some(args.string()?),
            Long("server-key") => {
                let key = args.read(|s| parse_key(s).ok_or("expected 64 hex digits"));
                a.server_key = Some(key?);
            }
            Long("invite") => {
                let invite = args.read(|s| Invite::parse(s).ok_or("expected a howl:// link"));
                a.invite = Some(invite?);
            }
            Long("name") => a.name = Some(args.string()?),
            Long("config") => a.config = args.value()?.into(),
            Long("tone") => a.tone = true,
            Long("meter") => a.meter = true,
            Long("input") => a.input = Some(args.string()?),
            Long("output") => a.output = Some(args.string()?),
            Long("silent") => a.silent = true,
            Long("share") => {
                let share = args
                    .read(|s| source(s).ok_or("expected test, test:WxH@FPS, window:N or screen:N"));
                a.share = Some(share?);
            }
            Long("quality") => a.quality = Some(args.read(quality)?),
            Long("fps") => a.fps = Some(args.read(fps)?),
            Long("bitrate") => a.bitrate = Some(args.read(bitrate)?),
            Long("layer") => {
                let layer = args.read(|s| {
                    s.parse()
                        .ok()
                        .filter(|l| *l < 3)
                        .ok_or("expected 0, 1 or 2")
                });
                a.layer = Some(layer?);
            }
            Long("stats") => a.stats = true,
            Long("codec") => {
                let codec = args.read(|s| match s {
                    "h264" => Ok(Codec::H264),
                    "h265" => Ok(Codec::H265),
                    _ => Err("expected h264 or h265"),
                });
                a.codec = Some(codec?);
            }
            Long("watch") => a.watch = Some(args.string()?),
            Long("preview") => a.preview = true,
            Long("window") => a.window = true,
            Long("report") => a.report = Some(args.read(seconds)?),
            _ => return Err(arg.unexpected()),
        }
    }
    let apart = |option: &str, others: &[&str]| match others.iter().find(|o| args.has(o)) {
        Some(other) if args.has(option) => Err(format!("'{option}' cannot be used with '{other}'")),
        _ => Ok(()),
    };
    if let Some(alone) = ["--list-devices", "--list-windows"]
        .into_iter()
        .find(|o| args.has(o))
        && args.options() > 1
    {
        return Err(format!("'{alone}' cannot be used with other options").into());
    }
    apart("--invite", &["--server", "--server-key"])?;
    apart("--silent", &["--tone", "--meter", "--input", "--output"])?;
    if !a.list_devices && !a.list_windows {
        if a.name.is_none() {
            return Err("--name is missing".into());
        }
        if a.invite.is_none() && (a.server.is_none() || a.server_key.is_none()) {
            return Err("--server and --server-key, or --invite, are missing".into());
        }
    }
    Ok(Some(a))
}

/// A period of more than 0 seconds that a `Duration` holds.
fn seconds(s: &str) -> Result<Duration, &'static str> {
    let seconds = s
        .parse()
        .ok()
        .and_then(|s| Duration::try_from_secs_f64(s).ok());
    seconds
        .filter(|d| !d.is_zero())
        .ok_or("expected a number of seconds above 0")
}

fn quality(s: &str) -> Result<ShareQuality, &'static str> {
    Ok(match s {
        "original" => ShareQuality::Original,
        "1080p" => ShareQuality::P1080,
        "720p" => ShareQuality::P720,
        _ => return Err("expected original, 1080p or 720p"),
    })
}

fn fps(s: &str) -> Result<ShareFps, &'static str> {
    (ShareFps::ALL.into_iter())
        .find(|f| s.parse() == Ok(f.fps()))
        .ok_or("expected 15, 30, 60 or 120")
}

fn bitrate(s: &str) -> Result<ShareBitrate, &'static str> {
    (ShareBitrate::ALL.into_iter())
        .find(|b| match b.mbps() {
            Some(mbps) => s.parse() == Ok(mbps),
            None => s == "auto",
        })
        .ok_or("expected auto, 2, 4, 8, 16 or 30")
}

/// A share's source as --share and /share name it.
fn source(s: &str) -> Option<ShareSource> {
    if s == "test" {
        return Some(ShareSource::Test {
            width: 1920,
            height: 1080,
            fps: 60,
        });
    }
    if let Some(n) = s.strip_prefix("window:") {
        return Some(ShareSource::Window(n.parse().ok()?));
    }
    if let Some(n) = s.strip_prefix("screen:") {
        return Some(ShareSource::Screen(n.parse().ok()?));
    }
    let (size, fps) = s.strip_prefix("test:")?.split_once('@')?;
    let (width, height) = size.split_once('x')?;
    Some(ShareSource::Test {
        width: width.parse().ok()?,
        height: height.parse().ok()?,
        fps: fps.parse().ok()?,
    })
}

enum Input {
    Update(Box<Update>),
    Goal(Goal),
    Quit,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = match parse(std::env::args_os()) {
        Ok(Some(args)) => args,
        Ok(None) => {
            print!("{}", help());
            return Ok(());
        }
        Err(e) => {
            eprintln!("error: {e}\n\nFor more information, try '--help'.");
            std::process::exit(2);
        }
    };
    if args.list_windows {
        return screen::list();
    }
    if args.list_devices {
        return device::list();
    }
    if !args.window && args.report.is_none() {
        // Shares, and decodes a watched share without showing it.
        return run(args, DeviceVideo::new(|_, _| {}, |_| {}));
    }
    screen::run(args.window, args.report, move |video| {
        if let Err(e) = run(args, video) {
            eprintln!("{e}");
        }
    })
}

fn run(args: Args, video: DeviceVideo) -> Result<(), Box<dyn std::error::Error>> {
    let video = video.only(args.codec);
    let Some(name) = args.name.clone() else {
        return Err("--name is missing".into());
    };
    let given = (args.invite.clone(), args.server.clone(), args.server_key);
    let (addr, key, token, channel) = match given {
        (Some(invite), ..) => (invite.addr, invite.key.0, invite.token, invite.channel),
        (None, Some(addr), Some(key)) => (addr, key, None, None),
        _ => return Err("--server and --server-key go together".into()),
    };
    let (tx, rx) = mpsc::channel();
    let to_main = tx.clone();
    let sink = move |updates: Vec<Update>| {
        for update in updates {
            let _ = to_main.send(Input::Update(Box::new(update)));
        }
    };
    let (client, call) = if args.silent {
        (
            Client::start(&args.config, Box::new(()), Arc::new(video), sink)?,
            None,
        )
    } else {
        let (media, call) = device::open(&args)?;
        let client = Client::start(&args.config, Box::new(media), Arc::new(video), sink)?;
        (client, Some(call))
    };
    let server = ServerKey(key);
    client.act(Action::SetName(name));
    client.act(Action::AddServer {
        key: server,
        addr,
        invite: token,
        channel,
    });
    client.act(Action::SetActive(server));
    client.act(Action::Connect(server));
    if let Some(quality) = args.quality {
        client.act(Action::ShareQuality(quality));
    }
    if args.preview {
        client.act(Action::Preview(true));
    }
    if let Some(fps) = args.fps {
        client.act(Action::ShareFps(fps));
    }
    if let Some(bitrate) = args.bitrate {
        client.act(Action::ShareBitrate(bitrate));
    }
    if args.stats {
        client.act(Action::ShowStats(true));
    }
    let layer = args.layer;
    let here = Arc::new(Mutex::new(None));
    let shown_here = here.clone();
    let to_goals = tx.clone();
    let acting = &client;
    std::thread::scope(|s| {
        s.spawn(move || {
            let mut shown = Shown::new(server, shown_here);
            let mut goals = Goals {
                share: args.share,
                watch: args.watch,
                sharer: None,
            };
            let mut room = None;
            loop {
                let update = match rx.recv() {
                    Ok(Input::Update(update)) => {
                        if let Update::Servers(servers) = &*update {
                            room = (servers.iter())
                                .find(|s| s.key == server)
                                .and_then(|s| s.room.clone());
                        }
                        Some(update)
                    }
                    Ok(Input::Goal(goal)) => {
                        if let (Goal::Watch(Some(name)), Some(room)) = (&goal, &room)
                            && !room.members.iter().any(|m| &m.name == name)
                        {
                            eprintln!("no one here is named {name}");
                        }
                        if let Some(end) = goals.replace(server, goal) {
                            acting.act(end);
                        }
                        None
                    }
                    Ok(Input::Quit) | Err(_) => break,
                };
                if let Some(room) = &room {
                    for action in goals.due(server, room) {
                        let watches = matches!(action, Action::Watch { share: Some(_), .. });
                        acting.act(action);
                        if watches && layer.is_some() {
                            acting.act(Action::WatchLayer { server, layer });
                        }
                    }
                }
                if let Some(update) = update {
                    shown.print(*update);
                }
            }
        });
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(res) = call.as_ref().and_then(|c| c.command(line)) {
                match res {
                    Ok(action) => client.act(action),
                    Err(error) => println!("{error}"),
                }
                continue;
            }
            match command(server, line) {
                Some(Command::Act(action)) => client.act(action),
                Some(Command::Goal(goal)) => {
                    let _ = to_goals.send(Input::Goal(goal));
                }
                Some(Command::Say(text)) => {
                    if let Some(channel) = *here.lock().unwrap() {
                        print_unsent(client.say(server, channel, text, None, None));
                    }
                }
                Some(Command::Attach(name, path)) => {
                    if let Some(channel) = *here.lock().unwrap() {
                        let source = Source::Path(path);
                        print_unsent(client.attach(server, channel, name, source, None));
                    }
                }
                Some(Command::Unread(path, why)) => eprintln!("cannot use {path}: {why:?}"),
                Some(Command::Quit) => break,
                None => eprintln!("unknown command: {line}"),
            }
        }
        let _ = tx.send(Input::Quit);
    });
    drop(client);
    if let Some(call) = call {
        call.end();
    }
    Ok(())
}

/// What --share and --watch, and then /share and /watch, ask for, which
/// the core takes only in a room: the share once this user is in one,
/// and a watch of the named user each time one of that name starts to
/// share in this user's channel.
struct Goals {
    share: Option<ShareSource>,
    watch: Option<String>,
    /// The share of that name's at the last update.
    sharer: Option<ShareId>,
}

/// A `/share` or `/watch`: `None` is off.
enum Goal {
    Share(Option<ShareSource>),
    Watch(Option<String>),
}

impl Goals {
    /// Puts `goal` in place of what was asked of its kind before, and
    /// gives what ends that at once; a new one starts in `due`.
    fn replace(&mut self, server: ServerKey, goal: Goal) -> Option<Action> {
        match goal {
            Goal::Share(source) => {
                let off = source.is_none();
                self.share = source;
                off.then_some(Action::StopShare(server))
            }
            Goal::Watch(name) => {
                let off = name.is_none();
                (self.watch, self.sharer) = (name, None);
                off.then_some(Action::Watch {
                    server,
                    share: None,
                })
            }
        }
    }

    fn due(&mut self, server: ServerKey, room: &Room) -> Vec<Action> {
        let Some(here) = room
            .members
            .iter()
            .find(|m| m.id == room.me)
            .map(|m| m.channel)
        else {
            return Vec::new();
        };
        let share = (self.share.take()).map(|source| Action::Share {
            server,
            // The core takes a share only for the channel a move goes to.
            channel: room.going.unwrap_or(here),
            source,
        });
        let sharer = (self.watch.as_ref())
            .and_then(|name| {
                (room.members.iter())
                    .filter(|m| &m.name == name)
                    .find_map(|m| m.sharing.filter(|s| s.channel == here))
            })
            .map(|s| s.id);
        let watch = (sharer.filter(|_| sharer != self.sharer)).map(|share| Action::Watch {
            server,
            share: Some(share),
        });
        self.sharer = sharer;
        share.into_iter().chain(watch).collect()
    }
}

/// Prints why the core kept no message, once it answers; a message kept
/// prints with the chat.
fn print_unsent(sent: impl Future<Output = Sent> + Send + 'static) {
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().build();
        if let Ok(Err(why)) = rt.map(|rt| rt.block_on(sent)) {
            println!("not sent: {why:?}");
        }
    });
}

enum Command {
    Act(Action),
    Goal(Goal),
    /// Into the channel this user was last seen in.
    Say(String),
    /// A file's name and path, into the channel as `Say`.
    Attach(String, std::path::PathBuf),
    /// A file that would not read, or is too large to.
    Unread(String, ImageError),
    Quit,
}

/// `None` for an unknown command.
fn command(server: ServerKey, line: &str) -> Option<Command> {
    if let Some(command) = image_command(server, line) {
        return Some(command);
    }
    let action = match line {
        "/quit" => return Some(Command::Quit),
        "/mute" => Action::SetMuted(true),
        "/unmute" => Action::SetMuted(false),
        "/sound off" => Action::SetSoundOff(true),
        "/sound on" => Action::SetSoundOff(false),
        "/preview on" => Action::Preview(true),
        "/preview off" => Action::Preview(false),
        "/members" => Action::ListMembers(server),
        "/invite" => Action::CreateInvite {
            server,
            days: 7,
            admin: false,
            request: 0,
        },
        "/invite admin" => Action::CreateInvite {
            server,
            days: 7,
            admin: true,
            request: 0,
        },
        "/meter on" => Action::Meter(true),
        "/meter off" => Action::Meter(false),
        "/threshold auto" => Action::SetThreshold(Threshold::Auto),
        "/share off" => return Some(Command::Goal(Goal::Share(None))),
        "/watch off" => return Some(Command::Goal(Goal::Watch(None))),
        _ if !line.starts_with('/') => return Some(Command::Say(line.into())),
        _ => {
            let (word, rest) = line.split_once(' ')?;
            let rest = rest.trim();
            match word {
                "/watch" => return Some(Command::Goal(Goal::Watch(Some(line[7..].into())))),
                "/share" => return Some(Command::Goal(Goal::Share(Some(source(&line[7..])?)))),
                "/join" => Action::Join {
                    server,
                    channel: ChannelId(line[6..].parse().ok()?),
                },
                "/threshold" => Action::SetThreshold(Threshold::Level(rest.parse().ok()?)),
                "/admin" | "/unadmin" => Action::Admin {
                    server,
                    change: AdminChange::SetAdmin {
                        user: UserId(parse_key(rest)?),
                        admin: word == "/admin",
                    },
                },
                "/remove" => Action::Admin {
                    server,
                    change: AdminChange::Remove(UserId(parse_key(rest)?)),
                },
                "/server-name" => Action::Admin {
                    server,
                    change: AdminChange::ServerName(rest.to_owned()),
                },
                _ => return None,
            }
        }
    };
    Some(Command::Act(action))
}

/// The commands that take an image file; `None` for any other line.
fn image_command(server: ServerKey, line: &str) -> Option<Command> {
    let (word, rest) = line.split_once(' ')?;
    let rest = rest.trim();
    // The file's bytes, or `none` for no image.
    let file = |arg: &str| match arg {
        "none" => Ok(None),
        path => read_image(path.as_ref())
            .map(Some)
            .map_err(|why| (path.into(), why)),
    };
    let act = |image: Result<Option<Vec<u8>>, (String, ImageError)>,
               action: &dyn Fn(_) -> Action| {
        image.map_or_else(
            |(path, why)| Command::Unread(path, why),
            |image| Command::Act(action(image)),
        )
    };
    let admin = |change| Action::Admin { server, change };
    Some(match word {
        "/attach" => {
            let path = std::path::PathBuf::from(rest);
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            Command::Attach(name.unwrap_or_default(), path)
        }
        "/open-image" => Command::Act(Action::OpenImage {
            server,
            image: Hash::parse(rest)?,
        }),
        "/avatar" => act(file(rest), &|image| Action::SetAvatar {
            server: None,
            image,
        }),
        "/server-avatar" => act(file(rest), &|image| Action::SetAvatar {
            server: Some(server),
            image,
        }),
        "/server-icon" => act(file(rest), &|image| admin(AdminChange::ServerIcon(image))),
        "/channel-icon" => {
            let (channel, path) = rest.split_once(' ')?;
            let channel = ChannelId(channel.parse().ok()?);
            act(file(path.trim()), &|image| {
                admin(AdminChange::ChannelIcon { channel, image })
            })
        }
        _ => return None,
    })
}

/// An image as the tests read it: its hash, then where it is.
fn img(img: &Img) -> String {
    match &img.state {
        ImgState::Loading => format!("{} loading", img.hash),
        ImgState::Ready(path) => format!("{} ready {}", img.hash, path.display()),
        ImgState::Gone => format!("{} gone", img.hash),
    }
}

/// One line for the share watched and one for the share sent, as --stats
/// prints them.
fn print_stats(stats: &ShareStats) {
    let mbps = |bps: u32| f64::from(bps) / 1e6;
    let reach = |r: Reach| match r {
        Reach::V6 => "v6",
        Reach::Lan => "lan",
        Reach::V4 => "v4",
    };
    let path = |via: Option<Via>, offered: Option<Reach>| {
        let via = match via {
            None => "-",
            Some(Via::Relay) => "relay",
            Some(Via::Direct(r)) => reach(r),
        };
        format!("via {via} offered {}", offered.map_or("-", reach))
    };
    let rtt = |ms: Option<u32>| ms.map_or("-".into(), |ms| format!("{ms} ms"));
    if let Some(w) = &stats.watch {
        let size = w
            .size
            .map_or("-".into(), |s| format!("{}x{}", s.width, s.height));
        println!(
            "stats watch: layer {:?} {size} {} fps {:.2} Mbps loss {:.1}% rtt {} {}",
            w.layer,
            w.fps,
            mbps(w.bitrate),
            f64::from(w.loss_permille) / 10.0,
            rtt(w.rtt_ms),
            path(w.via, w.offered),
        );
    }
    if let Some(s) = &stats.send {
        let layers: Vec<String> = (s.layers.iter())
            .map(|l| {
                let on = if l.running { "on" } else { "paused" };
                let (w, h) = (l.size.width, l.size.height);
                format!("{w}x{h} {} fps {:.2} Mbps {on}", l.fps, mbps(l.bitrate))
            })
            .collect();
        let watchers: Vec<String> = (s.watchers.iter())
            .map(|w| {
                let est = mbps(w.estimate);
                let (layer, rtt, path) = (w.layer, rtt(w.rtt_ms), path(w.via, w.offered));
                format!("layer {layer:?} estimate {est:.2} Mbps rtt {rtt} {path}")
            })
            .collect();
        println!(
            "stats send: {} fps {:.2} Mbps layers [{}] watchers [{}]",
            s.fps,
            mbps(s.bitrate),
            layers.join(", "),
            watchers.join(", "),
        );
    }
}

/// What was last printed, so each update prints only what changed.
struct Shown {
    server: ServerKey,
    status: Option<Status>,
    label: Option<String>,
    icons: Option<String>,
    avatar: Option<String>,
    notice_id: Option<u64>,
    members: HashMap<UserId, String>,
    messages: HashSet<(i64, Delivery, String)>,
    audio: Audio,
    /// This user's channel, where a line typed goes.
    here: Arc<Mutex<Option<ChannelId>>>,
    watching: Option<UserId>,
    previewing: bool,
    problem: Option<ShareProblem>,
}

fn print_changed<T: PartialEq>(slot: &mut Option<T>, next: T, f: impl FnOnce(&T)) {
    if slot.as_ref() != Some(&next) {
        f(&next);
        *slot = Some(next);
    }
}

impl Shown {
    fn new(server: ServerKey, here: Arc<Mutex<Option<ChannelId>>>) -> Self {
        Self {
            server,
            status: None,
            label: None,
            icons: None,
            avatar: None,
            notice_id: None,
            members: HashMap::new(),
            messages: HashSet::new(),
            audio: Audio::default(),
            here,
            watching: None,
            previewing: false,
            problem: None,
        }
    }

    fn print(&mut self, update: Update) {
        let servers = match update {
            Update::Servers(servers) => servers,
            Update::Chat { server, chat } if server == self.server => {
                for m in chat.into_iter().flat_map(|c| c.messages) {
                    let mut image = m.image.map_or(String::new(), |i| {
                        let (thumb, full) = (img(&i.thumb), img(&i.full));
                        format!(
                            " [image {}x{} thumb {thumb} full {full}]",
                            i.width, i.height
                        )
                    });
                    if let Some(f) = m.file {
                        let hash = f.hash;
                        image += &format!(" [file {:?} {} bytes {hash}]", f.name, f.size);
                    }
                    if let Some(s) = m.sticker {
                        image += &format!(" [sticker {} {:?}]", s.sticker.hash, s.state);
                    }
                    if self.messages.insert((m.id, m.delivery, image.clone())) {
                        let name = m.name + m.suffix.as_deref().unwrap_or("");
                        println!("{name} ({:?}): {}{image}", m.delivery, m.text);
                    }
                }
                return;
            }
            Update::Settings(settings) => {
                let avatar = settings.avatar.as_ref().map_or("none".into(), img);
                print_changed(&mut self.avatar, avatar, |a| println!("avatar: {a}"));
                return;
            }
            Update::Recalled { which, .. } => return println!("recalled: {which:?}"),
            Update::BadImage(why) => return println!("bad image: {why:?}"),
            Update::Fetched { file, got, .. } => match got {
                Ok(path) => return println!("file {file} ready {}", path.display()),
                Err(why) => return println!("file {file} not fetched: {why:?}"),
            },
            Update::Invite {
                server,
                invite: Ok(invite),
                ..
            } if server == self.server => {
                return println!("invite: {}", invite.link());
            }
            Update::Members {
                server,
                mut members,
            } if server == self.server => {
                members.sort_by(|a, b| a.name.cmp(&b.name));
                for m in members {
                    println!("member: {} {} admin={}", m.id, m.name, m.admin);
                }
                return;
            }
            Update::Chat { .. } | Update::Invite { .. } | Update::Members { .. } => return,
            Update::Added { .. } | Update::Bans { .. } | Update::Invites { .. } => return,
            Update::Extensions { .. } | Update::ExtensionLink { .. } => return,
            Update::Talk(_) | Update::Stickers { .. } | Update::Drafts(_) => return,
            Update::Meter(level) => {
                let open = if level.open { " open" } else { "" };
                return println!("meter: {} dBFS{open}", level.db);
            }
            Update::Stats { stats, .. } => return print_stats(&stats),
            Update::Audio(audio) => {
                if (audio.active_input != self.audio.active_input
                    || audio.active_output != self.audio.active_output)
                    && let (Some(input), Some(output)) = (&audio.active_input, &audio.active_output)
                {
                    let (input, output) = (device::shown(&input.name), device::shown(&output.name));
                    println!("audio: input {input}, output {output}");
                }
                if audio.error != self.audio.error
                    && let Some(error) = &audio.error
                {
                    println!("audio: {error}");
                }
                self.audio = audio;
                return;
            }
        };
        let Some(server) = servers.into_iter().find(|s| s.key == self.server) else {
            return;
        };
        print_changed(&mut self.status, server.status, |s| println!("{s:?}"));
        let Some(room) = server.room else { return };
        print_changed(&mut self.label, server.label, |l| println!("server: {l}"));
        if let Some(notice) = room.notice
            && self.notice_id != Some(notice.id)
        {
            self.notice_id = Some(notice.id);
            match notice.kind {
                NoticeKind::Denied(denied) => println!("denied: {denied:?}"),
                NoticeKind::InviteGone => println!("invite: no longer open"),
                _ => {}
            }
        }
        let icon = |i: &Option<Img>| i.as_ref().map_or("none".into(), img);
        let channels = room
            .channels
            .iter()
            .map(|c| format!("{} {} {}", c.id.0, c.name, icon(&c.icon)));
        let icons = format!(
            "icon {}; {}",
            icon(&room.icon),
            channels.collect::<Vec<_>>().join(", ")
        );
        print_changed(&mut self.icons, icons, |i| println!("server icons: {i}"));
        if let Some(me) = room.members.iter().find(|m| m.id == room.me) {
            *self.here.lock().unwrap() = Some(me.channel);
        }
        if room.share_problem != self.problem {
            self.problem = room.share_problem;
            if let Some(problem) = room.share_problem {
                println!("video: {problem:?}");
            }
        }
        let watching = room.watching.map(|f| f.sharer);
        if watching != self.watching {
            self.watching = watching;
            let name = |id| room.members.iter().find(|m| m.id == id).map(|m| &m.name);
            match watching.and_then(name) {
                Some(name) => println!("watching {name}"),
                None => println!("watching no one"),
            }
        }
        if room.previewing != self.previewing {
            self.previewing = room.previewing;
            let on = if room.previewing { "on" } else { "off" };
            println!("preview {on}");
        }
        let mut now = HashMap::new();
        let channels = room.channels;
        for m in room.members {
            let channel = channels.iter().find(|c| c.id == m.channel);
            let channel = channel.map_or("?", |c| c.name.as_str());
            let name = m.name + m.suffix.as_deref().unwrap_or("");
            let role = if m.admin { ", admin" } else { "" };
            let avatar = icon(&m.avatar);
            let sharing = match m.sharing {
                Some(s) if s.paused => ", sharing, paused",
                Some(_) => ", sharing",
                None => "",
            };
            let line = format!(
                "{name} ({}) in {channel}, avatar {avatar}, muted {}{role}{sharing}",
                m.id, m.muted
            );
            if self.members.get(&m.id) != Some(&line) {
                println!("{line}");
            }
            now.insert(m.id, line);
        }
        for (id, line) in &self.members {
            if !now.contains_key(id) {
                println!("left: {line}");
            }
        }
        self.members = now;
    }
}

#[cfg(test)]
mod tests {
    use howl_client::{Chat, Message};

    use super::*;

    fn parsed(args: &[&str]) -> Result<Args, String> {
        let args = ["howl-client"].iter().chain(args).map(OsString::from);
        parse(args).map(Option::unwrap).map_err(|e| e.to_string())
    }

    #[test]
    fn a_report_period_is_some_seconds() {
        let key = "0".repeat(64);
        let report = |period| {
            let report = format!("--report={period}");
            let args = [
                "--server",
                "a:1",
                "--server-key",
                &key,
                "--name",
                "n",
                &report,
            ];
            parsed(&args).map(|args| args.report)
        };
        assert_eq!(report("0.5").unwrap(), Some(Duration::from_millis(500)));
        for wrong in ["NaN", "-1", "inf", "0", "1e30", "x"] {
            let refused = report(wrong).unwrap_err();
            assert!(refused.starts_with("invalid value"), "{wrong}: {refused}");
        }
    }

    /// The options that go alone, or not together, and the ones a call
    /// needs.
    #[test]
    fn options_that_do_not_go_together_are_refused() {
        let key = "0".repeat(64);
        let server = ["--server", "a:1", "--server-key", &key, "--name", "n"];
        let with = |more: &[&str]| parsed(&[&server[..], more].concat());
        let link = Invite {
            addr: "a:1".into(),
            key: ServerKey([0; 32]),
            token: None,
            channel: None,
        }
        .link();
        assert!(with(&[]).is_ok());
        assert!(parsed(&["--list-devices"]).unwrap().list_devices);
        assert!(
            parsed(&["--invite", &link, "--name", "n"])
                .unwrap()
                .invite
                .is_some()
        );
        for wrong in [
            parsed(&["--list-devices", "--name", "n"]),
            parsed(&["--list-windows", "--list-devices"]),
            parsed(&["--name", "n"]),
            parsed(&["--server", "a:1", "--name", "n"]),
            parsed(&["--server", "a:1", "--server-key", &key]),
            with(&["--invite", &link]),
            with(&["--silent", "--tone"]),
            with(&["--quality", "4k"]),
            with(&["--bogus"]),
        ] {
            assert!(wrong.is_err());
        }
    }

    /// A value left out or empty, or a single option given twice, is
    /// refused: `--watch $EMPTY --silent` must not open the microphone.
    #[test]
    fn a_left_out_empty_or_repeated_value_is_refused() {
        let key = "0".repeat(64);
        let server = ["--server", "a:1", "--server-key", &key, "--name", "n"];
        let with = |more: &[&str]| parsed(&[&server[..], more].concat());
        for (wrong, named) in [
            (with(&["--watch", "--silent"]), "--watch"),
            (with(&["--input", "--output", "x"]), "--input"),
            (with(&["--config", ""]), "--config"),
            (with(&["--watch="]), "--watch"),
            (with(&["--name", "m"]), "--name"),
            (with(&["--silent", "--silent"]), "--silent"),
            (
                with(&["--quality", "720p", "--quality", "1080p"]),
                "--quality",
            ),
        ] {
            let refused = wrong.map(|_| ()).unwrap_err();
            assert!(refused.contains(named), "{refused}");
        }
        let watch = with(&["--watch=--silent"]).unwrap();
        assert_eq!(
            (watch.watch.as_deref(), watch.silent),
            (Some("--silent"), false)
        );
    }

    /// A room with this user and the given members by number, name and
    /// whether each shares, all in one channel. Each share's id is its
    /// sharer's number.
    fn room(members: &[(u8, &str, bool)]) -> Room {
        let member = |&(id, name, shares): &(u8, &str, bool)| howl_client::Member {
            id: UserId([id; 32]),
            name: name.into(),
            color: howl_client::Color::default(),
            suffix: None,
            channel: ChannelId(1),
            muted: false,
            deafened: false,
            speaking: false,
            sharing: shares.then_some(howl_client::Sharing {
                id: ShareId(id.into()),
                channel: ChannelId(1),
                kind: howl_client::ShareKind::Screen,
                started_ms: 0,
                paused: false,
                full: false,
            }),
            volume: howl_client::Volume::default(),
            admin: false,
            bot: false,
            avatar: None,
            silenced: false,
            in_voice: true,
            availability: Default::default(),
            note: None,
            playing: None,
            still: None,
        };
        Room {
            version: howl_client::VERSION,
            extensions: true,
            presence_lines: true,
            replies: true,
            me: UserId([9; 32]),
            link: Default::default(),
            online_ms: None,
            voice_blocked: false,
            icon: None,
            channels: vec![howl_client::Channel {
                id: ChannelId(1),
                name: "Lobby".into(),
                icon: None,
                quality: howl_client::VoiceQuality::Standard,
                unread: false,
            }],
            started: Vec::new(),
            mentions: Vec::new(),
            relay_bitrate: howl_client::DEFAULT_RELAY_BITRATE,
            relay_ceiling: *howl_client::RELAY_BITRATES.end(),
            open: false,
            members: [(9, "Me", false)]
                .iter()
                .chain(members)
                .map(member)
                .collect(),
            going: None,
            viewing: None,
            presence: true,
            rights: Default::default(),
            notice: None,
            share: None,
            shares_known: true,
            watch: None,
            watching: None,
            watchers: Vec::new(),
            previewing: false,
            watch_layers: howl_client::WatchLayers::default(),
            playback: howl_client::Playback::Live,
            reach: 0,
            share_problem: None,
        }
    }

    const SERVER: ServerKey = ServerKey([1; 32]);

    fn watch(id: u8) -> Action {
        Action::Watch {
            server: SERVER,
            share: Some(ShareId(id.into())),
        }
    }

    /// `/share off` before the client is in a room cancels --share.
    #[test]
    fn share_off_cancels_the_share_still_to_start() {
        let mut goals = Goals {
            share: source("test"),
            watch: None,
            sharer: None,
        };
        let off = goals.replace(SERVER, Goal::Share(None));
        assert_eq!(off, Some(Action::StopShare(SERVER)));
        assert_eq!(goals.due(SERVER, &room(&[])), []);
    }

    /// `/share` right after `/join` shares in the channel the move goes to.
    #[test]
    fn a_share_during_a_move_goes_where_the_move_does() {
        let mut goals = Goals {
            share: source("test"),
            watch: None,
            sharer: None,
        };
        let moving = Room {
            going: Some(ChannelId(2)),
            ..room(&[])
        };
        let due = goals.due(SERVER, &moving);
        assert!(
            matches!(
                due[..],
                [Action::Share {
                    channel: ChannelId(2),
                    ..
                }]
            ),
            "{due:?}"
        );
    }

    /// `/watch off` ends --watch for good, and `/watch NAME` takes its
    /// place.
    #[test]
    fn watch_off_and_watch_name_replace_the_watch_goal() {
        let mut goals = Goals {
            share: None,
            watch: Some("Ann".into()),
            sharer: None,
        };
        let ann = |shares| room(&[(1, "Ann", shares), (2, "Bob", true)]);
        assert_eq!(goals.due(SERVER, &ann(true)), [watch(1)]);
        let off = Action::Watch {
            server: SERVER,
            share: None,
        };
        assert_eq!(goals.replace(SERVER, Goal::Watch(None)), Some(off));
        assert_eq!(goals.due(SERVER, &ann(false)), []);
        assert_eq!(goals.due(SERVER, &ann(true)), [], "Ann shares again");
        assert_eq!(goals.replace(SERVER, Goal::Watch(Some("Bob".into()))), None);
        assert_eq!(goals.due(SERVER, &ann(true)), [watch(2)]);
    }

    /// Of two members with the watched name, the one who shares is
    /// watched.
    #[test]
    fn the_watch_goal_takes_the_namesake_who_shares() {
        let mut goals = Goals {
            share: None,
            watch: Some("Sam".into()),
            sharer: None,
        };
        let sams = room(&[(1, "Sam", false), (2, "Sam", true)]);
        assert_eq!(goals.due(SERVER, &sams), [watch(2)]);
    }

    /// Another server the client reconnected at its start may chat too.
    #[test]
    fn only_the_chosen_servers_chat_prints() {
        let mut shown = Shown::new(ServerKey([1; 32]), Arc::default());
        let said = |server| Update::Chat {
            server: ServerKey([server; 32]),
            chat: Some(Chat {
                events: Vec::new(),
                channel: ChannelId(1),
                older: Default::default(),
                messages: vec![Message {
                    id: 1,
                    seq: Some(1),
                    author: UserId([3; 32]),
                    name: "Bob".into(),
                    color: howl_client::Color::default(),
                    suffix: None,
                    at_ms: 0,
                    text: "hi".into(),
                    mentions: Vec::new(),
                    mentions_me: false,
                    image: None,
                    file: None,
                    delivery: Delivery::Sent,
                    bot: false,
                    command: None,
                    reply: None,
                    recalled: None,
                    may_recall: None,
                    live: true,
                    sticker: None,
                }],
            }),
        };
        shown.print(said(2));
        assert!(shown.messages.is_empty());
        shown.print(said(1));
        assert_eq!(shown.messages.len(), 1);
    }
}
