use std::ffi::OsString;
use std::io::BufRead;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use howl_bot::log;
use howl_bot::runner::{self, Options};
use howl_proto::{Invite, cli};
use tokio::runtime::Runtime;

const STATE: &str = ".howl-bot";

const HELP: &str = "\
Runs a plugin as an extension of a Howl server

Usage: howl-bot run <PLUGIN> [OPTIONS]
       howl-bot dev <PLUGIN> [--trace]

Commands:
  run  Connects the plugin to its server, and keeps it connected
  dev  Runs the plugin on a server of its own, with its scopes granted; each line typed is a member's chat message

Arguments:
  <PLUGIN>  The directory with plugin.json

Options:
      --link <LINK>    The extension link an admin made, to register with. A later run needs none.
                       Give - to read it from stdin, so it stays out of the process list
      --state <STATE>  The extension's key and server; keep it private [default: <PLUGIN>/.howl-bot]
      --trace          Logs every line to and from the plugin
  -h, --help           Print help
";

#[derive(Debug, PartialEq)]
enum Command {
    Run(Options),
    Dev { plugin: PathBuf, trace: bool },
    Help,
}

/// Reads the command line `args`, and the link from `stdin` for
/// `--link -`. An error names no link, as a link may hold the token of an
/// extension link that no one has used yet.
fn parse(args: impl IntoIterator<Item = OsString>, stdin: impl BufRead) -> Result<Command, String> {
    read_args(args, stdin).map_err(|e| cli::redact(&e.to_string()))
}

fn read_args(
    args: impl IntoIterator<Item = OsString>,
    stdin: impl BufRead,
) -> Result<Command, cli::Error> {
    use cli::Arg::*;
    let mut args = cli::Args::new(args, &[]);
    let mut command = None;
    let mut plugin: Option<PathBuf> = None;
    let mut link = None;
    let mut state: Option<PathBuf> = None;
    let mut trace = false;
    while let Some(arg) = args.next_arg()? {
        match arg {
            Short('h') | Long("help") => return Ok(Command::Help),
            Value(v) if command.is_none() && (v == "run" || v == "dev") => command = Some(v),
            Value(v) if command.is_some() && plugin.is_none() => plugin = Some(v.into()),
            Long("link") => link = Some(args.value()?),
            Long("state") => state = Some(args.value()?.into()),
            Long("trace") => trace = true,
            _ => return Err(arg.unexpected()),
        }
    }
    let Some(command) = command else {
        return Ok(Command::Help);
    };
    let plugin = plugin.ok_or("missing <PLUGIN>, the directory with plugin.json")?;
    if command == "dev" {
        if link.is_some() || state.is_some() {
            return Err("dev takes no --link or --state".into());
        }
        return Ok(Command::Dev { plugin, trace });
    }
    let link = link.map(|l| read_link(l, stdin)).transpose()?;
    let state = state.unwrap_or_else(|| plugin.join(STATE));
    Ok(Command::Run(Options {
        plugin,
        state,
        link,
        trace,
    }))
}

/// The link `--link` gave, or the first line of `stdin` for `-`.
fn read_link(value: OsString, mut stdin: impl BufRead) -> Result<Invite, cli::Error> {
    let text = if value == "-" {
        log!("howl-bot: reading the extension link from stdin");
        let mut line = String::new();
        stdin
            .read_line(&mut line)
            .map_err(|e| format!("--link -: cannot read stdin: {e}"))?;
        line
    } else {
        value.into_string().unwrap_or_default()
    };
    Invite::parse(&text).ok_or_else(|| "--link: not a howl:// link".into())
}

/// How long the plugin's tasks get to end, which kills the plugin.
const STOP_WAIT: Duration = Duration::from_millis(100);

fn main() -> ExitCode {
    let command = match parse(std::env::args_os(), std::io::stdin().lock()) {
        Ok(c) => c,
        Err(e) => {
            log!("howl-bot: {e}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    let runtime = Runtime::new().expect("the runtime starts");
    let ran = runtime.block_on(async {
        match command {
            Command::Help => {
                print!("{HELP}");
                Ok(())
            }
            Command::Run(o) => tokio::select! {
                ran = runner::run(o) => ran.map(|never| match never {}),
                _ = tokio::signal::ctrl_c() => Ok(()),
            },
            Command::Dev { plugin, trace } => tokio::select! {
                ran = howl_bot::dev::dev(plugin, trace, tokio::io::stdin(), tokio::io::stdout()) => ran,
                _ = tokio::signal::ctrl_c() => Ok(()),
            },
        }
    });
    // Dropping the runtime would wait for its blocking calls too, and
    // `dev`'s read of stdin ends only with the next line typed.
    runtime.shutdown_timeout(STOP_WAIT);
    match ran {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            log!("howl-bot: {why}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "howl://127.0.0.1:7900/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA?i=AAAAAAAAAAAAAAAAAAAAAA";

    fn parse_str(args: &[&str]) -> Result<Command, String> {
        parse_with_stdin(args, "")
    }

    fn parse_with_stdin(args: &[&str], stdin: &str) -> Result<Command, String> {
        let args = std::iter::once("howl-bot").chain(args.iter().copied());
        parse(args.map(OsString::from), stdin.as_bytes())
    }

    fn run_with(link: &str) -> Command {
        Command::Run(Options {
            plugin: "dice".into(),
            state: PathBuf::from("dice").join(STATE),
            link: Invite::parse(link),
            trace: false,
        })
    }

    #[test]
    fn the_link_comes_from_stdin_for_a_dash() {
        let given = format!("  {LINK}\n");
        assert_eq!(
            parse_with_stdin(&["run", "dice", "--link", "-"], &given).unwrap(),
            run_with(LINK)
        );
        let e = parse_with_stdin(&["run", "dice", "--link", "-"], "").unwrap_err();
        assert!(e.contains("not a howl:// link"), "{e}");
        assert!(
            parse_with_stdin(&["dev", "dice", "--link", "-"], LINK).is_err(),
            "dev takes no link, from stdin or not"
        );
    }

    #[test]
    fn an_error_shows_no_token() {
        let secret = "howl://bad?i=SYNTHETIC_TOKEN";
        let lines = [
            parse_str(&["run", "dice", "--link", secret]),
            parse_str(&["run", "dice", "--link", "-"]),
            parse_with_stdin(&["run", "dice", "--link", "-"], secret),
            parse_str(&["run", "dice", secret]),
            parse_str(&["run", "dice", &format!("--trace={secret}")]),
            parse_str(&[
                "run",
                "dice",
                &format!("--state={secret}"),
                "--link",
                secret,
            ]),
        ];
        for line in lines {
            let e = line.unwrap_err();
            assert!(!e.contains("SYNTHETIC_TOKEN"), "{e}");
        }
    }

    #[test]
    fn the_command_line_reads() {
        assert_eq!(
            parse_str(&["run", "dice", "--link", LINK, "--trace"]).unwrap(),
            Command::Run(Options {
                plugin: "dice".into(),
                state: PathBuf::from("dice").join(STATE),
                link: Invite::parse(LINK),
                trace: true,
            })
        );
        assert_eq!(
            parse_str(&["run", "dice", "--state", "s"]).unwrap(),
            Command::Run(Options {
                plugin: "dice".into(),
                state: "s".into(),
                link: None,
                trace: false,
            })
        );
        assert_eq!(
            parse_str(&["dev", "dice"]).unwrap(),
            Command::Dev {
                plugin: "dice".into(),
                trace: false
            }
        );
        assert_eq!(parse_str(&[]).unwrap(), Command::Help);
        assert!(parse_str(&["run"]).unwrap_err().contains("PLUGIN"));
        assert!(
            parse_str(&["run", "dice", "--link", "x"])
                .unwrap_err()
                .contains("howl://")
        );
        assert!(parse_str(&["dev", "dice", "--state", "s"]).is_err());
        assert!(parse_str(&["run", "a", "b"]).is_err());
    }
}
