//! Composable generators for standard library collection operations and
//! bounded reference container models (`IchorVec`, `IchorMap`, `IchorSet`).

use std::collections::{BTreeMap, BTreeSet};

use crate::prng::TestRng;
use crate::strategy::{CandidateTree, Strategy, VecStrategy};

/// Bounded reference `Vec<T>` model representing core Ichor standard-library vector semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IchorVec<T> {
    data: Vec<T>,
}

impl<T> IchorVec<T> {
    pub fn new() -> Self {
        Self { data: Vec::new() }
    }

    pub fn from_vec(data: Vec<T>) -> Self {
        Self { data }
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn push(&mut self, value: T) {
        self.data.push(value);
    }

    pub fn pop(&mut self) -> Option<T> {
        self.data.pop()
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        self.data.get(index)
    }

    pub fn set(&mut self, index: usize, value: T) -> bool {
        if let Some(slot) = self.data.get_mut(index) {
            *slot = value;
            true
        } else {
            false
        }
    }

    pub fn reverse(&mut self) {
        self.data.reverse();
    }

    pub fn clear(&mut self) {
        self.data.clear();
    }

    pub fn append_clone(&self, other: &Self) -> Self
    where
        T: Clone,
    {
        let mut out = self.data.clone();
        out.extend_from_slice(&other.data);
        Self { data: out }
    }

    pub fn as_slice(&self) -> &[T] {
        &self.data
    }
}

impl<T> Default for IchorVec<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Bounded reference ordered map model (`IchorMap<K, V>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IchorMap<K: Ord, V> {
    inner: BTreeMap<K, V>,
}

impl<K: Ord, V> IchorMap<K, V> {
    pub fn new() -> Self {
        Self {
            inner: BTreeMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.inner.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    pub fn insert(&mut self, k: K, v: V) -> Option<V> {
        self.inner.insert(k, v)
    }

    pub fn get(&self, k: &K) -> Option<&V> {
        self.inner.get(k)
    }

    pub fn remove(&mut self, k: &K) -> Option<V> {
        self.inner.remove(k)
    }

    pub fn contains_key(&self, k: &K) -> bool {
        self.inner.contains_key(k)
    }

    pub fn clear(&mut self) {
        self.inner.clear();
    }
}

impl<K: Ord, V> Default for IchorMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

/// Bounded reference ordered set model (`IchorSet<T>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IchorSet<T: Ord> {
    inner: BTreeSet<T>,
}

impl<T: Ord> IchorSet<T> {
    pub fn new() -> Self {
        Self {
            inner: BTreeSet::new(),
        }
    }

    pub fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Self {
            inner: iter.into_iter().collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.inner.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    pub fn insert(&mut self, v: T) -> bool {
        self.inner.insert(v)
    }

    pub fn remove(&mut self, v: &T) -> bool {
        self.inner.remove(v)
    }

    pub fn contains(&self, v: &T) -> bool {
        self.inner.contains(v)
    }

    pub fn union(&self, other: &Self) -> Self
    where
        T: Clone,
    {
        Self {
            inner: self.inner.union(&other.inner).cloned().collect(),
        }
    }

    pub fn intersection(&self, other: &Self) -> Self
    where
        T: Clone,
    {
        Self {
            inner: self.inner.intersection(&other.inner).cloned().collect(),
        }
    }

    pub fn difference(&self, other: &Self) -> Self
    where
        T: Clone,
    {
        Self {
            inner: self.inner.difference(&other.inner).cloned().collect(),
        }
    }

    pub fn is_subset(&self, other: &Self) -> bool {
        self.inner.is_subset(&other.inner)
    }
}

impl<T: Ord> Default for IchorSet<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Operation on an `IchorVec<i64>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VecOp {
    Push(i64),
    Pop,
    Set { index: usize, value: i64 },
    Reverse,
    Clear,
}

fn shrink_vec_op(op: &VecOp) -> Vec<VecOp> {
    match op {
        VecOp::Push(0) => Vec::new(),
        VecOp::Push(v) => vec![VecOp::Push(0), VecOp::Push(*v / 2)],
        VecOp::Set { index: 0, value: 0 } => Vec::new(),
        VecOp::Set { index, value } => vec![VecOp::Set {
            index: *index / 2,
            value: *value / 2,
        }],
        _ => Vec::new(),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct VecOpStrategy;

impl Strategy for VecOpStrategy {
    type Value = VecOp;
    type Tree = CandidateTree<VecOp>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let op = match rng.gen_inclusive_usize(0, 7) {
            0..=3 => VecOp::Push(rng.gen_inclusive_i64(-100, 100)),
            4 => VecOp::Pop,
            5 => VecOp::Set {
                index: rng.gen_inclusive_usize(0, 16),
                value: rng.gen_inclusive_i64(-100, 100),
            },
            6 => VecOp::Reverse,
            _ => VecOp::Clear,
        };
        CandidateTree::new(op, shrink_vec_op)
    }
}

/// Strategy generating bounded sequences of [`VecOp`]s.
pub fn vec_ops_strategy(max_ops: usize) -> VecStrategy<VecOpStrategy> {
    VecStrategy::new(VecOpStrategy, 0, max_ops)
}

/// Operation on an `IchorMap<i64, i64>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MapOp {
    Insert { key: i64, value: i64 },
    Remove { key: i64 },
    Clear,
}

fn shrink_map_op(op: &MapOp) -> Vec<MapOp> {
    match op {
        MapOp::Insert { key: 0, value: 0 } => Vec::new(),
        MapOp::Insert { key, value } => vec![MapOp::Insert {
            key: *key / 2,
            value: *value / 2,
        }],
        MapOp::Remove { key: 0 } => Vec::new(),
        MapOp::Remove { key } => vec![MapOp::Remove { key: *key / 2 }],
        MapOp::Clear => Vec::new(),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MapOpStrategy;

impl Strategy for MapOpStrategy {
    type Value = MapOp;
    type Tree = CandidateTree<MapOp>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        // Small key domain (0..=15) encourages collisions, overwrites, and removals.
        let op = match rng.gen_inclusive_usize(0, 6) {
            0..=3 => MapOp::Insert {
                key: rng.gen_inclusive_i64(0, 15),
                value: rng.gen_inclusive_i64(-500, 500),
            },
            4..=5 => MapOp::Remove {
                key: rng.gen_inclusive_i64(0, 15),
            },
            _ => MapOp::Clear,
        };
        CandidateTree::new(op, shrink_map_op)
    }
}

/// Strategy generating bounded sequences of [`MapOp`]s.
pub fn map_ops_strategy(max_ops: usize) -> VecStrategy<MapOpStrategy> {
    VecStrategy::new(MapOpStrategy, 0, max_ops)
}

/// Operation on an `IchorSet<i64>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetOp {
    Insert(i64),
    Remove(i64),
}

fn shrink_set_op(op: &SetOp) -> Vec<SetOp> {
    match op {
        SetOp::Insert(0) | SetOp::Remove(0) => Vec::new(),
        SetOp::Insert(v) => vec![SetOp::Insert(*v / 2)],
        SetOp::Remove(v) => vec![SetOp::Remove(*v / 2)],
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SetOpStrategy;

impl Strategy for SetOpStrategy {
    type Value = SetOp;
    type Tree = CandidateTree<SetOp>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let op = if rng.next_ratio(2, 3) {
            SetOp::Insert(rng.gen_inclusive_i64(0, 20))
        } else {
            SetOp::Remove(rng.gen_inclusive_i64(0, 20))
        };
        CandidateTree::new(op, shrink_set_op)
    }
}

/// Strategy generating bounded sequences of [`SetOp`]s.
pub fn set_ops_strategy(max_ops: usize) -> VecStrategy<SetOpStrategy> {
    VecStrategy::new(SetOpStrategy, 0, max_ops)
}
