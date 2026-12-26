//! 正在玩: the game this device runs, and how far its pictures are on each
//! server. The game's name goes out at once. Its pictures follow once this
//! device made them and the server has them, both in one message, so no
//! picture holds the name back.

use std::collections::{HashMap, HashSet};

use super::fx::Fx;
use super::images::{Art, Images, Job, Target};
use super::outbox::Outbox;
use crate::cache::Cache;
use crate::view::{Game, Hash, ServerKey, Source};

/// The game this device runs, as it last said.
#[derive(Default)]
pub(super) struct Running {
    game: Option<Game>,
    icon: Picture,
    wide: Picture,
    /// The blob made of each picture since the start, by the hash of its
    /// bytes, so a game that starts again is not made again.
    made: HashMap<(Art, Hash), Hash>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Picture {
    /// The device has none, or none the core can use.
    #[default]
    None,
    /// On its way, from the bytes of this hash.
    Making(Hash),
    Made(Hash),
}

impl Running {
    /// The device runs `game` now: a picture that changed is made, and what
    /// an earlier one still makes comes to nothing.
    pub(super) fn set(&mut self, game: Option<Game>, images: &mut Images, fx: &mut Fx) {
        for art in [Art::Icon, Art::Wide] {
            let new = game.as_ref().and_then(|g| bytes(g, art));
            if new == self.game.as_ref().and_then(|g| bytes(g, art)) {
                continue;
            }
            images.cancel(Target::Game(art));
            let picture = new.map_or(Picture::None, |bytes| {
                let of = Hash::of(bytes);
                let made = self.made.get(&(art, of));
                if let Some(blob) = made.filter(|b| images.cache().has(**b)) {
                    return Picture::Made(*blob);
                }
                let job = Job::Set(Target::Game(art));
                images.make(job, Source::Bytes(bytes.to_vec()), fx);
                Picture::Making(of)
            });
            *self.picture(art) = picture;
        }
        self.game = game;
    }

    /// What the core made of the picture, or `None` for nothing.
    pub(super) fn made(&mut self, art: Art, blob: Option<Hash>) {
        let Picture::Making(of) = *self.picture(art) else {
            return;
        };
        if let Some(blob) = blob {
            self.made.insert((art, of), blob);
        }
        *self.picture(art) = blob.map_or(Picture::None, Picture::Made);
    }

    fn picture(&mut self, art: Art) -> &mut Picture {
        match art {
            Art::Icon => &mut self.icon,
            Art::Wide => &mut self.wide,
        }
    }

    /// The blobs made of its pictures.
    pub(super) fn blobs(&self) -> impl Iterator<Item = Hash> + use<> {
        [self.icon, self.wide].into_iter().filter_map(|p| match p {
            Picture::Made(blob) => Some(blob),
            Picture::None | Picture::Making(_) => None,
        })
    }

    /// The game as a server hears of it, with the pictures `[icon, wide]`.
    pub(super) fn with(&self, [icon, wide]: [Option<Hash>; 2]) -> Option<howl_proto::Game> {
        let named = self.game.as_ref()?.named.clone();
        Some(howl_proto::Game {
            icon,
            wide,
            ..named
        })
    }
}

fn bytes(game: &Game, art: Art) -> Option<&std::sync::Arc<[u8]>> {
    match art {
        Art::Icon => game.icon.as_ref(),
        Art::Wide => game.wide.as_ref(),
    }
}

/// The pictures of games as one server has them of this user.
#[derive(Default)]
pub(super) struct Shelf {
    /// Those it stored since the start. It may have let one go since, and
    /// says so once a game names it.
    stored: HashSet<Hash>,
    /// The uploads of this session that the game played now needs, or that
    /// are on their way.
    puts: HashMap<Hash, Put>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Put {
    Going,
    Stored,
    /// Not tried again before the next session or the next game.
    Failed,
}

impl Shelf {
    /// The uploads of the session before ended with it.
    pub(super) fn welcome(&mut self) {
        self.puts.clear();
    }

    /// The pictures `[icon, wide]` of `running` to name to the server: none
    /// until each is there or cannot be. Starts the uploads of those it
    /// lacks, once nothing the user sends waits for an upload.
    pub(super) fn named(
        &mut self,
        key: ServerKey,
        running: &Running,
        cache: &Cache,
        outbox: &mut Outbox,
        fx: &mut Fx,
    ) -> [Option<Hash>; 2] {
        self.puts
            .retain(|blob, put| *put == Put::Going || running.blobs().any(|b| b == *blob));
        let mut waits = false;
        let named = [running.icon, running.wide].map(|picture| {
            let blob = match picture {
                Picture::None => return None,
                Picture::Making(_) => {
                    waits = true;
                    return None;
                }
                Picture::Made(blob) => blob,
            };
            if self.stored.contains(&blob) {
                return Some(blob);
            }
            // A file the disk did not take has nothing to send.
            if self.puts.get(&blob) == Some(&Put::Failed) || !cache.has(blob) {
                return None;
            }
            waits = true;
            if !self.puts.contains_key(&blob) && cache.ready(blob) && outbox.idle() {
                self.puts.insert(blob, Put::Going);
                outbox.put(key, blob, fx);
            }
            None
        });
        if waits { [None; 2] } else { named }
    }

    /// The server stored the blob, or did not.
    pub(super) fn landed(&mut self, blob: Hash, stored: bool) {
        let Some(put) = self.puts.get_mut(&blob) else {
            return;
        };
        *put = if stored { Put::Stored } else { Put::Failed };
        if stored {
            self.stored.insert(blob);
        }
    }

    /// The server left these out of the game: one that it did not store in
    /// this session is gone there, and goes up again.
    pub(super) fn left_out(&mut self, blobs: Vec<Hash>) {
        for blob in blobs {
            if !self.puts.contains_key(&blob) {
                self.stored.remove(&blob);
            }
        }
    }
}
