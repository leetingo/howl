//! What servers show that names each blob this device holds. Lines leave
//! the chat held long before their files leave the cache, so the names last
//! apart from them, and as long as the file. What this user alone names,
//! their avatars and the lines not sent yet, is in `Model::pinned`.

use std::collections::{HashMap, HashSet};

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
            NamedBy::Face(_) => None,
        })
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
