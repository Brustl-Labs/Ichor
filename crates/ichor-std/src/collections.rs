//! Bounded, memory-safe core collections (`IchorVec`, `IchorRingBuf`, `IchorMap`).

use core::fmt;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hash, Hasher};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionError {
    CapacityExceeded,
    IndexOutOfBounds,
    Empty,
}

impl fmt::Display for CollectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CapacityExceeded => write!(f, "collection capacity limit exceeded"),
            Self::IndexOutOfBounds => write!(f, "collection index out of bounds"),
            Self::Empty => write!(f, "collection is empty"),
        }
    }
}

/// Bounded dynamic array with checked indexing and explicit maximum capacity.
#[derive(Debug, Clone)]
pub struct IchorVec<T> {
    data: Vec<T>,
    max_capacity: usize,
}

impl<T> IchorVec<T> {
    pub fn with_max_capacity(max_capacity: usize) -> Self {
        Self {
            data: Vec::new(),
            max_capacity,
        }
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn max_capacity(&self) -> usize {
        self.max_capacity
    }

    pub fn push(&mut self, value: T) -> Result<(), CollectionError> {
        if self.data.len() >= self.max_capacity {
            return Err(CollectionError::CapacityExceeded);
        }
        self.data.push(value);
        Ok(())
    }

    pub fn pop(&mut self) -> Option<T> {
        self.data.pop()
    }

    pub fn get(&self, idx: usize) -> Option<&T> {
        self.data.get(idx)
    }

    pub fn set(&mut self, idx: usize, value: T) -> Result<(), CollectionError> {
        let slot = self.data.get_mut(idx).ok_or(CollectionError::IndexOutOfBounds)?;
        *slot = value;
        Ok(())
    }

    pub fn insert(&mut self, idx: usize, value: T) -> Result<(), CollectionError> {
        if self.data.len() >= self.max_capacity {
            return Err(CollectionError::CapacityExceeded);
        }
        if idx > self.data.len() {
            return Err(CollectionError::IndexOutOfBounds);
        }
        self.data.insert(idx, value);
        Ok(())
    }

    pub fn remove(&mut self, idx: usize) -> Result<T, CollectionError> {
        if idx >= self.data.len() {
            return Err(CollectionError::IndexOutOfBounds);
        }
        Ok(self.data.remove(idx))
    }

    pub fn swap_remove(&mut self, idx: usize) -> Result<T, CollectionError> {
        if idx >= self.data.len() {
            return Err(CollectionError::IndexOutOfBounds);
        }
        Ok(self.data.swap_remove(idx))
    }

    pub fn truncate(&mut self, new_len: usize) {
        self.data.truncate(new_len);
    }

    pub fn clear(&mut self) {
        self.data.clear();
    }

    pub fn as_slice(&self) -> &[T] {
        &self.data
    }
}

/// Bounded circular ring buffer supporting O(1) push/pop at both ends.
#[derive(Debug, Clone)]
pub struct IchorRingBuf<T> {
    slots: Vec<Option<T>>,
    head: usize,
    len: usize,
}

impl<T> IchorRingBuf<T> {
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        let mut slots = Vec::with_capacity(cap);
        for _ in 0..cap {
            slots.push(None);
        }
        Self {
            slots,
            head: 0,
            len: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn push_back(&mut self, value: T) -> Result<(), CollectionError> {
        if self.len >= self.slots.len() {
            return Err(CollectionError::CapacityExceeded);
        }
        let tail = (self.head + self.len) % self.slots.len();
        self.slots[tail] = Some(value);
        self.len += 1;
        Ok(())
    }

    pub fn push_front(&mut self, value: T) -> Result<(), CollectionError> {
        if self.len >= self.slots.len() {
            return Err(CollectionError::CapacityExceeded);
        }
        self.head = (self.head + self.slots.len() - 1) % self.slots.len();
        self.slots[self.head] = Some(value);
        self.len += 1;
        Ok(())
    }

    pub fn pop_front(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        let val = self.slots[self.head].take();
        self.head = (self.head + 1) % self.slots.len();
        self.len -= 1;
        val
    }

    pub fn pop_back(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        let tail = (self.head + self.len - 1) % self.slots.len();
        let val = self.slots[tail].take();
        self.len -= 1;
        val
    }

    pub fn get(&self, idx: usize) -> Option<&T> {
        if idx >= self.len {
            return None;
        }
        let pos = (self.head + idx) % self.slots.len();
        self.slots[pos].as_ref()
    }

    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            *slot = None;
        }
        self.head = 0;
        self.len = 0;
    }
}

#[derive(Debug, Clone)]
enum Bucket<K, V> {
    Empty,
    Tombstone,
    Occupied(K, V),
}

/// Bounded open-addressing hash map with linear probing and tombstones.
#[derive(Debug, Clone)]
pub struct IchorMap<K, V> {
    buckets: Vec<Bucket<K, V>>,
    len: usize,
    tombstones: usize,
    max_entries: usize,
    hash_builder: RandomState,
}

impl<K: Eq + Hash, V> IchorMap<K, V> {
    pub fn with_max_entries(max_entries: usize) -> Self {
        let cap = (max_entries.min(64)).max(8).next_power_of_two();
        let mut buckets = Vec::with_capacity(cap);
        for _ in 0..cap {
            buckets.push(Bucket::Empty);
        }
        Self {
            buckets,
            len: 0,
            tombstones: 0,
            max_entries,
            hash_builder: RandomState::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn hash_key(&self, key: &K) -> usize {
        let mut hasher = self.hash_builder.build_hasher();
        key.hash(&mut hasher);
        hasher.finish() as usize
    }

    fn maybe_rehash(&mut self) {
        let used = self.len + self.tombstones;
        if used * 10 < self.buckets.len() * 7 {
            return;
        }
        let desired = if self.len * 2 >= self.buckets.len() {
            (self.buckets.len() * 2).min((self.max_entries.saturating_mul(2)).max(8).next_power_of_two())
        } else {
            self.buckets.len()
        };
        let mut new_buckets = Vec::with_capacity(desired);
        for _ in 0..desired {
            new_buckets.push(Bucket::Empty);
        }
        let old = std::mem::replace(&mut self.buckets, new_buckets);
        self.tombstones = 0;
        let mask = self.buckets.len() - 1;
        for bucket in old {
            if let Bucket::Occupied(k, v) = bucket {
                let mut idx = self.hash_key(&k) & mask;
                loop {
                    if matches!(self.buckets[idx], Bucket::Empty) {
                        self.buckets[idx] = Bucket::Occupied(k, v);
                        break;
                    }
                    idx = (idx + 1) & mask;
                }
            }
        }
    }

    pub fn insert(&mut self, key: K, value: V) -> Result<Option<V>, CollectionError> {
        self.maybe_rehash();
        let mask = self.buckets.len() - 1;
        let mut idx = self.hash_key(&key) & mask;
        let mut first_tombstone: Option<usize> = None;

        for _ in 0..self.buckets.len() {
            match &mut self.buckets[idx] {
                Bucket::Occupied(k, v) if k == &key => {
                    let prev = std::mem::replace(v, value);
                    return Ok(Some(prev));
                }
                Bucket::Tombstone => {
                    if first_tombstone.is_none() {
                        first_tombstone = Some(idx);
                    }
                }
                Bucket::Empty => {
                    if self.len >= self.max_entries {
                        return Err(CollectionError::CapacityExceeded);
                    }
                    let target = first_tombstone.unwrap_or(idx);
                    if matches!(self.buckets[target], Bucket::Tombstone) {
                        self.tombstones -= 1;
                    }
                    self.buckets[target] = Bucket::Occupied(key, value);
                    self.len += 1;
                    return Ok(None);
                }
                Bucket::Occupied(_, _) => {}
            }
            idx = (idx + 1) & mask;
        }

        if let Some(target) = first_tombstone {
            if self.len >= self.max_entries {
                return Err(CollectionError::CapacityExceeded);
            }
            self.tombstones -= 1;
            self.buckets[target] = Bucket::Occupied(key, value);
            self.len += 1;
            return Ok(None);
        }

        Err(CollectionError::CapacityExceeded)
    }

    pub fn get(&self, key: &K) -> Option<&V> {
        let mask = self.buckets.len() - 1;
        let mut idx = self.hash_key(key) & mask;
        for _ in 0..self.buckets.len() {
            match &self.buckets[idx] {
                Bucket::Empty => return None,
                Bucket::Occupied(k, v) if k == key => return Some(v),
                _ => idx = (idx + 1) & mask,
            }
        }
        None
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.get(key).is_some()
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        let mask = self.buckets.len() - 1;
        let mut idx = self.hash_key(key) & mask;
        for _ in 0..self.buckets.len() {
            match &self.buckets[idx] {
                Bucket::Empty => return None,
                Bucket::Occupied(k, _) if k == key => {
                    let old = std::mem::replace(&mut self.buckets[idx], Bucket::Tombstone);
                    self.len -= 1;
                    self.tombstones += 1;
                    if let Bucket::Occupied(_, v) = old {
                        return Some(v);
                    }
                    return None;
                }
                _ => idx = (idx + 1) & mask,
            }
        }
        None
    }

    pub fn clear(&mut self) {
        for b in &mut self.buckets {
            *b = Bucket::Empty;
        }
        self.len = 0;
        self.tombstones = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vec_enforces_bounds() {
        let mut v = IchorVec::with_max_capacity(2);
        assert_eq!(v.push(10), Ok(()));
        assert_eq!(v.push(20), Ok(()));
        assert_eq!(v.push(30), Err(CollectionError::CapacityExceeded));
        assert_eq!(v.remove(0), Ok(10));
        assert_eq!(v.pop(), Some(20));
        assert_eq!(v.pop(), None);
    }

    #[test]
    fn ringbuf_wraps_correctly() {
        let mut rb = IchorRingBuf::with_capacity(3);
        rb.push_back(1).unwrap();
        rb.push_back(2).unwrap();
        rb.push_front(0).unwrap();
        assert_eq!(rb.push_back(3), Err(CollectionError::CapacityExceeded));
        assert_eq!(rb.pop_front(), Some(0));
        assert_eq!(rb.pop_back(), Some(2));
        assert_eq!(rb.get(0), Some(&1));
    }

    #[test]
    fn map_handles_insert_remove_and_rehash() {
        let mut map = IchorMap::with_max_entries(32);
        for i in 0..20i64 {
            assert_eq!(map.insert(i, i * 10), Ok(None));
        }
        for i in 0..10i64 {
            assert_eq!(map.remove(&i), Some(i * 10));
        }
        for i in 10..20i64 {
            assert_eq!(map.get(&i), Some(&(i * 10)));
        }
        assert_eq!(map.len(), 10);
    }

    #[test]
    fn map_uses_randomized_hasher_per_instance() {
        let map_a: IchorMap<i64, i64> = IchorMap::with_max_entries(16);
        let map_b: IchorMap<i64, i64> = IchorMap::with_max_entries(16);
        let mut any_diff = false;
        for k in 0..8i64 {
            if map_a.hash_key(&k) != map_b.hash_key(&k) {
                any_diff = true;
                break;
            }
        }
        assert!(any_diff, "separate IchorMap instances should use distinct randomized hash states");
    }
}
