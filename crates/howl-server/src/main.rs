#![deny(clippy::print_stderr)]

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;

use howl_proto::update::UpdateTarget;
use howl_proto::{
    DEFAULT_PORT, Invite, ServerKey, VERSION, cli, hex, host_of, load_or_create_keypair,
};
use howl_server::update::{UpdateArgs, UpdateOutcome, run_update};
use howl_server::{BLOB_QUOTA, RELAY_MBPS, Server, log};

const DB: &str = "howl-server.db";
const KEY: &str = "howl-server.key";
const CHANNEL: &str = "Lobby";

/// What the command line asks for.
#[derive(Debug, PartialEq)]
enum Command {
    Serve(Options),
    Backup {
        path: PathBuf,
        db: PathBuf,
    },
    Update {
        check: bool,
        url: Option<String>,
    },
    Version,
    /// The text to print for --help.
    Help(String),
}

#[derive(Debug, PartialEq)]
struct Options {
    listen: SocketAddr,
    key: PathBuf,
    channels: Vec<String>,
    db: PathBuf,
    address: Option<String>,
    admin_invite: bool,
    blob_quota: u64,
    blob_kbps: Option<u32>,
    relay_mbps: u32,
    open: Option<bool>,
}

fn help() -> String {
    format!(
        "\
Runs a Howl server

Usage: howl-server [OPTIONS]
       howl-server <COMMAND>

Commands:
  backup  Copies the database to a new file while the server runs
  update  Checks for or installs a signed server release
  help    Print this message or the help of the given subcommand

Options:
      --listen <LISTEN>          [default: {listen}]
      --key <KEY>                The server's private key; created when missing [default: {KEY}]
      --channel <CHANNELS>       A channel name; repeat the option for more channels. Users land in the first [default: {CHANNEL}]
      --db <DB>                  The database of the chat, the members, the images and the files; created when missing [default: {DB}]
      --address <ADDRESS>        host:port, as people outside reach the server, for the links it prints. Without it, the address it listens on
      --admin-invite             Prints a new admin invite, for when every admin lost their key
      --open <OPEN>              on: anyone who connects with the address becomes a member, without an invite. off: only whom the server invites. The database keeps it, and admins may change it. Without it, as kept, off at first
      --blob-quota <BLOB_QUOTA>  The MiB the images and files may take before the ones used longest ago go. A smaller one than before deletes those at the start, but the database file keeps its size, and new images and files fill it. To make the file smaller, copy the database with backup and restore the copy [default: {quota}]
      --blob-kbps <BLOB_KBPS>    Sends images and files to clients at most this fast, in kbit/s, at least 128, to leave room on a small uplink for the voice. Without it, as fast as they go
      --relay-mbps <RELAY_MBPS>  What the server relays for watchers that cannot reach a sharer directly may take at most, in Mbit/s. Each relayed watcher takes up to the relay rate an admin sets, {relay} by default, both ways; an admin sets at most this, up to 20 [default: {RELAY_MBPS}]
  -V, --version                  Print version
  -h, --help                     Print help
",
        listen = listen(),
        quota = BLOB_QUOTA >> 20,
        relay = f64::from(howl_proto::DEFAULT_RELAY_BITRATE) / 1e6,
    )
}

fn backup_help() -> String {
    format!(
        "\
Copies the database to a new file while the server runs.

The server's key is not in the database: keep the --key file with the copy. A server that starts without it makes a new key, which no client and no invite link knows.

Before the server brings a database of an older schema up to date, it makes such a copy itself, beside the database, as <db>.schema-<N>.<unix ms>.bak, and keeps the newest 3. N is the schema the copy holds: restore it with a server of the release that made it.

To restore a copy: stop the server. Find the database's real path, as --db can be a symbolic link (`realpath <db>`). Put the copy in place of the file at that path, delete the -wal and -shm files beside it if they exist, and start the server. Those files hold changes of the replaced database, which the server would apply to the copy.

Usage: howl-server backup [OPTIONS] <PATH>

Arguments:
  <PATH>     The new file

Options:
      --db <DB>  The server's database [default: {DB}]
  -h, --help     Print help
"
    )
}

fn update_help() -> String {
    "\
Checks for or installs a newer signed release of howl-server.

Verifies the release manifest's Ed25519 signature and the archive's SHA-256 digest before atomically replacing the running executable. Restart the server process or service afterwards.

Usage: howl-server update [OPTIONS]

Options:
      --check      Check for updates without downloading or installing
      --url <URL>  Manifest URL [default: GitHub latest.json]
  -h, --help       Print help
"
    .to_owned()
}

fn listen() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::UNSPECIFIED, DEFAULT_PORT))
}

/// Reads the command line `args`, the program's name first.
fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, cli::Error> {
    use cli::Arg::*;
    let mut args = cli::Args::new(args, &["--channel"]);
    let mut o = Options {
        listen: listen(),
        key: KEY.into(),
        channels: Vec::new(),
        db: DB.into(),
        address: None,
        admin_invite: false,
        blob_quota: BLOB_QUOTA >> 20,
        blob_kbps: None,
        relay_mbps: RELAY_MBPS,
        open: None,
    };
    let mut first = true;
    while let Some(arg) = args.next_arg()? {
        match arg {
            Value(v) if first && v == "backup" => return parse_backup(args),
            Value(v) if first && v == "update" => return parse_update(args),
            Value(v) if first && v == "help" => {
                return Ok(Command::Help(match args.next_arg()? {
                    None => help(),
                    Some(Value(v)) if v == "backup" => backup_help(),
                    Some(Value(v)) if v == "update" => update_help(),
                    Some(arg) => return Err(arg.unexpected()),
                }));
            }
            Short('V') | Long("version") => return Ok(Command::Version),
            Short('h') | Long("help") => return Ok(Command::Help(help())),
            Long("listen") => o.listen = args.read(str::parse)?,
            Long("key") => o.key = args.value()?.into(),
            Long("channel") => o.channels.push(args.string()?),
            Long("db") => o.db = args.value()?.into(),
            Long("address") => o.address = Some(args.string()?),
            Long("admin-invite") => o.admin_invite = true,
            Long("blob-quota") => o.blob_quota = args.read(str::parse)?,
            Long("blob-kbps") => o.blob_kbps = Some(args.read(str::parse)?),
            Long("relay-mbps") => o.relay_mbps = args.read(str::parse)?,
            Long("open") => o.open = Some(args.read(switch)?),
            _ => return Err(arg.unexpected()),
        }
        first = false;
    }
    if o.channels.is_empty() {
        o.channels.push(CHANNEL.into());
    }
    Ok(Command::Serve(o))
}

fn switch(value: &str) -> Result<bool, &'static str> {
    match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err("expected on or off"),
    }
}

fn parse_backup(mut args: cli::Args) -> Result<Command, cli::Error> {
    use cli::Arg::*;
    let (mut path, mut db) = (None, PathBuf::from(DB));
    while let Some(arg) = args.next_arg()? {
        match arg {
            Short('h') | Long("help") => return Ok(Command::Help(backup_help())),
            Long("db") => db = args.value()?.into(),
            Value(v) if path.is_none() => path = Some(v.into()),
            _ => return Err(arg.unexpected()),
        }
    }
    let path = path.ok_or("missing <PATH>, the new file")?;
    Ok(Command::Backup { path, db })
}

fn parse_update(mut args: cli::Args) -> Result<Command, cli::Error> {
    use cli::Arg::*;
    let (mut check, mut url) = (false, None);
    while let Some(arg) = args.next_arg()? {
        match arg {
            Short('h') | Long("help") => return Ok(Command::Help(update_help())),
            Long("check") => check = true,
            Long("url") => url = Some(args.string()?),
            _ => return Err(arg.unexpected()),
        }
    }
    Ok(Command::Update { check, url })
}

#[tokio::main]
async fn main() -> ExitCode {
    let command = match parse(std::env::args_os()) {
        Ok(command) => command,
        Err(e) => {
            log(format_args!(
                "error: {e}\n\nFor more information, try '--help'."
            ));
            return ExitCode::from(2);
        }
    };
    match run(command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log(e);
            ExitCode::FAILURE
        }
    }
}

async fn run(command: Command) -> std::io::Result<()> {
    let args = match command {
        Command::Serve(options) => options,
        Command::Backup { path, db } => return howl_server::backup(&db, &path),
        Command::Update { check, url } => return run_server_update(check, url).await,
        Command::Version => {
            println!("howl-server {VERSION}");
            return Ok(());
        }
        Command::Help(text) => {
            print!("{text}");
            return Ok(());
        }
    };
    if let Some(addr) = args.address.as_deref().filter(|a| host_of(a).is_none()) {
        return Err(std::io::Error::other(format!("bad --address {addr:?}")));
    }
    let key = load_or_create_keypair(&args.key)?;
    let mut server = Server::bind(args.listen, key, args.channels, &args.db).await?;
    if let Some(addr) = args.address.clone() {
        server.set_address(addr)?;
    }
    server.set_blob_quota(args.blob_quota.saturating_mul(1 << 20));
    server.set_relay_mbps(args.relay_mbps);
    if let Some(kbps) = args.blob_kbps {
        server.set_blob_kbps(kbps)?;
    }
    if let Some(open) = args.open {
        server.set_open(open)?;
    }
    // Kept on the disk before it is printed, so a printed invite works.
    let admin = server.admin_invite(args.admin_invite)?;
    // Before the address goes out, so a signal from whoever reads it stops
    // the server in order.
    let stop = stop_signal()?;
    let local = server.local_addr()?;
    // As with `log`, a line that cannot be written stops nothing. The next
    // start prints the first admin's invite again until it is used.
    let mut out = io::stdout();
    let _ = writeln!(out, "listening on {local}");
    let _ = writeln!(out, "server key {}", hex(&server.public_key()));
    if let Some(token) = admin {
        if args.address.is_none() && local.ip().is_unspecified() {
            log(format_args!(
                "the admin invite names {local}, which no one can dial: give --address"
            ));
        }
        let invite = Invite {
            addr: args.address.unwrap_or_else(|| local.to_string()),
            key: ServerKey(server.public_key()),
            token: Some(token),
            channel: None,
        };
        let _ = writeln!(out, "admin invite {}", invite.link());
    }
    server.run(stop).await
}

fn current_server_target() -> Option<UpdateTarget> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    return Some(UpdateTarget::ServerLinuxX86_64);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return Some(UpdateTarget::ServerLinuxAarch64);
    #[cfg(not(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )))]
    None
}

fn prepare_executable(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

async fn run_server_update(check_only: bool, url: Option<String>) -> std::io::Result<()> {
    let target = current_server_target().ok_or_else(|| {
        std::io::Error::other("self-update is only supported for Linux x86_64 and aarch64 servers")
    })?;
    let exe_path = std::env::current_exe()?;
    let outcome = tokio::task::spawn_blocking(move || {
        run_update(UpdateArgs::production(
            target,
            check_only,
            url.as_deref(),
            &exe_path,
            prepare_executable,
        ))
    })
    .await
    .map_err(|e| std::io::Error::other(e.to_string()))??;
    match outcome {
        UpdateOutcome::UpToDate(v) => println!("howl-server {v} is up to date"),
        UpdateOutcome::Available {
            current,
            next,
            notes_url,
        } => {
            println!("update available: {current} -> {next} ({notes_url})");
        }
        UpdateOutcome::Updated {
            previous,
            next,
            path,
        } => {
            println!(
                "updated howl-server {previous} -> {next} at {}",
                path.display()
            );
            println!("restart the service to run the new version.");
        }
    }
    Ok(())
}

/// SIGINT or SIGTERM, with which a terminal or a service manager stops a
/// server.
#[cfg(unix)]
fn stop_signal() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

/// Ctrl+C, the console window closing, or the system shutting down.
#[cfg(windows)]
fn stop_signal() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::windows::{ctrl_c, ctrl_close, ctrl_shutdown};
    let mut interrupt = ctrl_c()?;
    let mut close = ctrl_close()?;
    let mut shutdown = ctrl_shutdown()?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = close.recv() => {}
            _ = shutdown.recv() => {}
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Command, String> {
        let args = ["howl-server"].iter().chain(args).map(OsString::from);
        parse(args).map_err(|e| e.to_string())
    }

    fn serve(args: &[&str]) -> Options {
        match parsed(args) {
            Ok(Command::Serve(options)) => options,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    #[test]
    fn options_left_out_take_their_defaults() {
        let o = serve(&[]);
        assert_eq!(o.listen, "0.0.0.0:7878".parse().unwrap());
        assert_eq!(o.key, PathBuf::from("howl-server.key"));
        assert_eq!(o.channels, ["Lobby"]);
        assert_eq!(o.db, PathBuf::from("howl-server.db"));
        assert_eq!((o.address, o.admin_invite), (None, false));
        assert_eq!((o.blob_quota, o.blob_kbps), (BLOB_QUOTA >> 20, None));
        assert_eq!((o.relay_mbps, o.open), (RELAY_MBPS, None));
    }

    #[test]
    fn each_option_sets_its_value_and_channels_repeat() {
        let o = serve(&[
            "--listen=127.0.0.1:9000",
            "--key",
            "k",
            "--channel",
            "A",
            "--channel",
            "B",
            "--db",
            "d.db",
            "--address",
            "howl.example:9000",
            "--admin-invite",
            "--blob-quota",
            "5",
            "--blob-kbps",
            "256",
            "--relay-mbps",
            "7",
            "--open",
            "on",
        ]);
        assert_eq!(o.listen, "127.0.0.1:9000".parse().unwrap());
        assert_eq!((o.key, o.db), (PathBuf::from("k"), PathBuf::from("d.db")));
        assert_eq!(o.channels, ["A", "B"]);
        assert_eq!(o.address.as_deref(), Some("howl.example:9000"));
        assert!(o.admin_invite);
        assert_eq!((o.blob_quota, o.blob_kbps, o.relay_mbps), (5, Some(256), 7));
        assert_eq!(o.open, Some(true));
        assert_eq!(serve(&["--open=off"]).open, Some(false));
    }

    #[test]
    fn backup_takes_a_path_and_a_database() {
        let backup = |path: &str, db: &str| Command::Backup {
            path: path.into(),
            db: db.into(),
        };
        assert_eq!(parsed(&["backup", "c.db"]), Ok(backup("c.db", DB)));
        assert_eq!(
            parsed(&["backup", "--db", "s.db", "c.db"]),
            Ok(backup("c.db", "s.db"))
        );
        for wrong in [
            &["backup"][..],
            &["backup", "a", "b"],
            &["--db", "s.db", "backup", "c"],
        ] {
            assert!(parsed(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn help_names_every_option_and_backup_s_restore_steps() {
        for args in [&["--help"][..], &["-h"], &["help"]] {
            let Ok(Command::Help(text)) = parsed(args) else {
                panic!("{args:?}");
            };
            assert!(
                text.contains("--relay-mbps") && text.contains("backup"),
                "{text}"
            );
        }
        for args in [&["backup", "--help"][..], &["help", "backup"]] {
            let Ok(Command::Help(text)) = parsed(args) else {
                panic!("{args:?}");
            };
            assert!(text.contains("realpath <db>"), "{text}");
        }
        for args in [&["update", "--help"][..], &["help", "update"]] {
            let Ok(Command::Help(text)) = parsed(args) else {
                panic!("{args:?}");
            };
            assert!(text.contains("--check") && text.contains("--url"), "{text}");
        }
    }

    #[test]
    fn update_and_version_parse_cleanly() {
        assert_eq!(parsed(&["--version"]), Ok(Command::Version));
        assert_eq!(parsed(&["-V"]), Ok(Command::Version));
        assert_eq!(
            parsed(&["update"]),
            Ok(Command::Update {
                check: false,
                url: None,
            })
        );
        assert_eq!(
            parsed(&[
                "update",
                "--check",
                "--url",
                "https://example.com/latest.json"
            ]),
            Ok(Command::Update {
                check: true,
                url: Some("https://example.com/latest.json".to_owned()),
            })
        );
        assert!(parsed(&["update", "extra"]).is_err());
    }

    /// A value left out or empty, or a single option given twice, is
    /// refused: a launch script with an empty variable or a stale option
    /// stops, rather than serving another database, key or quota.
    #[test]
    fn a_left_out_empty_or_repeated_value_is_refused() {
        for (args, named) in [
            (&["--db", ""][..], "--db"),
            (&["--db="], "--db"),
            (&["--key", "--help"], "--key"),
            (&["--key", "--admin-invite"], "--key"),
            (&["--channel", ""], "--channel"),
            (
                &["--blob-quota", "256", "--blob-quota", "0"],
                "--blob-quota",
            ),
            (&["--admin-invite", "--admin-invite"], "--admin-invite"),
            (&["backup", "--db", "", "c.db"], "--db"),
            (&["backup", "--db", "--help", "c.db"], "--db"),
            (&["backup", "--db", "a.db", "--db", "b.db", "c.db"], "--db"),
        ] {
            let refused = parsed(args).map(|_| ()).unwrap_err();
            assert!(refused.contains(named), "{args:?}: {refused}");
        }
        let o = serve(&["--key=--help", "--channel=-A", "--channel", "B"]);
        assert_eq!(
            (o.key, o.channels),
            (PathBuf::from("--help"), vec!["-A".into(), "B".into()])
        );
    }

    /// A wrong option or value is refused, naming what was wrong.
    #[test]
    fn a_bad_flag_or_value_is_refused_by_name() {
        for (args, named) in [
            (&["--bogus"][..], "--bogus"),
            (&["--listen", "x"], "--listen"),
            (&["--blob-quota", "-1"], "--blob-quota"),
            (&["--blob-kbps", "5x"], "--blob-kbps"),
            (&["--admin-invite=3"], "--admin-invite"),
            (&["--open", "yes"], "--open"),
            (&["--open"], "--open"),
            (&["--key"], "--key"),
            (&["extra"], "extra"),
        ] {
            let refused = parsed(args).unwrap_err();
            assert!(refused.contains(named), "{args:?}: {refused}");
        }
    }
}
