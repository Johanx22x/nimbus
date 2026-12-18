// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A least-recently-used cache of decoded pages, bounded by bytes.

use std::collections::HashMap;
use std::sync::Arc;

use crate::DecodedPage;

/// Decoded pages by index, evicting the least recently used once the
/// pixel bytes would pass the budget.
///
/// A reader keeps a few dozen pages at most, so eviction scans the entries
/// instead of keeping a linked list.
#[derive(Debug)]
pub struct PageCache {
    budget: usize,
    used: usize,
    clock: u64,
    entries: HashMap<usize, (Arc<DecodedPage>, u64)>,
}

impl PageCache {
    /// A cache that holds at most `budget` bytes of pixels.
    #[must_use]
    pub fn new(budget: usize) -> Self {
        Self {
            budget,
            used: 0,
            clock: 0,
            entries: HashMap::new(),
        }
    }

    /// Returns page `index` and marks it as recently used.
    pub fn get(&mut self, index: usize) -> Option<Arc<DecodedPage>> {
        self.clock += 1;
        let clock = self.clock;
        self.entries.get_mut(&index).map(|(page, used)| {
            *used = clock;
            Arc::clone(page)
        })
    }

    /// Whether page `index` is cached, without marking it as used.
    #[must_use]
    pub fn contains(&self, index: usize) -> bool {
        self.entries.contains_key(&index)
    }

    /// Stores page `index`, evicting older pages to stay in budget. A page
    /// larger than the whole budget is not stored.
    pub fn insert(&mut self, index: usize, page: Arc<DecodedPage>) {
        let size = page.byte_size();
        if size > self.budget {
            return;
        }
        self.remove(index);
        while self.used + size > self.budget {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(&i, _)| i)
            else {
                break;
            };
            self.remove(oldest);
        }
        self.clock += 1;
        self.used += size;
        self.entries.insert(index, (page, self.clock));
    }

    /// Drops page `index` if it is cached.
    pub fn remove(&mut self, index: usize) {
        if let Some((page, _)) = self.entries.remove(&index) {
            self.used -= page.byte_size();
        }
    }

    /// Drops every page.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.used = 0;
    }

    /// Bytes of pixels held now.
    #[must_use]
    pub fn used_bytes(&self) -> usize {
        self.used
    }

    /// The byte budget.
    #[must_use]
    pub fn budget(&self) -> usize {
        self.budget
    }

    /// Number of pages held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no page is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn page(bytes: usize) -> Arc<DecodedPage> {
        Arc::new(DecodedPage {
            width: 1,
            height: 1,
            source_width: 1,
            source_height: 1,
            rgba: vec![0; bytes],
        })
    }

    #[test]
    fn evicts_least_recently_used() {
        let mut cache = PageCache::new(300);
        cache.insert(0, page(100));
        cache.insert(1, page(100));
        cache.insert(2, page(100));
        assert!(cache.get(0).is_some());
        cache.insert(3, page(100));
        assert!(cache.contains(0));
        assert!(!cache.contains(1));
        assert_eq!(cache.used_bytes(), 300);
    }

    #[test]
    fn oversized_pages_are_not_stored() {
        let mut cache = PageCache::new(10);
        cache.insert(0, page(11));
        assert!(cache.is_empty());
        assert_eq!(cache.used_bytes(), 0);
    }

    #[test]
    fn reinserting_replaces_the_old_size() {
        let mut cache = PageCache::new(1000);
        cache.insert(0, page(400));
        cache.insert(0, page(100));
        assert_eq!(cache.used_bytes(), 100);
        assert_eq!(cache.len(), 1);
    }

    proptest! {
        #[test]
        fn never_exceeds_the_budget(
            ops in prop::collection::vec((0usize..20, 0usize..400, any::<bool>()), 1..200)
        ) {
            let mut cache = PageCache::new(1000);
            for (index, size, read) in ops {
                if read {
                    cache.get(index);
                } else {
                    cache.insert(index, page(size));
                }
                prop_assert!(cache.used_bytes() <= cache.budget());
                let sum: usize = (0..20)
                    .filter_map(|i| cache.entries.get(&i).map(|(p, _)| p.byte_size()))
                    .sum();
                prop_assert_eq!(sum, cache.used_bytes());
            }
        }
    }
}
