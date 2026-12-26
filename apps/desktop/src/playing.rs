//! 正在玩: while the user shares it, every `POLL` the app reads which game
//! Steam runs on this device and tells the core. Steam alone says so, and
//! what Steam does not vouch for shows as no game. The game's name goes
//! first, and its pictures from Steam's cache follow.

mod appinfo;
mod art;

use std::time::Duration;

use howl_ui::core::{Game, log};
use howl_ui::live::core;
use howl_ui::task;
use nsh_core::prelude::*;

use crate::host::{Steam, host};
use crate::state::State;
use appinfo::AppInfo;
use art::Art;

const POLL: Duration = Duration::from_secs(5);

/// Whether this device can tell which game runs, so the setting to share
/// it means something here.
pub fn reads_games() -> bool {
    host().steam.is_some()
}

/// Tells the core of the game while the user shares it, and reads nothing
/// of Steam while they do not. Call it once, from the app's root.
pub fn watch(state: State) {
    let Some(read) = host().steam else {
        return;
    };
    let shares = computed(move || state.live.share_game());
    effect(move || {
        if !shares.get() {
            return;
        }
        // Ends with this run of the effect, as the user stops sharing.
        task::owned(async move {
            let mut finder = Finder::default();
            loop {
                let found = blocking(move || {
                    let steam = read();
                    let game = finder.game(&steam);
                    (finder, steam, game)
                });
                let Ok((back, steam, game)) = found.await else {
                    core(|c| c.set_playing(None));
                    return;
                };
                finder = back;
                // Each time, not as it changes: the core forgets the game
                // as the setting goes off, which may be back on before
                // this task hears of it.
                let pictures = game.is_some() && finder.lacks_art();
                core(|c| c.set_playing(game));
                if pictures {
                    let found = blocking(move || {
                        finder.read_art(&steam);
                        let game = finder.game(&steam);
                        (finder, game)
                    });
                    let Ok((back, game)) = found.await else {
                        core(|c| c.set_playing(None));
                        return;
                    };
                    finder = back;
                    core(|c| c.set_playing(game));
                }
                timer(POLL).await;
            }
        });
    });
}

/// Keeps what the last look-up found, so Steam's files are read once for
/// each game started. One that found nothing runs again at the next poll:
/// Steam may be writing the files, or add a game just installed.
#[derive(Default)]
struct Finder {
    looked_up: Option<(u32, Option<AppInfo>)>,
    /// The pictures of that app, once read: a game without any is not read
    /// again while it runs.
    art: Option<Art>,
}

impl Finder {
    fn game(&mut self, steam: &Steam) -> Option<Game> {
        let Some(app) = running(steam) else {
            *self = Self::default();
            return None;
        };
        let new = self.looked_up.as_ref().is_none_or(|(of, _)| *of != app);
        if new {
            self.art = None;
        }
        if new || matches!(self.looked_up, Some((_, None))) {
            let found = appinfo::look_up(&steam.dir, app);
            match &found {
                Ok(None) if new => log(format_args!(
                    "howl: Steam's files hold no data of app {app}"
                )),
                Err(e) if new => {
                    log(format_args!(
                        "howl: Steam's data of app {app} does not read: {e}"
                    ));
                }
                _ => {}
            }
            self.looked_up = Some((app, found.ok().flatten()));
        }
        let (_, info) = self.looked_up.as_ref()?;
        let mut game = playing(steam, info.as_ref())?;
        if let Some(art) = &self.art {
            (game.icon, game.wide) = (art.icon.clone(), art.wide.clone());
        }
        Some(game)
    }

    fn lacks_art(&self) -> bool {
        self.art.is_none()
    }

    /// Reads the pictures of the app looked up last.
    fn read_art(&mut self, steam: &Steam) {
        if let Some((app, _)) = self.looked_up {
            self.art = Some(art::look_up(&steam.dir, app));
        }
    }
}

/// The app of Steam's that runs, by Steam's word alone: its type is yet
/// to be known.
fn running(steam: &Steam) -> Option<u32> {
    const SHORTCUT: u32 = 1 << 31;
    let app = steam.running_app;
    (steam.alive && steam.app_flag && app != 0 && app & SHORTCUT == 0).then_some(app)
}

/// The game this device plays: an app that runs, and that Steam's data
/// calls a game or a demo. A tool, an application and an app of unknown
/// type are none.
fn playing(steam: &Steam, info: Option<&AppInfo>) -> Option<Game> {
    let (app, info) = (running(steam)?, info?);
    let is_game = ["game", "demo"]
        .iter()
        .any(|k| info.kind.eq_ignore_ascii_case(k));
    is_game
        .then(|| Game::new(app, &info.name, info.name_zh.as_deref()))
        .flatten()
}

#[cfg(test)]
#[path = "../tests/support/steam.rs"]
mod fixture;
#[cfg(test)]
mod tests;
