//! Host-side reference-oracle container state-machine and differential property test
//! suites targeting the internal `ichor_std::collections` test oracle (`IchorVec`,
//! `IchorRingBuf`, `IchorMap`). Compiled `.ichor` stdlib containers under
//! `std/collections/*.ichor` are tested separately in `compiled_stdlib_properties.rs`.
//!
//! All tests run with deterministic PRNG seeding, automatic shrinking, and
//! tracked regression seed replay in `tests/property_seeds/`.

use std::collections::{BTreeMap, VecDeque};

use ichor_proptest::check_property;
use ichor_proptest::generators::collections::{
    map_ops_strategy, ringbuf_ops_strategy, vec_ops_strategy, MapOp, RingBufOp, VecOp,
};
use ichor_std::collections::{CollectionError, IchorMap, IchorRingBuf, IchorVec};

#[test]
fn prop_vec_state_machine_and_algebraic_laws() {
    const MAX_CAP: usize = 24;
    let strategy = vec_ops_strategy(48);
    check_property("prop_vec_state_machine_and_algebraic_laws", &strategy, |ops| {
        let mut model: Vec<i64> = Vec::new();
        let mut sut: IchorVec<i64> = IchorVec::with_max_capacity(MAX_CAP);

        for op in ops {
            match *op {
                VecOp::Push(v) => {
                    let old_len = sut.len();
                    let res = sut.push(v);
                    if model.len() < MAX_CAP {
                        if res != Ok(()) {
                            return Err(format!("push failed below max_capacity: {:?}", res));
                        }
                        model.push(v);
                        if sut.len() != old_len + 1 || sut.get(old_len) != Some(&v) {
                            return Err("push did not place element at back".into());
                        }
                    } else if res != Err(CollectionError::CapacityExceeded) {
                        return Err(format!(
                            "push at capacity should fail with CapacityExceeded, got {:?}",
                            res
                        ));
                    }
                }
                VecOp::Pop => {
                    let exp = model.pop();
                    let act = sut.pop();
                    if exp != act {
                        return Err(format!("pop mismatch: expected {:?}, got {:?}", exp, act));
                    }
                }
                VecOp::Get { index } => {
                    if sut.get(index) != model.get(index) {
                        return Err(format!(
                            "get({}) mismatch: expected {:?}, got {:?}",
                            index,
                            model.get(index),
                            sut.get(index)
                        ));
                    }
                }
                VecOp::Set { index, value } => {
                    let res = sut.set(index, value);
                    if index < model.len() {
                        model[index] = value;
                        if res != Ok(()) || sut.get(index) != Some(&value) {
                            return Err(format!("in-bounds set({}) failed: {:?}", index, res));
                        }
                    } else if res != Err(CollectionError::IndexOutOfBounds) {
                        return Err(format!(
                            "out-of-bounds set({}) unexpectedly returned {:?}",
                            index, res
                        ));
                    }
                }
                VecOp::SwapRemove { index } => {
                    let res = sut.swap_remove(index);
                    if index < model.len() {
                        let exp = model.swap_remove(index);
                        if res != Ok(exp) {
                            return Err(format!(
                                "swap_remove({}) mismatch: expected Ok({}), got {:?}",
                                index, exp, res
                            ));
                        }
                    } else if res != Err(CollectionError::IndexOutOfBounds) {
                        return Err(format!(
                            "out-of-bounds swap_remove({}) unexpectedly returned {:?}",
                            index, res
                        ));
                    }
                }
                VecOp::Truncate { new_len } => {
                    model.truncate(new_len);
                    sut.truncate(new_len);
                }
                VecOp::Clear => {
                    model.clear();
                    sut.clear();
                    if !sut.is_empty() || sut.len() != 0 {
                        return Err("clear did not leave vec empty".into());
                    }
                }
            }

            if sut.as_slice() != model.as_slice() {
                return Err(format!(
                    "ichor_std::IchorVec state diverged: expected {:?}, got {:?}",
                    model,
                    sut.as_slice()
                ));
            }
        }

        Ok(())
    });
}

#[test]
fn prop_ringbuf_state_machine_and_wraparound() {
    const CAP: usize = 12;
    let strategy = ringbuf_ops_strategy(48);
    check_property("prop_ringbuf_state_machine_and_wraparound", &strategy, |ops| {
        let mut model: VecDeque<i64> = VecDeque::with_capacity(CAP);
        let mut sut: IchorRingBuf<i64> = IchorRingBuf::with_capacity(CAP);

        for op in ops {
            match *op {
                RingBufOp::PushBack(v) => {
                    let res = sut.push_back(v);
                    if model.len() < CAP {
                        if res != Ok(()) {
                            return Err(format!("push_back failed below capacity: {:?}", res));
                        }
                        model.push_back(v);
                    } else if res != Err(CollectionError::CapacityExceeded) {
                        return Err(format!("expected CapacityExceeded on push_back, got {:?}", res));
                    }
                }
                RingBufOp::PushFront(v) => {
                    let res = sut.push_front(v);
                    if model.len() < CAP {
                        if res != Ok(()) {
                            return Err(format!("push_front failed below capacity: {:?}", res));
                        }
                        model.push_front(v);
                    } else if res != Err(CollectionError::CapacityExceeded) {
                        return Err(format!(
                            "expected CapacityExceeded on push_front, got {:?}",
                            res
                        ));
                    }
                }
                RingBufOp::PopFront => {
                    let exp = model.pop_front();
                    let act = sut.pop_front();
                    if exp != act {
                        return Err(format!(
                            "pop_front mismatch: expected {:?}, got {:?}",
                            exp, act
                        ));
                    }
                }
                RingBufOp::PopBack => {
                    let exp = model.pop_back();
                    let act = sut.pop_back();
                    if exp != act {
                        return Err(format!(
                            "pop_back mismatch: expected {:?}, got {:?}",
                            exp, act
                        ));
                    }
                }
                RingBufOp::Get { index } => {
                    if sut.get(index) != model.get(index) {
                        return Err(format!(
                            "ringbuf get({}) mismatch: expected {:?}, got {:?}",
                            index,
                            model.get(index),
                            sut.get(index)
                        ));
                    }
                }
                RingBufOp::Clear => {
                    model.clear();
                    sut.clear();
                }
            }

            if sut.len() != model.len() || sut.is_empty() != model.is_empty() {
                return Err(format!(
                    "ringbuf len mismatch: expected {}, got {}",
                    model.len(),
                    sut.len()
                ));
            }
            for i in 0..model.len() {
                if sut.get(i) != model.get(i) {
                    return Err(format!(
                        "ringbuf element[{}] mismatch: expected {:?}, got {:?}",
                        i,
                        model.get(i),
                        sut.get(i)
                    ));
                }
            }
        }
        Ok(())
    });
}

#[test]
fn prop_map_state_machine_and_laws() {
    const MAX_ENTRIES: usize = 32;
    let strategy = map_ops_strategy(48);
    check_property("prop_map_state_machine_and_laws", &strategy, |ops| {
        let mut model: BTreeMap<i64, i64> = BTreeMap::new();
        let mut sut: IchorMap<i64, i64> = IchorMap::with_max_entries(MAX_ENTRIES);

        for op in ops {
            match *op {
                MapOp::Insert { key, value } => {
                    let res = sut.insert(key, value);
                    if model.contains_key(&key) || model.len() < MAX_ENTRIES {
                        let exp_prev = model.insert(key, value);
                        if res != Ok(exp_prev) {
                            return Err(format!(
                                "insert({}) mismatch: expected Ok({:?}), got {:?}",
                                key, exp_prev, res
                            ));
                        }
                        if sut.get(&key) != Some(&value) || !sut.contains_key(&key) {
                            return Err(format!("read-after-write failed for key {}", key));
                        }
                    } else if res != Err(CollectionError::CapacityExceeded) {
                        return Err(format!(
                            "insert({}) at capacity should return CapacityExceeded, got {:?}",
                            key, res
                        ));
                    }
                }
                MapOp::Remove { key } => {
                    let exp_prev = model.remove(&key);
                    let act_prev = sut.remove(&key);
                    if exp_prev != act_prev {
                        return Err(format!(
                            "remove({}) mismatch: expected {:?}, got {:?}",
                            key, exp_prev, act_prev
                        ));
                    }
                    if sut.remove(&key).is_some() || sut.contains_key(&key) {
                        return Err(format!("second remove of key {} was not None", key));
                    }
                }
                MapOp::Get { key } => {
                    if sut.get(&key) != model.get(&key)
                        || sut.contains_key(&key) != model.contains_key(&key)
                    {
                        return Err(format!(
                            "get({}) mismatch: expected {:?}, got {:?}",
                            key,
                            model.get(&key),
                            sut.get(&key)
                        ));
                    }
                }
                MapOp::Clear => {
                    model.clear();
                    sut.clear();
                }
            }

            if sut.len() != model.len() || sut.is_empty() != model.is_empty() {
                return Err(format!(
                    "map len/is_empty mismatch: expected {}, got {}",
                    model.len(),
                    sut.len()
                ));
            }
            for k in 0..=24 {
                if sut.get(&k) != model.get(&k) {
                    return Err(format!(
                        "get({}) mismatch: expected {:?}, got {:?}",
                        k,
                        model.get(&k),
                        sut.get(&k)
                    ));
                }
            }
        }
        Ok(())
    });
}
