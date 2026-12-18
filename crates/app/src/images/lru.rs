// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A least-recently-used map bounded by a byte budget rather than a count:
//! one manga page can weigh as much as fifty covers.

use std::{
    collections::{BTreeMap, HashMap},
    hash::Hash,
};

/// Where the order starts: uses count up from here, cold entries down,
/// and neither runs out.
const MIDDLE: u64 = 1 << 63;

struct Slot<V> {
    value: V,
    bytes: usize,
    tick: u64,
}

/// Keeps the most recently used entries whose sizes add up to at most the
/// budget.
pub struct ByteLru<K, V> {
    budget: usize,
    used: usize,
    /// The next use's place in the order: counts up from the middle.
    tick: u64,
    /// The next cold entry's place: counts down from the middle, so it
    /// goes before every other.
    cold: u64,
    slots: HashMap<K, Slot<V>>,
    order: BTreeMap<u64, K>,
}

impl<K: Hash + Eq + Clone, V> ByteLru<K, V> {
    /// An empty map that holds at most `budget` bytes.
    #[must_use]
    pub fn new(budget: usize) -> Self {
        Self {
            budget,
            used: 0,
            tick: MIDDLE,
            cold: MIDDLE,
            slots: HashMap::new(),
            order: BTreeMap::new(),
        }
    }

    /// The byte budget.
    #[must_use]
    pub fn budget(&self) -> usize {
        self.budget
    }

    /// Bytes held now; never more than the budget.
    #[must_use]
    pub fn used(&self) -> usize {
        self.used
    }

    /// Number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether the map is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Whether `key` is held, without counting as a use.
    #[must_use]
    pub fn contains(&self, key: &K) -> bool {
        self.slots.contains_key(key)
    }

    /// The value for `key`, which becomes the most recently used.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        self.tick += 1;
        let tick = self.tick;
        let slot = self.slots.get_mut(key)?;
        self.order.remove(&slot.tick);
        slot.tick = tick;
        self.order.insert(tick, key.clone());
        Some(&slot.value)
    }

    /// Adds or replaces `key`, then evicts the least recently used entries
    /// until the budget holds. Returns every value that left the map, so the
    /// caller can release what they hold (GPUI atlas sprites, for images). A
    /// value larger than the whole budget is not kept and comes straight
    /// back.
    pub fn insert(&mut self, key: K, value: V, bytes: usize) -> Vec<V> {
        self.put(key, value, bytes, false)
    }

    /// [`ByteLru::insert`], but `key` becomes the least recently used, to
    /// be evicted before every other entry: for a value kept in case it is
    /// wanted, not because it was. A later [`ByteLru::get`] makes it the
    /// most recently used like any other.
    pub fn insert_cold(&mut self, key: K, value: V, bytes: usize) -> Vec<V> {
        self.put(key, value, bytes, true)
    }

    fn put(&mut self, key: K, value: V, bytes: usize, cold: bool) -> Vec<V> {
        let mut out = Vec::new();
        if let Some(old) = self.remove(&key) {
            out.push(old);
        }
        if bytes > self.budget {
            out.push(value);
            return out;
        }
        while self.used + bytes > self.budget {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            if let Some(slot) = self.slots.remove(&oldest) {
                self.used -= slot.bytes;
                out.push(slot.value);
            }
        }
        let tick = if cold {
            self.cold -= 1;
            self.cold
        } else {
            self.tick += 1;
            self.tick
        };
        self.order.insert(tick, key.clone());
        self.slots.insert(key, Slot { value, bytes, tick });
        self.used += bytes;
        out
    }

    /// Removes `key` and returns its value.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        let slot = self.slots.remove(key)?;
        self.order.remove(&slot.tick);
        self.used -= slot.bytes;
        Some(slot.value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_byte_budget_is_never_exceeded() {
        let mut lru = ByteLru::new(100);
        let mut evicted = Vec::new();
        for i in 0..50u32 {
            evicted.extend(lru.insert(i, i, 7 + (i as usize % 5) * 6));
            assert!(lru.used() <= lru.budget(), "over budget after {i}");
        }
        let sizes: usize = (0..50).map(|i| 7 + (i % 5) * 6).sum();
        assert_ne!(evicted.len(), 0);
        assert_eq!(
            lru.used(),
            sizes
                - evicted
                    .iter()
                    .map(|i| 7 + (*i as usize % 5) * 6)
                    .sum::<usize>()
        );
    }

    #[test]
    fn the_least_recently_used_entry_goes_first() {
        let mut lru = ByteLru::new(30);
        lru.insert("a", 1, 10);
        lru.insert("b", 2, 10);
        lru.insert("c", 3, 10);
        assert_eq!(lru.get(&"a"), Some(&1));
        assert_eq!(lru.insert("d", 4, 10), [2], "b was the least recently used");
        assert!(lru.contains(&"a") && lru.contains(&"c") && lru.contains(&"d"));
    }

    #[test]
    fn a_cold_entry_goes_before_every_other() {
        let mut lru = ByteLru::new(40);
        lru.insert("seen-1", 1, 10);
        lru.insert("seen-2", 2, 10);
        lru.insert_cold("near", 3, 10);
        lru.insert_cold("far", 4, 10);
        // The latest cold one is the coldest, then the earlier one, and
        // only then what was used.
        assert_eq!(lru.insert("new-1", 5, 10), [4]);
        assert_eq!(lru.insert("new-2", 6, 10), [3]);
        assert_eq!(lru.insert("new-3", 7, 10), [1]);

        // Used once, a cold entry is like any other.
        let mut lru = ByteLru::new(20);
        lru.insert("seen", 1, 10);
        lru.insert_cold("wanted", 2, 10);
        assert_eq!(lru.get(&"wanted"), Some(&2));
        assert_eq!(lru.insert("new", 3, 10), [1]);
    }

    #[test]
    fn an_entry_larger_than_the_budget_is_not_kept() {
        let mut lru = ByteLru::new(10);
        lru.insert("small", 1, 5);
        assert_eq!(lru.insert("huge", 2, 11), [2]);
        assert!(
            lru.contains(&"small"),
            "a huge entry must not flush the cache"
        );
        assert_eq!(lru.used(), 5);
    }

    #[test]
    fn replacing_a_key_returns_the_old_value_and_reweighs() {
        let mut lru = ByteLru::new(10);
        lru.insert("a", 1, 4);
        assert_eq!(lru.insert("a", 2, 6), [1]);
        assert_eq!(lru.used(), 6);
        assert_eq!(lru.len(), 1);
        assert_eq!(lru.remove(&"a"), Some(2));
        assert!(lru.is_empty());
        assert_eq!(lru.used(), 0);
    }
}
