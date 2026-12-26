//! What names each blob this device holds: what servers show, and
//! 我的表情, which is the blobs with `NamedBy::Mine` and nothing besides.
//! Lines leave the chat held long before their files leave the cache, so
//! the names last apart from them, and as long as the file. This user's
//! avatars and the lines not sent yet are in `Model::pinned`.

use std::collections::{HashMap, HashSet};

use howl_proto::Sticker;

use super::fx::Fx;
use crate::cache::Cache;
use crate::store::{NamedBy, Write};
use crate::view::{Hash, ServerKey};

pub(super) struct Names {
    /// One entry for each file of the cache, and for each blob a server
    /// was asked for since the start: every message heard since that names
    /// it, and those of the lines held as the entry began.
    blobs: HashMap<Hash, HashSet<NamedBy>>,
    /// The blobs that lost a name, until `take_lost`.
    lost: Vec<Hash>,
}

impl Names {
    /// The names `kept` of the files in the cache. Any other blob never
    /// came, or a crash kept its names and not its file.
    pub(super) fn new(kept: Vec<(Hash, NamedBy)>, cache: &Cache, fx: &mut Fx) -> Self {
        let mut blobs: HashMap<_, HashSet<_>> =
            cache.blobs().map(|b| (b, HashSet::new())).collect();
        for (blob, by) in kept {
            match blobs.get_mut(&blob) {
                Some(names) => drop(names.insert(by)),
                None => fx.write(Write::ForgetBlob(blob)),
            }
        }
        let lost = Vec::new();
        Self { blobs, lost }
    }

    pub(super) fn knows(&self, blob: Hash) -> bool {
        self.blobs.contains_key(&blob)
    }

    /// This device gets the blob, which `by` name so far.
    pub(super) fn hold(&mut self, blob: Hash, by: Vec<NamedBy>, fx: &mut Fx) {
        self.blobs.entry(blob).or_default();
        by.into_iter().for_each(|by| self.add(blob, by, fx));
    }

    /// `by` names the blob, which matters only for one held.
    pub(super) fn add(&mut self, blob: Hash, by: NamedBy, fx: &mut Fx) {
        if (self.blobs.get_mut(&blob)).is_some_and(|names| names.insert(by)) {
            fx.write(Write::Named(blob, by));
        }
    }

    pub(super) fn has(&self, blob: Hash, by: NamedBy) -> bool {
        self.blobs.get(&blob).is_some_and(|n| n.contains(&by))
    }

    /// The server of each message that names the blob.
    pub(super) fn said_on(&self, blob: Hash) -> impl Iterator<Item = ServerKey> + '_ {
        let names = self.blobs.get(&blob).into_iter().flatten();
        names.filter_map(|by| match by {
            NamedBy::Message { server, .. } => Some(*server),
            NamedBy::Face(_) | NamedBy::Set(_) | NamedBy::Mine { .. } => None,
        })
    }

    /// Whether the blob's file stays when it loses another name. An avatar,
    /// an icon or a game's picture counts only while a server shows it, as `Model::pinned`
    /// tells.
    pub(super) fn keep(&self, blob: Hash) -> bool {
        let mut names = self.blobs.get(&blob).into_iter().flatten();
        names.any(|by| !matches!(by, NamedBy::Face(_)))
    }

    /// 我的表情, newest first.
    pub(super) fn mine(&self) -> Vec<Sticker> {
        let mut mine: Vec<_> = (self.blobs.iter())
            .flat_map(|(hash, names)| names.iter().map(move |by| (*hash, *by)))
            .filter_map(|(hash, by)| match by {
                NamedBy::Mine { width, height, nth } => Some((
                    nth,
                    Sticker {
                        hash,
                        width,
                        height,
                    },
                )),
                _ => None,
            })
            .collect();
        mine.sort_unstable_by_key(|(nth, _)| std::cmp::Reverse(*nth));
        mine.into_iter().map(|(_, sticker)| sticker).collect()
    }

    /// Puts the sticker, whose blob is held, first in 我的表情.
    pub(super) fn add_mine(&mut self, sticker: Sticker, fx: &mut Fx) {
        let nths = self.blobs.values().flatten().filter_map(|by| match by {
            NamedBy::Mine { nth, .. } => Some(*nth),
            _ => None,
        });
        let nth = nths.max().map_or(0, |last| last + 1);
        let (width, height) = (sticker.width, sticker.height);
        self.add(sticker.hash, NamedBy::Mine { width, height, nth }, fx);
    }

    /// The set of server `key` holds `stickers` and no other from now on.
    pub(super) fn set(&mut self, key: ServerKey, stickers: &[Sticker], fx: &mut Fx) {
        let set: HashSet<_> = stickers.iter().map(|s| s.hash).collect();
        let by = NamedBy::Set(key);
        for (&blob, names) in &mut self.blobs {
            if set.contains(&blob) {
                if names.insert(by) {
                    fx.write(Write::Named(blob, by));
                }
            } else if names.remove(&by) {
                fx.write(Write::Unnamed(blob, by));
                self.lost.push(blob);
            }
        }
    }

    /// The blobs nothing names, as far as this memory goes.
    pub(super) fn nameless(&self) -> impl Iterator<Item = Hash> + '_ {
        let none = |(_, names): &(&Hash, &HashSet<_>)| names.is_empty();
        self.blobs.iter().filter(none).map(|(blob, _)| *blob)
    }

    /// Takes away each name that is `gone`.
    pub(super) fn lose(&mut self, gone: impl Fn(&NamedBy) -> bool, fx: &mut Fx) {
        for (&blob, names) in &mut self.blobs {
            for by in names.extract_if(|by| gone(by)) {
                fx.write(Write::Unnamed(blob, by));
                self.lost.push(blob);
            }
        }
    }

    /// Takes the sticker out of 我的表情.
    pub(super) fn lose_mine(&mut self, sticker: Hash, fx: &mut Fx) {
        let names = self.blobs.get_mut(&sticker).into_iter();
        for by in names.flat_map(|n| n.extract_if(|by| matches!(by, NamedBy::Mine { .. }))) {
            fx.write(Write::Unnamed(sticker, by));
            self.lost.push(sticker);
        }
    }

    /// A line the server had not numbered names these no more.
    pub(super) fn release(&mut self, blobs: Vec<Hash>) {
        self.lost.extend(blobs);
    }

    pub(super) fn take_lost(&mut self) -> Vec<Hash> {
        std::mem::take(&mut self.lost)
    }

    /// The file is gone, and what named it is forgotten with it.
    pub(super) fn forget(&mut self, blob: Hash, fx: &mut Fx) {
        if self.blobs.remove(&blob).is_some() {
            fx.write(Write::ForgetBlob(blob));
        }
    }
}
