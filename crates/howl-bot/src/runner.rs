//! `howl-bot run`: one loop owns the extension link, the runner's view of
//! the server, the actions on their way, and the plugin's runs. It reads
//! the server whenever it speaks: a line for the plugin goes to a bounded
//! queue without waiting, and an action goes out only at a pace the
//! server reads at once, so a send never waits on the server either.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use howl_proto::{
    CloseReason, EXTENSIONS_REV, ExtAct, ExtEvent, IDLE_TIMEOUT, Invite, Keypair, Link, LinkError,
    Open, PING_INTERVAL, PublicKey, SayId, Scopes, ServerInfo, ServerKey, Token, User, UserId,
    Wants, fingerprint, hex,
};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until, timeout};

use crate::api::{self, API, Action, Line};
use crate::manifest::{self, Manifest};
use crate::plugin::{Outputs, Plugin, Push, QUEUE};
use crate::state::State;

/// The wait before each reconnect, by failures in a row; the last
/// repeats. As howl-client waits for a server.
const RECONNECT_MS: [u64; 7] = [500, 1_000, 2_000, 4_000, 8_000, 15_000, 30_000];
/// How long a link holds before its drop starts the count again.
const STABLE: Duration = Duration::from_secs(30);
/// Covers the TCP connect, the handshake and the `Welcome`.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// How often a disabled extension asks again.
const DISABLED_RETRY: Duration = Duration::from_secs(60);
/// The wait before the first restart of a plugin that ended; it doubles
/// up to `RESTART_MAX`, and starts again once a run lasts `RESTART_MAX`.
const RESTART_MIN: Duration = Duration::from_secs(1);
const RESTART_MAX: Duration = Duration::from_secs(60);
/// One action per this, and one move per `MOVE_SPACING`, never more than
/// any server takes: so the server holds none that comes as it was sent,
/// and the socket does not fill while the runner has events to read. Servers up to 0.1.7 take the
/// least: they read 10 actions in any second and pass on 4 moves in any
/// 10 s. On any server a move that waits holds back all the bot sends
/// after it.
const ACT_SPACING: Duration = Duration::from_millis(100);
const MOVE_SPACING: Duration = Duration::from_millis(2_500);
/// A `say` the server could not queue, its database behind, goes again
/// after this.
const BUSY_RETRY: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq)]
pub struct Options {
    /// The directory with `plugin.json`.
    pub plugin: PathBuf,
    /// Holds the extension's key and its server.
    pub state: PathBuf,
    /// The extension link an admin made, to register with; or any link
    /// of the server, for a key it knows.
    pub link: Option<Invite>,
    /// Logs every line to and from the plugin.
    pub trace: bool,
}

/// Runs the plugin at `o.plugin` as an extension until something no retry
/// mends, and says what.
pub async fn run(o: Options) -> Result<Infallible, String> {
    let manifest = manifest::read(&o.plugin)?;
    let state = State::open(&o.state).map_err(|e| format!("{}: {e}", o.state.display()))?;
    let me = state.key().map_err(|e| e.to_string())?;
    let (addr, server, token) = match o.link {
        // Kept before the first try, so that a run stopped after the
        // server took the link still finds its server.
        Some(link) => {
            state
                .set_server(&link.addr, link.key)
                .map_err(|e| format!("{}: {e}", o.state.display()))?;
            (link.addr, link.key, link.token)
        }
        None => match state.server().map_err(|e| e.to_string())? {
            Some((addr, key)) => (addr, key, None),
            None => {
                return Err(
                    "no server yet: register with --link and an extension link from an admin"
                        .into(),
                );
            }
        },
    };
    log!("howl-bot: {}", introduce(&manifest.name, me.public()));
    let (lines_tx, mut lines) = mpsc::channel(1);
    let (exits_tx, mut exits) = mpsc::unbounded_channel();
    let now = Instant::now();
    let mut r = Runner {
        manifest,
        dir: o.plugin,
        me,
        addr,
        server,
        token,
        trace: o.trace,
        out: Outputs {
            lines: lines_tx,
            exits: exits_tx,
        },
        tasks: JoinSet::new(),
        plugin: None,
        runs: 0,
        restarts: 0,
        restart_at: None,
        online: None,
        tries: 0,
        reconnect_at: None,
        outbox: VecDeque::new(),
        inflight: VecDeque::new(),
        next_re: 0,
        next_act: now,
        next_move: now,
        busy_until: now,
    };
    r.start_plugin()?;
    let mut connecting = Some(r.connect());
    loop {
        let now = Instant::now();
        let send_at = r.send_at();
        let restart_at = r.restart_at;
        let reconnect_at = r.reconnect_at;
        let idle = r.online.as_ref().map(|o| o.heard + IDLE_TIMEOUT);
        // Lines wait in the plugin's stdout while actions wait to go.
        let take_line = r.online.is_some() && r.outbox.is_empty();
        tokio::select! {
            biased;
            Some((run, why)) = exits.recv() => r.exited(run, &why),
            opened = async { connecting.as_mut().unwrap().await }, if connecting.is_some() => {
                connecting = None;
                r.opened(opened)?;
            }
            event = async { r.online.as_mut().unwrap().link.recv::<ExtEvent>().await },
                if r.online.is_some() => r.event(event)?,
            Some((run, line)) = lines.recv(), if take_line => r.line(run, line),
            () = sleep_until(send_at.unwrap_or(now)), if send_at.is_some() => r.send().await?,
            () = sleep_until(restart_at.unwrap_or(now)), if restart_at.is_some() => {
                r.start_plugin()?;
            }
            () = sleep_until(reconnect_at.unwrap_or(now)), if reconnect_at.is_some() => {
                r.reconnect_at = None;
                connecting = Some(r.connect());
            }
            () = sleep_until(idle.unwrap_or(now)), if idle.is_some() => {
                r.down(Failure::Other("the server fell silent".into()))?;
            }
        }
    }
}

/// What the runner knows of the server, from the `Welcome` on.
struct View {
    me: UserId,
    grant: Scopes,
    server: ServerInfo,
    users: Vec<User>,
}

impl View {
    /// What `event` changes of the state a plugin's `hello` holds.
    fn apply(&mut self, event: &ExtEvent) {
        fn user(users: &mut [User], id: UserId) -> Option<&mut User> {
            users.iter_mut().find(|u| u.id == id)
        }
        match event {
            ExtEvent::Welcome {
                me,
                grant,
                server,
                users,
                ..
            } => {
                *self = View {
                    me: *me,
                    grant: *grant,
                    server: server.clone(),
                    users: users.clone(),
                }
            }
            ExtEvent::Joined(u, _) => {
                self.users.retain(|x| x.id != u.id);
                self.users.push(u.clone());
            }
            ExtEvent::Online(more) => {
                self.users.retain(|x| more.iter().all(|u| u.id != x.id));
                self.users.extend(more.iter().cloned());
            }
            ExtEvent::Left(id, ..) => self.users.retain(|x| x.id != *id),
            ExtEvent::Moved { id, channel, .. } => {
                if let Some(u) = user(&mut self.users, *id) {
                    u.channel = *channel;
                }
            }
            ExtEvent::Voice {
                id, channel, on, ..
            } => {
                if let Some(u) = user(&mut self.users, *id) {
                    u.channel = *channel;
                    u.state.off = !on;
                }
            }
            ExtEvent::Renamed { id, name } => {
                if let Some(u) = user(&mut self.users, *id) {
                    u.name.clone_from(name);
                }
            }
            ExtEvent::Server(s) => self.server = s.clone(),
            ExtEvent::Granted(scopes) => self.grant = *scopes,
            _ => {}
        }
    }
}

struct Online {
    link: Link<TcpStream>,
    view: View,
    since: Instant,
    /// When the server last said anything: the link counts as lost
    /// `IDLE_TIMEOUT` later.
    heard: Instant,
    /// When the runner last sent anything: it pings `PING_INTERVAL` later.
    sent: Instant,
    /// The `Online` messages still to come of a `Welcome` that a grant
    /// brought: the plugin's new `hello` waits for the last.
    pages: u16,
}

/// An action of the plugin's run `run`, on its way or sent and not yet
/// answered. `act` holds the runner's own `re`, and `re` the plugin's.
struct Pending {
    run: u64,
    re: Option<u64>,
    act: ExtAct,
}

impl Pending {
    fn wire_re(&self) -> u32 {
        match self.act {
            ExtAct::Say { re, .. } | ExtAct::Move { re, .. } => re,
            ExtAct::Ping => 0,
        }
    }
}

enum Failure {
    Closed(CloseReason),
    Link(LinkError),
    Timeout,
    /// The server has no extensions.
    TooOld(String),
    Other(String),
}

enum Next {
    Retry,
    After(Duration),
    Stop(String),
}

fn next(f: &Failure, name: &str) -> Next {
    use CloseReason::*;
    let stop = |why: &str| Next::Stop(why.into());
    match f {
        Failure::Closed(Disabled) => Next::After(DISABLED_RETRY),
        Failure::Closed(Removed) => stop(
            "an admin removed this extension; it registers again only with a new extension link (--link)",
        ),
        Failure::Closed(NotMember) => stop(
            "the server knows no extension with this key; register it with --link and an extension link from an admin",
        ),
        Failure::Closed(BadInvite) => {
            stop("the extension link is used up, expired or unknown; ask an admin for a new one")
        }
        Failure::Closed(Replaced) => stop("another runner logged in with this extension's key"),
        Failure::Closed(Banned) => stop("an admin banned this runner's IP address"),
        Failure::Closed(BadName) => Next::Stop(format!("the server refused the name {name:?}")),
        Failure::Closed(Full | TooSlow | Kicked | BadMessage | TooOften) => Next::Retry,
        Failure::Link(LinkError::Window(window)) => Next::Stop(format!(
            "the server's version and this runner's do not talk: {window:?}"
        )),
        Failure::Link(LinkError::WrongServerKey) => {
            stop("the server's key is not the one the link names")
        }
        Failure::Link(LinkError::WeakKey | LinkError::NoHello) => {
            stop("the address answers, but not as a Howl server")
        }
        Failure::TooOld(version) => Next::Stop(format!(
            "the server runs Howl {version}, which has no extensions"
        )),
        Failure::Link(_) | Failure::Timeout | Failure::Other(_) => Next::Retry,
    }
}

fn describe(f: &Failure) -> String {
    match f {
        Failure::Closed(reason) => format!("the server closed the link: {reason:?}"),
        Failure::Link(e) => e.to_string(),
        Failure::Timeout => "no answer in time".into(),
        Failure::TooOld(v) => format!("Howl {v}"),
        Failure::Other(why) => why.clone(),
    }
}

/// Who the runner runs as: the fingerprint, which the server's approval
/// sheet shows, so an admin can match the two, and the whole key.
fn introduce(name: &str, key: &PublicKey) -> String {
    let print = fingerprint(key);
    format!("{name} is extension {print}; its whole key is {}", hex(key))
}

/// The wait after `failures` failures in a row.
fn backoff(failures: u32) -> Duration {
    let i = (failures.max(1) - 1).min(RECONNECT_MS.len() as u32 - 1);
    Duration::from_millis(RECONNECT_MS[i as usize])
}

/// The wait before restart number `restarts` in a row.
fn restart_wait(restarts: u32) -> Duration {
    let doubled = RESTART_MIN.saturating_mul(1 << (restarts.max(1) - 1).min(16));
    doubled.min(RESTART_MAX)
}

type Opening = Pin<Box<dyn Future<Output = Result<(Link<TcpStream>, View), Failure>> + Send>>;

/// Dials `addr`, opens the extension link, and reads its `Welcome` and the
/// `Online` messages after it.
async fn open(
    addr: String,
    server: ServerKey,
    me: Keypair,
    opening: Open,
) -> Result<(Link<TcpStream>, View), Failure> {
    let opened = async {
        let stream = TcpStream::connect(&addr)
            .await
            .map_err(|e| Failure::Link(e.into()))?;
        let mut link = howl_proto::connect(stream, &me, &server.0)
            .await
            .map_err(Failure::Link)?;
        if link.rev() < EXTENSIONS_REV {
            return Err(Failure::TooOld(link.peer().version.to_string()));
        }
        link.send(&opening).await.map_err(Failure::Link)?;
        let (me, grant, server, mut users, more) = match link.recv().await.map_err(Failure::Link)? {
            ExtEvent::Welcome {
                me,
                grant,
                server,
                users,
                more,
            } => (me, grant, server, users, more),
            ExtEvent::Closed(reason) => return Err(Failure::Closed(reason)),
            other => return Err(Failure::Other(format!("{other:?} before the Welcome"))),
        };
        for _ in 0..more {
            match link.recv().await.map_err(Failure::Link)? {
                ExtEvent::Online(more) => users.extend(more),
                other => return Err(Failure::Other(format!("{other:?} in the Welcome"))),
            }
        }
        let view = View {
            me,
            grant,
            server,
            users,
        };
        Ok((link, view))
    };
    timeout(CONNECT_TIMEOUT, opened)
        .await
        .unwrap_or(Err(Failure::Timeout))
}

struct Runner {
    manifest: Manifest,
    dir: PathBuf,
    me: Keypair,
    addr: String,
    server: ServerKey,
    /// The extension link, until a `Welcome` spends it.
    token: Option<Token>,
    trace: bool,
    out: Outputs,
    /// The plugin's tasks: dropped with the runner.
    tasks: JoinSet<()>,
    plugin: Option<Plugin>,
    /// The number of the plugin's last run.
    runs: u64,
    /// Runs in a row that ended before `RESTART_MAX`.
    restarts: u32,
    restart_at: Option<Instant>,
    online: Option<Online>,
    /// Failed links in a row.
    tries: u32,
    reconnect_at: Option<Instant>,
    /// In the order the plugin wrote them, which is the order of their
    /// wire `re`.
    outbox: VecDeque<Pending>,
    inflight: VecDeque<Pending>,
    next_re: u32,
    next_act: Instant,
    next_move: Instant,
    busy_until: Instant,
}

impl Runner {
    fn connect(&self) -> Opening {
        let opening = Open::Extension {
            name: self.manifest.name.clone(),
            avatar: None,
            link: self.token,
            wants: Wants {
                api: API,
                version: self.manifest.version.clone(),
                scopes: self.manifest.scopes,
                about: self.manifest.about.clone(),
                commands: self.manifest.commands.clone(),
            },
        };
        Box::pin(open(
            self.addr.clone(),
            self.server,
            self.me.clone(),
            opening,
        ))
    }

    fn opened(&mut self, opened: Result<(Link<TcpStream>, View), Failure>) -> Result<(), String> {
        let (link, view) = match opened {
            Ok(o) => o,
            Err(f) => return self.down(f),
        };
        self.token = None;
        log!(
            "howl-bot: online at {} with {:?}",
            self.addr,
            api::scope_names(view.grant)
        );
        let now = Instant::now();
        self.online = Some(Online {
            link,
            view,
            since: now,
            heard: now,
            sent: now,
            pages: 0,
        });
        // What the last link took and never answered goes again, in
        // order: the server takes a `Say` once by its `say_id` among the
        // last `KEPT_SAYS` it stored since it started.
        for p in self.inflight.drain(..).rev() {
            self.outbox.push_front(p);
        }
        self.hello();
        Ok(())
    }

    /// Ends the link, if one is up, and plans the next by `f`.
    fn down(&mut self, f: Failure) -> Result<(), String> {
        let held = self.online.take().map(|o| o.since.elapsed());
        if held.is_some_and(|h| h >= STABLE) {
            self.tries = 0;
        }
        let wait = match next(&f, &self.manifest.name) {
            Next::Stop(why) => return Err(why),
            Next::After(wait) => wait,
            Next::Retry => {
                self.tries += 1;
                backoff(self.tries)
            }
        };
        log!(
            "howl-bot: {}; again in {:.1} s",
            describe(&f),
            wait.as_secs_f32()
        );
        self.reconnect_at = Some(Instant::now() + wait);
        Ok(())
    }

    fn event(&mut self, event: Result<ExtEvent, LinkError>) -> Result<(), String> {
        let event = match event {
            Ok(e) => e,
            // A later server's event: this runner has no line for it.
            Err(LinkError::Unknown(e)) => {
                log!("howl-bot: dropped an event: {e}");
                return Ok(());
            }
            Err(e) => return self.down(Failure::Link(e)),
        };
        let online = self.online.as_mut().unwrap();
        online.heard = Instant::now();
        let view = &mut online.view;
        view.apply(&event);
        match &event {
            ExtEvent::Closed(reason) => return self.down(Failure::Closed(*reason)),
            ExtEvent::Done { re, seq } => {
                let Some(p) = self.answered(*re) else {
                    return Ok(());
                };
                if seq.is_none() && matches!(p.act, ExtAct::Say { .. }) {
                    self.busy_until = Instant::now() + BUSY_RETRY;
                    self.requeue(p);
                } else if let Some(re) = self.for_this_run(&p) {
                    self.push(api::done(re, *seq));
                }
                return Ok(());
            }
            ExtEvent::Denied { re, why } => {
                if let Some(p) = self.answered(*re)
                    && let Some(re) = self.for_this_run(&p)
                {
                    self.push(api::denied(re, &api::why(*why)));
                }
                return Ok(());
            }
            ExtEvent::Welcome { more, .. } => {
                online.pages = *more;
                if online.pages == 0 {
                    self.hello();
                }
                return Ok(());
            }
            ExtEvent::Online(_) if online.pages > 0 => {
                online.pages -= 1;
                if online.pages == 0 {
                    self.hello();
                }
                return Ok(());
            }
            _ => {}
        }
        if let Some(line) = api::event(&event, &view.me, view.grant) {
            self.push(line);
        }
        Ok(())
    }

    /// The action in flight that the server answered as `re`.
    fn answered(&mut self, re: u32) -> Option<Pending> {
        let i = self.inflight.iter().position(|p| p.wire_re() == re)?;
        self.inflight.remove(i)
    }

    /// The plugin's `re` of `p`, while the run that wrote it still runs.
    fn for_this_run(&self, p: &Pending) -> Option<u64> {
        let running = self.plugin.as_ref().map(|p| p.run);
        p.re.filter(|_| running == Some(p.run))
    }

    fn requeue(&mut self, p: Pending) {
        let at = self.outbox.partition_point(|q| q.wire_re() < p.wire_re());
        self.outbox.insert(at, p);
    }

    fn line(&mut self, run: u64, line: String) {
        if self.trace {
            log!("<- {line}");
        }
        let action = match api::action(&line) {
            Line::Act(a) => a,
            Line::Unknown => return,
            Line::Invalid { re, why } => {
                log!("howl-bot: skipped a plugin line: {why}");
                if let Some(re) = re
                    && self.plugin.as_ref().is_some_and(|p| p.run == run)
                {
                    self.push(api::denied(re, "invalid"));
                }
                return;
            }
        };
        self.next_re = self.next_re.wrapping_add(1);
        let wire = self.next_re;
        let re = action.re();
        let act = match action {
            Action::Say {
                channel,
                text,
                mentions,
                ..
            } => ExtAct::Say {
                re: wire,
                channel,
                say_id: SayId::generate(),
                text,
                mentions,
            },
            Action::Move { channel, .. } => ExtAct::Move { re: wire, channel },
        };
        self.outbox.push_back(Pending { run, re, act });
    }

    /// When the next message may go: the first waiting action, or a ping.
    fn send_at(&self) -> Option<Instant> {
        let online = self.online.as_ref()?;
        let ping = (online.sent + PING_INTERVAL).max(self.next_act);
        let act = self.outbox.front().map(|p| self.act_at(p));
        Some(act.map_or(ping, |a| a.min(ping)))
    }

    fn act_at(&self, p: &Pending) -> Instant {
        let at = self.next_act.max(self.busy_until);
        match p.act {
            ExtAct::Move { .. } => at.max(self.next_move),
            _ => at,
        }
    }

    async fn send(&mut self) -> Result<(), String> {
        let now = Instant::now();
        let act = match self.outbox.front() {
            Some(p) if self.act_at(p) <= now => {
                let p = self.outbox.pop_front().unwrap();
                if matches!(p.act, ExtAct::Move { .. }) {
                    self.next_move = now + MOVE_SPACING;
                }
                let act = p.act.clone();
                self.inflight.push_back(p);
                act
            }
            _ => ExtAct::Ping,
        };
        self.next_act = now + ACT_SPACING;
        let online = self.online.as_mut().unwrap();
        online.sent = now;
        match timeout(WRITE_TIMEOUT, online.link.send(&act)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => self.down(Failure::Link(e)),
            Err(_) => self.down(Failure::Timeout),
        }
    }

    fn hello(&mut self) {
        let Some(o) = &self.online else { return };
        let v = &o.view;
        let line = api::hello(&v.me, &self.manifest.name, v.grant, &v.server, &v.users);
        self.push(line);
    }

    /// Queues `event` for the plugin, if it runs, and kills a plugin that
    /// left `QUEUE` lines unread.
    fn push(&mut self, event: api::Event) {
        let Some(plugin) = &self.plugin else { return };
        if let Push::Full = plugin.push(event.line()) {
            log!("howl-bot: the plugin left {QUEUE} lines unread; killed it");
            let ran = plugin.started.elapsed();
            self.plugin = None;
            self.restart_after(ran);
        }
    }

    fn start_plugin(&mut self) -> Result<(), String> {
        self.restart_at = None;
        self.runs += 1;
        // The set keeps each task that ended until it is taken.
        while self.tasks.try_join_next().is_some() {}
        let started = Plugin::start(
            &self.manifest,
            &self.dir,
            self.runs,
            &self.out,
            self.trace,
            &mut self.tasks,
        );
        match started {
            Ok(plugin) => {
                self.plugin = Some(plugin);
                self.hello();
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!(
                    "cannot start {:?} in {}: {e}",
                    self.manifest.run[0],
                    self.dir.display()
                ));
            }
            Err(e) => {
                log!("howl-bot: cannot start the plugin: {e}");
                self.restart_after(Duration::ZERO);
            }
        }
        Ok(())
    }

    fn exited(&mut self, run: u64, why: &str) {
        let Some(plugin) = self.plugin.take_if(|p| p.run == run) else {
            return;
        };
        log!("howl-bot: the plugin ended: {why}");
        self.restart_after(plugin.started.elapsed());
    }

    fn restart_after(&mut self, ran: Duration) {
        if ran >= RESTART_MAX {
            self.restarts = 0;
        }
        self.restarts += 1;
        let wait = restart_wait(self.restarts);
        log!(
            "howl-bot: starting the plugin again in {:.0} s",
            wait.as_secs_f32()
        );
        self.restart_at = Some(Instant::now() + wait);
    }
}

#[cfg(test)]
mod tests {
    use howl_proto::ChannelId;

    use super::*;

    /// The runner names the fingerprint the approval sheet shows.
    #[test]
    fn the_runner_names_the_fingerprint_an_admin_sees() {
        let key = [0x3f; 32];
        let said = introduce("骰子", &key);
        assert!(
            said.starts_with("骰子 is extension 3f3f 3f3f 3f3f 3f3f;"),
            "{said}"
        );
        assert!(said.ends_with(&hex(&key)), "{said}");
    }

    #[test]
    fn restarts_wait_from_one_second_doubling_to_a_minute() {
        let waits: Vec<u64> = (1..=8).map(|n| restart_wait(n).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(restart_wait(1000), RESTART_MAX);
    }

    #[test]
    fn a_ban_names_the_address_the_only_thing_a_server_bans() {
        let Next::Stop(why) = next(&Failure::Closed(CloseReason::Banned), "bot") else {
            panic!("a ban ends the runner");
        };
        assert_eq!(why, "an admin banned this runner's IP address");
    }

    fn a_user(b: u8, bot: bool) -> User {
        User {
            id: UserId([b; 32]),
            name: format!("u{b}"),
            voice: howl_proto::VoiceId(0),
            channel: ChannelId(1),
            state: howl_proto::VoiceState::default(),
            avatar: None,
            admin: false,
            color: howl_proto::Color::of(&[b; 32]),
            silenced: false,
            bot,
            availability: howl_proto::Availability::Online,
            note: None,
            playing: None,
        }
    }

    /// The users of the `hello` a plugin started now gets, as (id byte,
    /// channel, voice).
    fn hello_users(view: &View) -> Vec<(u8, u64, Option<bool>)> {
        let hello = api::hello(&view.me, "dice", view.grant, &view.server, &view.users);
        let hello: serde_json::Value = serde_json::from_str(&hello.line()).unwrap();
        (hello["users"].as_array().unwrap().iter())
            .map(|u| {
                let id = u["id"].as_str().unwrap();
                let byte = u8::from_str_radix(&id[..2], 16).unwrap();
                (byte, u["channel"].as_u64().unwrap(), u["voice"].as_bool())
            })
            .collect()
    }

    /// A plugin started again gets the state the events left: a member's
    /// move then their voice there, as a login that changes both brings,
    /// and the bot's own join as a grant shows it, its move and its leave.
    #[test]
    fn a_hello_holds_what_the_events_left() {
        let (side, read) = (ChannelId(2), Scopes::PRESENCE_READ);
        let mut view = View {
            me: UserId([6; 32]),
            grant: read,
            server: ServerInfo {
                name: None,
                icon: None,
                channels: Vec::new(),
                relay_bitrate: 0,
                relay_ceiling: 0,
                open: false,
                max_file: None,
            },
            users: vec![a_user(1, false)],
        };
        let ann = UserId([1; 32]);
        view.apply(&ExtEvent::Moved {
            id: ann,
            channel: side,
            from: Some(ChannelId(1)),
            at: 5,
        });
        view.apply(&ExtEvent::Voice {
            id: ann,
            channel: side,
            on: false,
            at: 5,
        });
        assert_eq!(hello_users(&view), [(1, 2, Some(false))]);

        let me = User {
            state: howl_proto::VoiceState {
                off: true,
                ..Default::default()
            },
            ..a_user(6, true)
        };
        view.apply(&ExtEvent::Granted(read | Scopes::PRESENCE));
        view.apply(&ExtEvent::Joined(me, 6));
        let moved = ExtEvent::Moved {
            id: view.me,
            channel: side,
            from: Some(ChannelId(1)),
            at: 7,
        };
        view.apply(&moved);
        assert_eq!(
            hello_users(&view),
            [(1, 2, Some(false)), (6, 2, Some(false))]
        );
        view.apply(&ExtEvent::Granted(read));
        view.apply(&ExtEvent::Left(view.me, Some(side), 8));
        assert_eq!(hello_users(&view), [(1, 2, Some(false))]);
    }

    #[test]
    fn the_pace_stays_within_the_servers() {
        use howl_proto::{MOVE_REFILL, RATE_BURST, RATE_WINDOW};
        assert!(ACT_SPACING * RATE_BURST as u32 >= RATE_WINDOW);
        assert!(MOVE_SPACING >= MOVE_REFILL);
        // Servers up to 0.1.7.
        assert!(ACT_SPACING * 10 >= Duration::from_secs(1));
        assert!(MOVE_SPACING * 4 >= Duration::from_secs(10));
        assert_eq!(backoff(1), Duration::from_millis(500));
        assert_eq!(backoff(100), Duration::from_secs(30));
    }
}
