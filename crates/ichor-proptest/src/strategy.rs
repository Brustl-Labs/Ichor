//! Composable value-generation strategies with automatic shrinking (`ValueTree`).
//!
//! Inspired by Rust `proptest`, every `Strategy` produces a `ValueTree` that
//! encapsulates both the generated value and a stateful shrinking search space.

use std::fmt::Debug;

use crate::prng::TestRng;

/// A stateful shrinkable value produced by a [`Strategy`].
///
/// The runner calls `simplify()` while a property continues to fail, and calls
/// `complicate()` whenever a simplification step makes the property pass again.
pub trait ValueTree {
    type Value;

    fn current(&self) -> Self::Value;

    /// Attempt to move to a simpler value. Returns `false` if no simpler value exists.
    fn simplify(&mut self) -> bool;

    /// Backtrack after a `simplify()` step caused the property to pass.
    fn complicate(&mut self) -> bool;
}

/// A composable generator of shrinkable values.
pub trait Strategy {
    type Value: Debug;
    type Tree: ValueTree<Value = Self::Value>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree;

    fn prop_map<O: Debug, F: Fn(Self::Value) -> O>(self, f: F) -> Map<Self, F>
    where
        Self: Sized,
    {
        Map { source: self, f }
    }

    fn prop_flat_map<S2: Strategy, F: Fn(Self::Value) -> S2>(self, f: F) -> FlatMap<Self, F>
    where
        Self: Sized,
    {
        FlatMap { source: self, f }
    }
}

/// Constant value strategy (no shrinking).
#[derive(Debug, Clone)]
pub struct Just<T>(pub T);

#[derive(Debug, Clone)]
pub struct JustTree<T>(T);

impl<T: Clone> ValueTree for JustTree<T> {
    type Value = T;
    fn current(&self) -> T {
        self.0.clone()
    }
    fn simplify(&mut self) -> bool {
        false
    }
    fn complicate(&mut self) -> bool {
        false
    }
}

impl<T: Debug + Clone> Strategy for Just<T> {
    type Value = T;
    type Tree = JustTree<T>;

    fn new_tree(&self, _rng: &mut TestRng) -> Self::Tree {
        JustTree(self.0.clone())
    }
}

/// Boolean strategy shrinking `true` -> `false`.
#[derive(Debug, Clone, Copy)]
pub struct BoolStrategy;

#[derive(Debug, Clone)]
pub struct BoolTree {
    current: bool,
    can_complicate: bool,
}

impl ValueTree for BoolTree {
    type Value = bool;

    fn current(&self) -> bool {
        self.current
    }

    fn simplify(&mut self) -> bool {
        if self.current {
            self.current = false;
            self.can_complicate = true;
            true
        } else {
            self.can_complicate = false;
            false
        }
    }

    fn complicate(&mut self) -> bool {
        if self.can_complicate {
            self.current = true;
            self.can_complicate = false;
            true
        } else {
            false
        }
    }
}

impl Strategy for BoolStrategy {
    type Value = bool;
    type Tree = BoolTree;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        BoolTree {
            current: rng.next_bool(),
            can_complicate: false,
        }
    }
}

/// Binary-search shrinking for `i64` toward a target (`0` if inside `[low, high]`, else `low`).
#[derive(Debug, Clone, Copy)]
pub struct I64Range {
    pub low: i64,
    pub high: i64,
}

impl I64Range {
    pub fn new(low: i64, high: i64) -> Self {
        assert!(low <= high);
        Self { low, high }
    }
}

#[derive(Debug, Clone)]
pub struct I64Tree {
    target: i64,
    lo: i64,
    hi: i64,
    curr: i64,
    prev_hi: Option<i64>,
}

impl I64Tree {
    pub fn new(value: i64, target: i64) -> Self {
        Self {
            target,
            lo: target,
            hi: value,
            curr: value,
            prev_hi: None,
        }
    }
}

impl ValueTree for I64Tree {
    type Value = i64;

    fn current(&self) -> i64 {
        self.curr
    }

    fn simplify(&mut self) -> bool {
        if self.curr == self.target {
            return false;
        }
        self.prev_hi = Some(self.curr);
        // Move halfway toward `lo` (which starts at `target`).
        let diff = (self.curr as i128) - (self.lo as i128);
        let step = if diff.abs() == 1 { diff } else { diff / 2 };
        let next = ((self.curr as i128) - step) as i64;
        if next == self.curr {
            return false;
        }
        self.hi = self.curr;
        self.curr = next;
        true
    }

    fn complicate(&mut self) -> bool {
        let Some(prev) = self.prev_hi.take() else {
            return false;
        };
        self.lo = self.curr;
        let diff = (prev as i128) - (self.lo as i128);
        if diff.abs() <= 1 {
            if self.curr == prev {
                return false;
            }
            self.curr = prev;
            return true;
        }
        let next = ((self.lo as i128) + diff / 2) as i64;
        if next == self.curr {
            self.curr = prev;
        } else {
            self.curr = next;
            self.prev_hi = Some(prev);
        }
        true
    }
}

impl Strategy for I64Range {
    type Value = i64;
    type Tree = I64Tree;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let value = rng.gen_inclusive_i64(self.low, self.high);
        let target = if self.low <= 0 && 0 <= self.high {
            0
        } else {
            self.low
        };
        I64Tree::new(value, target)
    }
}

/// Binary-search shrinking for `usize` toward `low`.
#[derive(Debug, Clone, Copy)]
pub struct UsizeRange {
    pub low: usize,
    pub high: usize,
}

impl UsizeRange {
    pub fn new(low: usize, high: usize) -> Self {
        assert!(low <= high);
        Self { low, high }
    }
}

#[derive(Debug, Clone)]
pub struct UsizeTree {
    inner: I64Tree,
}

impl ValueTree for UsizeTree {
    type Value = usize;

    fn current(&self) -> usize {
        self.inner.current() as usize
    }

    fn simplify(&mut self) -> bool {
        self.inner.simplify()
    }

    fn complicate(&mut self) -> bool {
        self.inner.complicate()
    }
}

impl Strategy for UsizeRange {
    type Value = usize;
    type Tree = UsizeTree;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let v = rng.gen_inclusive_usize(self.low, self.high);
        UsizeTree {
            inner: I64Tree::new(v as i64, self.low as i64),
        }
    }
}

/// Shrinking `Vec<T>` strategy: first shrinks length by removing elements,
/// then shrinks individual elements in-place.
#[derive(Debug, Clone)]
pub struct VecStrategy<S> {
    pub elem: S,
    pub min_len: usize,
    pub max_len: usize,
}

impl<S> VecStrategy<S> {
    pub fn new(elem: S, min_len: usize, max_len: usize) -> Self {
        assert!(min_len <= max_len);
        Self {
            elem,
            min_len,
            max_len,
        }
    }
}

#[derive(Debug, Clone)]
enum VecShrinkAction<T> {
    Removed { index: usize, tree: T },
    SimplifiedElem { index: usize },
}

pub struct VecTree<T: ValueTree> {
    elems: Vec<T>,
    min_len: usize,
    remove_idx: usize,
    shrink_idx: usize,
    phase_remove: bool,
    last_action: Option<VecShrinkAction<T>>,
}

impl<T: ValueTree> ValueTree for VecTree<T> {
    type Value = Vec<T::Value>;

    fn current(&self) -> Vec<T::Value> {
        self.elems.iter().map(ValueTree::current).collect()
    }

    fn simplify(&mut self) -> bool {
        if self.phase_remove {
            if self.elems.len() > self.min_len && self.remove_idx < self.elems.len() {
                let idx = self.remove_idx;
                let removed = self.elems.remove(idx);
                self.last_action = Some(VecShrinkAction::Removed {
                    index: idx,
                    tree: removed,
                });
                return true;
            }
            self.phase_remove = false;
        }

        while self.shrink_idx < self.elems.len() {
            if self.elems[self.shrink_idx].simplify() {
                self.last_action = Some(VecShrinkAction::SimplifiedElem {
                    index: self.shrink_idx,
                });
                return true;
            }
            self.shrink_idx += 1;
        }
        self.last_action = None;
        false
    }

    fn complicate(&mut self) -> bool {
        match self.last_action.take() {
            Some(VecShrinkAction::Removed { index, tree }) => {
                self.elems.insert(index, tree);
                self.remove_idx = index + 1;
                true
            }
            Some(VecShrinkAction::SimplifiedElem { index }) => {
                let complicated = self.elems[index].complicate();
                if !complicated {
                    self.shrink_idx = index + 1;
                }
                complicated
            }
            None => false,
        }
    }
}

impl<S: Strategy> Strategy for VecStrategy<S> {
    type Value = Vec<S::Value>;
    type Tree = VecTree<S::Tree>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let len = rng.gen_inclusive_usize(self.min_len, self.max_len);
        let mut elems = Vec::with_capacity(len);
        for _ in 0..len {
            elems.push(self.elem.new_tree(rng));
        }
        VecTree {
            elems,
            min_len: self.min_len,
            remove_idx: 0,
            shrink_idx: 0,
            phase_remove: true,
            last_action: None,
        }
    }
}

/// Mapped strategy transforming generated values while preserving shrinking.
pub struct Map<S, F> {
    source: S,
    f: F,
}

pub struct MapTree<T, F> {
    source: T,
    f: F,
}

impl<T, O, F> ValueTree for MapTree<T, F>
where
    T: ValueTree,
    F: Fn(T::Value) -> O,
{
    type Value = O;

    fn current(&self) -> O {
        (self.f)(self.source.current())
    }

    fn simplify(&mut self) -> bool {
        self.source.simplify()
    }

    fn complicate(&mut self) -> bool {
        self.source.complicate()
    }
}

impl<S, O, F> Strategy for Map<S, F>
where
    S: Strategy,
    O: Debug,
    F: Fn(S::Value) -> O + Clone,
{
    type Value = O;
    type Tree = MapTree<S::Tree, F>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        MapTree {
            source: self.source.new_tree(rng),
            f: self.f.clone(),
        }
    }
}

/// Dependent (`flat_map`) strategy: shrinks outer value first, then inner value.
pub struct FlatMap<S, F> {
    source: S,
    f: F,
}

pub struct FlatMapTree<T1, S2: Strategy, F> {
    source: T1,
    f: F,
    inner_seed: u64,
    inner: S2::Tree,
    shrinking_source: bool,
    prev_inner: Option<S2::Tree>,
}

impl<T1, S2, F> ValueTree for FlatMapTree<T1, S2, F>
where
    T1: ValueTree,
    S2: Strategy,
    F: Fn(T1::Value) -> S2,
{
    type Value = S2::Value;

    fn current(&self) -> S2::Value {
        self.inner.current()
    }

    fn simplify(&mut self) -> bool {
        if self.shrinking_source {
            if self.source.simplify() {
                let mut rng = TestRng::from_seed(self.inner_seed);
                let new_inner = (self.f)(self.source.current()).new_tree(&mut rng);
                let old = std::mem::replace(&mut self.inner, new_inner);
                self.prev_inner = Some(old);
                return true;
            }
            self.shrinking_source = false;
        }
        self.prev_inner = None;
        self.inner.simplify()
    }

    fn complicate(&mut self) -> bool {
        if let Some(old_inner) = self.prev_inner.take() {
            if self.source.complicate() {
                let mut rng = TestRng::from_seed(self.inner_seed);
                self.inner = (self.f)(self.source.current()).new_tree(&mut rng);
                return true;
            }
            self.inner = old_inner;
            self.shrinking_source = false;
            return false;
        }
        self.inner.complicate()
    }
}

impl<S1, S2, F> Strategy for FlatMap<S1, F>
where
    S1: Strategy,
    S2: Strategy,
    F: Fn(S1::Value) -> S2 + Clone,
{
    type Value = S2::Value;
    type Tree = FlatMapTree<S1::Tree, S2, F>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let source = self.source.new_tree(rng);
        let inner_seed = rng.next_u64();
        let mut inner_rng = TestRng::from_seed(inner_seed);
        let inner = (self.f)(source.current()).new_tree(&mut inner_rng);
        FlatMapTree {
            source,
            f: self.f.clone(),
            inner_seed,
            inner,
            shrinking_source: true,
            prev_inner: None,
        }
    }
}

/// Pair strategy `(S1, S2)` shrinking first element then second element.
#[derive(Debug, Clone)]
pub struct Tuple2<S1, S2>(pub S1, pub S2);

pub struct Tuple2Tree<T1, T2> {
    t1: T1,
    t2: T2,
    shrinking_first: bool,
}

impl<T1: ValueTree, T2: ValueTree> ValueTree for Tuple2Tree<T1, T2> {
    type Value = (T1::Value, T2::Value);

    fn current(&self) -> Self::Value {
        (self.t1.current(), self.t2.current())
    }

    fn simplify(&mut self) -> bool {
        if self.shrinking_first {
            if self.t1.simplify() {
                return true;
            }
            self.shrinking_first = false;
        }
        self.t2.simplify()
    }

    fn complicate(&mut self) -> bool {
        if self.shrinking_first {
            self.t1.complicate()
        } else {
            self.t2.complicate()
        }
    }
}

impl<S1: Strategy, S2: Strategy> Strategy for Tuple2<S1, S2> {
    type Value = (S1::Value, S2::Value);
    type Tree = Tuple2Tree<S1::Tree, S2::Tree>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        Tuple2Tree {
            t1: self.0.new_tree(rng),
            t2: self.1.new_tree(rng),
            shrinking_first: true,
        }
    }
}

/// Triple strategy `(S1, S2, S3)`.
#[derive(Debug, Clone)]
pub struct Tuple3<S1, S2, S3>(pub S1, pub S2, pub S3);

pub struct Tuple3Tree<T1, T2, T3> {
    t1: T1,
    t2: T2,
    t3: T3,
    phase: u8,
}

impl<T1: ValueTree, T2: ValueTree, T3: ValueTree> ValueTree for Tuple3Tree<T1, T2, T3> {
    type Value = (T1::Value, T2::Value, T3::Value);

    fn current(&self) -> Self::Value {
        (self.t1.current(), self.t2.current(), self.t3.current())
    }

    fn simplify(&mut self) -> bool {
        loop {
            match self.phase {
                0 => {
                    if self.t1.simplify() {
                        return true;
                    }
                    self.phase = 1;
                }
                1 => {
                    if self.t2.simplify() {
                        return true;
                    }
                    self.phase = 2;
                }
                _ => return self.t3.simplify(),
            }
        }
    }

    fn complicate(&mut self) -> bool {
        match self.phase {
            0 => self.t1.complicate(),
            1 => self.t2.complicate(),
            _ => self.t3.complicate(),
        }
    }
}

impl<S1: Strategy, S2: Strategy, S3: Strategy> Strategy for Tuple3<S1, S2, S3> {
    type Value = (S1::Value, S2::Value, S3::Value);
    type Tree = Tuple3Tree<S1::Tree, S2::Tree, S3::Tree>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        Tuple3Tree {
            t1: self.0.new_tree(rng),
            t2: self.1.new_tree(rng),
            t3: self.2.new_tree(rng),
            phase: 0,
        }
    }
}

/// Candidate-list value tree for complex recursive structures (such as ASTs)
/// where domain-specific shrink candidates can be generated on demand.
pub struct ShrinkableTree<T: Clone> {
    current: T,
    shrink_fn: fn(&T) -> Vec<T>,
    candidates: Vec<T>,
    cand_idx: usize,
    history: Vec<T>,
}

impl<T: Clone> ShrinkableTree<T> {
    pub fn new(initial: T, shrink_fn: fn(&T) -> Vec<T>) -> Self {
        let candidates = shrink_fn(&initial);
        Self {
            current: initial,
            shrink_fn,
            candidates,
            cand_idx: 0,
            history: Vec::new(),
        }
    }
}

impl<T: Clone> ValueTree for ShrinkableTree<T> {
    type Value = T;

    fn current(&self) -> T {
        self.current.clone()
    }

    fn simplify(&mut self) -> bool {
        if self.cand_idx < self.candidates.len() {
            let next = self.candidates[self.cand_idx].clone();
            self.cand_idx += 1;
            self.history.push(self.current.clone());
            self.current = next;
            self.candidates = (self.shrink_fn)(&self.current);
            self.cand_idx = 0;
            true
        } else {
            false
        }
    }

    fn complicate(&mut self) -> bool {
        if let Some(prev) = self.history.pop() {
            let prev_candidates = (self.shrink_fn)(&prev);
            // Advance past the candidate we just tried (`self.current`)
            let mut next_idx = 0;
            for (i, _) in prev_candidates.iter().enumerate() {
                // We can't rely on PartialEq here, so track by re-indexing from 0..
                next_idx = i + 1;
                if i == 0 {
                    break;
                }
            }
            self.current = prev;
            self.candidates = prev_candidates;
            self.cand_idx = next_idx;
            true
        } else {
            false
        }
    }
}

/// Better candidate-list tree that stores exact `(parent, parent_candidates, next_cand_idx)`
/// frames so `complicate()` cleanly tries the next sibling candidate without losing state.
pub struct CandidateTree<T: Clone> {
    current: T,
    shrink_fn: fn(&T) -> Vec<T>,
    candidates: Vec<T>,
    cand_idx: usize,
    last_frame: Option<(T, Vec<T>, usize)>,
}

impl<T: Clone> CandidateTree<T> {
    pub fn new(initial: T, shrink_fn: fn(&T) -> Vec<T>) -> Self {
        let candidates = shrink_fn(&initial);
        Self {
            current: initial,
            shrink_fn,
            candidates,
            cand_idx: 0,
            last_frame: None,
        }
    }
}

impl<T: Clone> ValueTree for CandidateTree<T> {
    type Value = T;

    fn current(&self) -> T {
        self.current.clone()
    }

    fn simplify(&mut self) -> bool {
        if self.cand_idx < self.candidates.len() {
            let next = self.candidates[self.cand_idx].clone();
            let next_idx = self.cand_idx + 1;
            let prev_val = std::mem::replace(&mut self.current, next);
            let prev_cands = std::mem::replace(&mut self.candidates, (self.shrink_fn)(&self.current));
            self.cand_idx = 0;
            self.last_frame = Some((prev_val, prev_cands, next_idx));
            true
        } else {
            self.last_frame = None;
            false
        }
    }

    fn complicate(&mut self) -> bool {
        if let Some((prev_val, prev_cands, next_idx)) = self.last_frame.take() {
            self.current = prev_val;
            self.candidates = prev_cands;
            self.cand_idx = next_idx;
            // Immediately try next sibling candidate if available
            self.simplify()
        } else {
            false
        }
    }
}

/// Helper constructors for common strategies.
pub fn bool_strategy() -> BoolStrategy {
    BoolStrategy
}

pub fn i64_range(low: i64, high: i64) -> I64Range {
    I64Range::new(low, high)
}

pub fn usize_range(low: usize, high: usize) -> UsizeRange {
    UsizeRange::new(low, high)
}

pub fn vec<S: Strategy>(elem: S, min_len: usize, max_len: usize) -> VecStrategy<S> {
    VecStrategy::new(elem, min_len, max_len)
}
