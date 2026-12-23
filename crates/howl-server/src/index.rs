//! The blobs the server keeps, as the hub knows them: the images they hold
//! and their sizes, so it checks a reference without the disk, and the order they
//! were last used in, so it knows which to drop once they outgrow the
//! quota.

use std::collections::{HashMap, HashSet};

use howl_proto::{Hash, Image, MAX_FILE, MAX_PICTURE, Purpose};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meta {
    /// The image its bytes hold, by their headers; `None` for any other
    /// file.
    pub image: Option<Image>,
    pub size: u32,
    /// When a message last named it or a client last fetched it, in
    /// milliseconds since the Unix epoch.
    pub used: u64,
}

/// A blob as the index keeps it, and as `evict` gives it.
pub struct Entry {
    meta: Meta,
    /// Orders the uses, which a millisecond clock cannot tell apart.
    tick: u64,
}

pub struct Index {
    blobs: HashMap<Hash, Entry>,
    total: u64,
    large_total: u64,
    /// The bytes the blobs may take.
    pub quota: u64,
    next_tick: u64,
}

fn is_large(meta: Meta) -> bool {
    meta.size as usize > MAX_PICTURE
}

impl Index {
    pub fn new(blobs: HashMap<Hash, Meta>, quota: u64) -> Self {
        let mut index = Self {
            blobs: HashMap::new(),
            total: 0,
            large_total: 0,
            quota,
            next_tick: 0,
        };
        let mut by_use: Vec<_> = blobs.into_iter().collect();
        by_use.sort_by_key(|(hash, meta)| (meta.used, *hash));
        for (hash, meta) in by_use {
            index.add(hash, meta);
        }
        index
    }

    /// The bytes large files (`> MAX_PICTURE`) may take before they evict each
    /// other: 75% of `quota`, reserving 25% for chat pictures, thumbnails,
    /// avatars, and icons (while still allowing at least one `MAX_FILE` when
    /// `quota` is large enough).
    pub fn large_quota(&self) -> u64 {
        self.quota
            .saturating_sub(self.quota / 4)
            .max(MAX_FILE as u64)
            .min(self.quota)
    }

    pub fn get(&self, hash: Hash) -> Option<Meta> {
        self.blobs.get(&hash).map(|e| e.meta)
    }

    pub fn fits(&self, hash: Hash, purpose: Purpose) -> bool {
        self.get(hash)
            .is_some_and(|m| purpose.allows(m.image, m.size as usize))
    }

    /// Marks the blob used at `now`; false when the server has none.
    pub fn touch(&mut self, hash: Hash, now: u64) -> bool {
        let Some(entry) = self.blobs.get_mut(&hash) else {
            return false;
        };
        entry.meta.used = now;
        entry.tick = self.next_tick;
        self.next_tick += 1;
        true
    }

    pub fn add(&mut self, hash: Hash, meta: Meta) {
        let tick = self.next_tick;
        self.next_tick += 1;
        self.put_back(hash, Entry { meta, tick });
    }

    /// Takes back a blob that `evict` dropped, in its place in the order of
    /// use.
    pub fn put_back(&mut self, hash: Hash, entry: Entry) {
        let meta = entry.meta;
        let old = self.blobs.insert(hash, entry);
        self.total += u64::from(meta.size);
        if is_large(meta) {
            self.large_total += u64::from(meta.size);
        }
        if let Some(old) = old {
            self.total -= u64::from(old.meta.size);
            if is_large(old.meta) {
                self.large_total -= u64::from(old.meta.size);
            }
        }
    }

    /// Takes the blob out; `None` when the server has none.
    pub fn remove(&mut self, hash: Hash) -> Option<Entry> {
        let entry = self.blobs.remove(&hash)?;
        let meta = entry.meta;
        self.total -= u64::from(meta.size);
        if is_large(meta) {
            self.large_total -= u64::from(meta.size);
        }
        Some(entry)
    }

    /// Drops the blobs used longest ago until large files fit `large_quota`
    /// and all blobs fit `quota`, never dropping `pinned`, and returns those
    /// it dropped. A chat message keeps naming a blob it dropped; a client
    /// that asks gets `Missing`.
    pub fn evict(&mut self, pinned: &HashSet<Hash>) -> Vec<(Hash, Entry)> {
        let large_cap = self.large_quota();
        if self.total <= self.quota && self.large_total <= large_cap {
            return Vec::new();
        }
        let mut old: Vec<_> = (self.blobs.iter())
            .filter(|(h, _)| !pinned.contains(h))
            .map(|(h, e)| (e.tick, *h, is_large(e.meta)))
            .collect();
        old.sort_unstable();
        let mut gone = Vec::new();
        if self.large_total > large_cap {
            for &(_, hash, large) in &old {
                if self.large_total <= large_cap {
                    break;
                }
                if large {
                    gone.extend(self.remove(hash).map(|e| (hash, e)));
                }
            }
        }
        for (_, hash, _) in old {
            if self.total <= self.quota {
                break;
            }
            gone.extend(self.remove(hash).map(|e| (hash, e)));
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use howl_proto::Format;

    use super::*;

    fn evict(index: &mut Index, pinned: &HashSet<Hash>) -> Vec<Hash> {
        index.evict(pinned).into_iter().map(|(h, _)| h).collect()
    }

    fn meta(size: u32, used: u64) -> Meta {
        Meta {
            image: Some(Image {
                format: Format::Jpeg,
                width: 256,
                height: 256,
            }),
            size,
            used,
        }
    }

    #[test]
    fn the_blobs_used_longest_ago_go_first_but_never_a_pinned_one() {
        let h = |n: u8| Hash([n; 32]);
        let kept = HashMap::from([(h(2), meta(10, 2)), (h(1), meta(10, 1))]);
        let mut index = Index::new(kept, 25);
        // At the same millisecond, the order of use still counts.
        index.add(h(3), meta(10, 2));
        index.touch(h(1), 2);
        assert_eq!(evict(&mut index, &HashSet::from([h(2)])), [h(3)]);
        assert_eq!(evict(&mut index, &HashSet::new()), []);
        index.add(h(4), meta(20, 2));
        assert_eq!(evict(&mut index, &HashSet::from([h(4)])), [h(2), h(1)]);
        assert!(index.get(h(4)).is_some());
        assert!(!index.touch(h(1), 3), "gone");
    }

    /// A chat file of `MAX_FILE` is about a tenth of the default quota: a
    /// new one drops just enough of the oldest to fit.
    #[test]
    fn a_blob_of_a_tenth_of_the_quota_drops_just_enough() {
        let h = |n: u8| Hash([n; 32]);
        let kept = (1..=9).map(|n| (h(n), meta(100, u64::from(n))));
        let mut index = Index::new(kept.collect(), 1000);
        index.add(h(10), meta(50, 10));
        assert_eq!(evict(&mut index, &HashSet::new()), []);
        index.add(h(11), meta(100, 11));
        assert_eq!(evict(&mut index, &HashSet::new()), [h(1)]);
        index.add(h(12), meta(250, 12));
        assert_eq!(
            evict(&mut index, &HashSet::new()),
            [h(2), h(3)],
            "back to 1000"
        );
        assert!(index.get(h(4)).is_some() && index.get(h(12)).is_some());
    }

    /// The database gives the blobs in no order; the index takes them in
    /// the order they were last used.
    #[test]
    fn a_new_index_orders_the_blobs_by_their_last_use() {
        let h = |n: u8| Hash([n; 32]);
        let used = [5, 1, 6, 3, 2, 4];
        let kept = (1..=6).map(|n| (h(n), meta(10, used[usize::from(n) - 1])));
        let mut index = Index::new(kept.collect(), 30);
        assert_eq!(evict(&mut index, &HashSet::new()), [h(2), h(5), h(4)]);
    }

    #[test]
    fn a_blob_fits_a_purpose_by_its_kept_image_and_size() {
        let h = Hash([1; 32]);
        let index = Index::new(HashMap::from([(h, meta(100, 0))]), 1 << 30);
        assert!(index.fits(h, Purpose::Avatar));
        assert!(index.fits(h, Purpose::Thumb));
        assert!(!index.fits(h, Purpose::Sticker));
        assert!(!index.fits(Hash([2; 32]), Purpose::Thumb));
    }

    /// Large files (`> MAX_PICTURE`) evict each other past 75% of the quota,
    /// leaving older small blobs in the reserved 25% untouched, while small
    /// blobs alone can still use the whole quota.
    #[test]
    fn large_files_evict_each_other_before_older_small_blobs() {
        let h = |n: u8| Hash([n; 32]);
        let mb = 1024 * 1024;
        let quota = 400 * mb as u64;
        // Old small images totaling 80 MiB (within reserved 25% = 100 MiB).
        let mut idx = Index::new(HashMap::new(), quota);
        for n in 1..=80u8 {
            idx.add(h(n), meta(mb as u32, u64::from(n)));
        }
        idx.add(h(201), meta(100 * mb as u32, 100));
        idx.add(h(202), meta(100 * mb as u32, 101));
        idx.add(h(203), meta(100 * mb as u32, 102));
        assert_eq!(
            evict(&mut idx, &HashSet::new()),
            [],
            "300 MiB large fits 75%"
        );
        idx.add(h(204), meta(100 * mb as u32, 103));
        assert_eq!(
            evict(&mut idx, &HashSet::new()),
            [h(201)],
            "oldest large file goes, older small images stay"
        );
        assert!(idx.get(h(1)).is_some());

        // Small blobs alone can use 100% of the quota.
        let small_quota = 400 * mb as u64;
        let mut small = Index::new(HashMap::new(), small_quota);
        for n in 1..=400u16 {
            let mut key = [0u8; 32];
            key[..2].copy_from_slice(&n.to_le_bytes());
            small.add(Hash(key), meta(mb as u32, u64::from(n)));
        }
        assert_eq!(evict(&mut small, &HashSet::new()), []);
    }
}
