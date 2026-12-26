//! Composable operation generators and shrinking strategies for Ichor standard
//! library containers (`ichor-std` and compiled `std/collections/*.ichor`).
//!
//! All tests execute against real `ichor-std` types or compiled `.ichor`
//! standard library modules — no local wrapper containers are defined here.

use crate::prng::TestRng;
use crate::strategy::{CandidateTree, Strategy, VecStrategy};

/// Operation on a dynamic vector (`ichor_std::collections::IchorVec` or `std/collections/vec.ichor`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VecOp {
    Push(i64),
    Pop,
    Get { index: usize },
    Set { index: usize, value: i64 },
    SwapRemove { index: usize },
    Truncate { new_len: usize },
    Clear,
}

fn shrink_vec_op(op: &VecOp) -> Vec<VecOp> {
    match op {
        VecOp::Push(0) => Vec::new(),
        VecOp::Push(v) => vec![VecOp::Push(0), VecOp::Push(*v / 2)],
        VecOp::Get { index: 0 } => Vec::new(),
        VecOp::Get { index } => vec![VecOp::Get { index: *index / 2 }],
        VecOp::Set { index: 0, value: 0 } => Vec::new(),
        VecOp::Set { index, value } => vec![VecOp::Set {
            index: *index / 2,
            value: *value / 2,
        }],
        VecOp::SwapRemove { index: 0 } => Vec::new(),
        VecOp::SwapRemove { index } => vec![VecOp::SwapRemove { index: *index / 2 }],
        VecOp::Truncate { new_len: 0 } => Vec::new(),
        VecOp::Truncate { new_len } => vec![VecOp::Truncate {
            new_len: *new_len / 2,
        }],
        VecOp::Pop | VecOp::Clear => Vec::new(),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct VecOpStrategy;

impl Strategy for VecOpStrategy {
    type Value = VecOp;
    type Tree = CandidateTree<VecOp>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let op = match rng.gen_inclusive_usize(0, 9) {
            0..=3 => VecOp::Push(rng.gen_inclusive_i64(-100, 100)),
            4 => VecOp::Pop,
            5 => VecOp::Get {
                index: rng.gen_inclusive_usize(0, 16),
            },
            6 => VecOp::Set {
                index: rng.gen_inclusive_usize(0, 16),
                value: rng.gen_inclusive_i64(-100, 100),
            },
            7 => VecOp::SwapRemove {
                index: rng.gen_inclusive_usize(0, 16),
            },
            8 => VecOp::Truncate {
                new_len: rng.gen_inclusive_usize(0, 16),
            },
            _ => VecOp::Clear,
        };
        CandidateTree::new(op, shrink_vec_op)
    }
}

/// Strategy generating bounded sequences of [`VecOp`]s.
pub fn vec_ops_strategy(max_ops: usize) -> VecStrategy<VecOpStrategy> {
    VecStrategy::new(VecOpStrategy, 0, max_ops)
}

/// Operation on a bounded circular ring buffer (`ichor_std::collections::IchorRingBuf`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RingBufOp {
    PushBack(i64),
    PushFront(i64),
    PopFront,
    PopBack,
    Get { index: usize },
    Clear,
}

fn shrink_ringbuf_op(op: &RingBufOp) -> Vec<RingBufOp> {
    match op {
        RingBufOp::PushBack(0) | RingBufOp::PushFront(0) => Vec::new(),
        RingBufOp::PushBack(v) => vec![RingBufOp::PushBack(0), RingBufOp::PushBack(*v / 2)],
        RingBufOp::PushFront(v) => vec![RingBufOp::PushFront(0), RingBufOp::PushFront(*v / 2)],
        RingBufOp::Get { index: 0 } => Vec::new(),
        RingBufOp::Get { index } => vec![RingBufOp::Get { index: *index / 2 }],
        RingBufOp::PopFront | RingBufOp::PopBack | RingBufOp::Clear => Vec::new(),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RingBufOpStrategy;

impl Strategy for RingBufOpStrategy {
    type Value = RingBufOp;
    type Tree = CandidateTree<RingBufOp>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let op = match rng.gen_inclusive_usize(0, 7) {
            0..=1 => RingBufOp::PushBack(rng.gen_inclusive_i64(-100, 100)),
            2..=3 => RingBufOp::PushFront(rng.gen_inclusive_i64(-100, 100)),
            4 => RingBufOp::PopFront,
            5 => RingBufOp::PopBack,
            6 => RingBufOp::Get {
                index: rng.gen_inclusive_usize(0, 16),
            },
            _ => RingBufOp::Clear,
        };
        CandidateTree::new(op, shrink_ringbuf_op)
    }
}

/// Strategy generating bounded sequences of [`RingBufOp`]s.
pub fn ringbuf_ops_strategy(max_ops: usize) -> VecStrategy<RingBufOpStrategy> {
    VecStrategy::new(RingBufOpStrategy, 0, max_ops)
}

/// Operation on a key-value map (`ichor_std::collections::IchorMap`,
/// `std/collections/hash_map.ichor`, or `std/collections/btree_map.ichor`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MapOp {
    Insert { key: i64, value: i64 },
    Remove { key: i64 },
    Get { key: i64 },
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
        MapOp::Get { key: 0 } => Vec::new(),
        MapOp::Get { key } => vec![MapOp::Get { key: *key / 2 }],
        MapOp::Clear => Vec::new(),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MapOpStrategy;

impl Strategy for MapOpStrategy {
    type Value = MapOp;
    type Tree = CandidateTree<MapOp>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        // Small key domain (0..=24) encourages collisions, overwrites, splits, merges, and removals.
        let op = match rng.gen_inclusive_usize(0, 8) {
            0..=3 => MapOp::Insert {
                key: rng.gen_inclusive_i64(0, 24),
                value: rng.gen_inclusive_i64(-500, 500),
            },
            4..=5 => MapOp::Remove {
                key: rng.gen_inclusive_i64(0, 24),
            },
            6..=7 => MapOp::Get {
                key: rng.gen_inclusive_i64(0, 24),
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

/// Operation on a generational `SlotMap` (`std/collections/slot_map.ichor`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotMapOp {
    Insert { value: i64 },
    /// Operates on the `handle_idx`-th previously returned `SlotKey` (including stale keys).
    Get { handle_idx: usize },
    Set { handle_idx: usize, value: i64 },
    Remove { handle_idx: usize },
    Clear,
}

fn shrink_slotmap_op(op: &SlotMapOp) -> Vec<SlotMapOp> {
    match op {
        SlotMapOp::Insert { value: 0 } => Vec::new(),
        SlotMapOp::Insert { value } => vec![
            SlotMapOp::Insert { value: 0 },
            SlotMapOp::Insert { value: *value / 2 },
        ],
        SlotMapOp::Get { handle_idx: 0 } => Vec::new(),
        SlotMapOp::Get { handle_idx } => vec![SlotMapOp::Get {
            handle_idx: *handle_idx / 2,
        }],
        SlotMapOp::Set {
            handle_idx: 0,
            value: 0,
        } => Vec::new(),
        SlotMapOp::Set { handle_idx, value } => vec![SlotMapOp::Set {
            handle_idx: *handle_idx / 2,
            value: *value / 2,
        }],
        SlotMapOp::Remove { handle_idx: 0 } => Vec::new(),
        SlotMapOp::Remove { handle_idx } => vec![SlotMapOp::Remove {
            handle_idx: *handle_idx / 2,
        }],
        SlotMapOp::Clear => Vec::new(),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SlotMapOpStrategy;

impl Strategy for SlotMapOpStrategy {
    type Value = SlotMapOp;
    type Tree = CandidateTree<SlotMapOp>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let op = match rng.gen_inclusive_usize(0, 8) {
            0..=3 => SlotMapOp::Insert {
                value: rng.gen_inclusive_i64(-200, 200),
            },
            4..=5 => SlotMapOp::Get {
                handle_idx: rng.gen_inclusive_usize(0, 16),
            },
            6 => SlotMapOp::Set {
                handle_idx: rng.gen_inclusive_usize(0, 16),
                value: rng.gen_inclusive_i64(-200, 200),
            },
            7 => SlotMapOp::Remove {
                handle_idx: rng.gen_inclusive_usize(0, 16),
            },
            _ => SlotMapOp::Clear,
        };
        CandidateTree::new(op, shrink_slotmap_op)
    }
}

/// Strategy generating bounded sequences of [`SlotMapOp`]s.
pub fn slotmap_ops_strategy(max_ops: usize) -> VecStrategy<SlotMapOpStrategy> {
    VecStrategy::new(SlotMapOpStrategy, 0, max_ops)
}
