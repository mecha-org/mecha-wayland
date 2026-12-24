//! Baked tiles: pixels the 2D core cannot produce, computed on the CPU with `shade` and kept
//! for reuse. Keyed by a hash of what decides the pixels; least recently used goes first once
//! over budget; everything goes when the atlas generation moves.

use std::collections::HashMap;

/// A hash of everything that decides a baked tile's pixels.
pub type BakeKey = u64;

struct Entry<T> {
    value: T,
    bytes: usize,
    used: u64,
    order: u64,
}

/// The cache, generic over what holds a tile's pixels (a BO on the device, bytes in tests).
pub struct Bakes<T> {
    map: HashMap<BakeKey, Entry<T>>,
    bytes: usize,
    budget: usize,
    generation: u64,
    tick: u64,
    order: u64,
}

impl<T> Bakes<T> {
    pub fn new(budget: usize) -> Self {
        Bakes {
            map: HashMap::new(),
            bytes: 0,
            budget,
            generation: 0,
            tick: 0,
            order: 0,
        }
    }
    /// Starts a frame drawn with atlas `generation`: a new generation drops every tile.
    pub fn begin(&mut self, generation: u64) {
        if generation != self.generation {
            self.map.clear();
            self.bytes = 0;
            self.generation = generation;
        }
        self.tick += 1;
    }
    /// The tile for `key`, marked used this frame.
    pub fn get(&mut self, key: BakeKey) -> Option<&T> {
        let tick = self.tick;
        self.map.get_mut(&key).map(|e| {
            e.used = tick;
            &e.value
        })
    }
    /// Stores `value` of `bytes` under `key`, first evicting least recently used tiles not used
    /// this frame until it fits the budget (a tile larger than the budget is still kept).
    pub fn insert(&mut self, key: BakeKey, bytes: usize, value: T) -> &T {
        if let Some(old) = self.map.remove(&key) {
            self.bytes -= old.bytes;
        }
        while self.bytes + bytes > self.budget {
            let victim = self
                .map
                .iter()
                .filter(|(_, e)| e.used != self.tick)
                .min_by_key(|(_, e)| (e.used, e.order))
                .map(|(k, _)| *k);
            let Some(k) = victim else { break };
            let e = self.map.remove(&k).unwrap();
            self.bytes -= e.bytes;
        }
        self.order += 1;
        self.bytes += bytes;
        let e = Entry {
            value,
            bytes,
            used: self.tick,
            order: self.order,
        };
        &self.map.entry(key).insert_entry(e).into_mut().value
    }
    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_drops_bakes() {
        let mut b = Bakes::new(1000);
        b.begin(1);
        b.insert(7, 10, "a");
        b.begin(1);
        assert_eq!(b.get(7), Some(&"a"));
        b.begin(2);
        assert_eq!(b.get(7), None);
        assert_eq!((b.len(), b.bytes()), (0, 0));
    }

    #[test]
    fn lru_evicts_oldest_over_budget() {
        let mut b = Bakes::new(30);
        b.begin(0);
        b.insert(1, 10, 1);
        b.insert(2, 10, 2);
        b.begin(0);
        b.insert(3, 10, 3);
        b.get(1); // 1 now used this frame; 2 is the least recent
        b.begin(0);
        b.get(3);
        b.insert(4, 10, 4); // over by 10: evict 2 (frame 0) before 1 (frame 1)
        assert_eq!(b.get(2), None);
        assert!(b.get(1).is_some() && b.get(3).is_some() && b.get(4).is_some());
        assert_eq!(b.bytes(), 30);
    }

    #[test]
    fn tiles_used_this_frame_are_never_evicted() {
        let mut b = Bakes::new(15);
        b.begin(0);
        b.insert(1, 10, 1);
        b.insert(2, 10, 2);
        assert!(b.get(1).is_some() && b.get(2).is_some());
        assert_eq!(b.bytes(), 20);
    }
}
