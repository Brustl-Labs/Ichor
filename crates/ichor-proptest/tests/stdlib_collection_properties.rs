//! Standard library container algebraic & state-machine property test suites.
//!
//! Verifies core invariants for `IchorVec`, `IchorMap`, and `IchorSet` across
//! randomized operation sequences with automatic shrinking and seed replay.

use std::collections::BTreeMap;

use ichor_proptest::generators::collections::{
    map_ops_strategy, set_ops_strategy, vec_ops_strategy, IchorMap, IchorSet, IchorVec, MapOp,
    SetOp, VecOp,
};
use ichor_proptest::{check_property, i64_range, vec, Tuple3};

#[test]
fn prop_vec_state_machine_and_algebraic_laws() {
    let strategy = vec_ops_strategy(40);
    check_property("prop_vec_state_machine_and_algebraic_laws", &strategy, |ops| {
        let mut model: Vec<i64> = Vec::new();
        let mut sut: IchorVec<i64> = IchorVec::new();

        for op in ops {
            match *op {
                VecOp::Push(v) => {
                    let old_len = sut.len();
                    model.push(v);
                    sut.push(v);
                    if sut.len() != old_len + 1 {
                        return Err("push did not increment len by 1".into());
                    }
                    if sut.get(old_len) != Some(&v) {
                        return Err("push did not place element at back".into());
                    }
                }
                VecOp::Pop => {
                    let exp = model.pop();
                    let act = sut.pop();
                    if exp != act {
                        return Err(format!("pop mismatch: expected {:?}, got {:?}", exp, act));
                    }
                }
                VecOp::Set { index, value } => {
                    let ok = sut.set(index, value);
                    if index < model.len() {
                        model[index] = value;
                        if !ok || sut.get(index) != Some(&value) {
                            return Err("in-bounds set failed".into());
                        }
                    } else if ok {
                        return Err("out-of-bounds set unexpectedly succeeded".into());
                    }
                }
                VecOp::Reverse => {
                    model.reverse();
                    sut.reverse();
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
                    "vec state diverged: expected {:?}, got {:?}",
                    model,
                    sut.as_slice()
                ));
            }
        }

        // Algebraic involution law: rev(rev(v)) == v
        let original = sut.clone();
        sut.reverse();
        sut.reverse();
        if sut != original {
            return Err("reverse involution law failed: rev(rev(v)) != v".into());
        }

        // Monoid identity law: v ++ [] == v && [] ++ v == v
        let empty = IchorVec::new();
        if original.append_clone(&empty) != original || empty.append_clone(&original) != original {
            return Err("append identity law failed".into());
        }

        Ok(())
    });
}

#[test]
fn prop_vec_append_associativity() {
    let elem_vec = || vec(i64_range(-50, 50), 0, 12);
    let strategy = Tuple3(elem_vec(), elem_vec(), elem_vec());

    check_property("prop_vec_append_associativity", &strategy, |(a, b, c)| {
        let va = IchorVec::from_vec(a.clone());
        let vb = IchorVec::from_vec(b.clone());
        let vc = IchorVec::from_vec(c.clone());

        let lhs = va.append_clone(&vb).append_clone(&vc);
        let rhs = va.append_clone(&vb.append_clone(&vc));
        if lhs != rhs {
            return Err(format!(
                "append associativity failed: ({:?} ++ {:?}) ++ {:?} != {:?} ++ ({:?} ++ {:?})",
                a, b, c, a, b, c
            ));
        }
        if lhs.len() != va.len() + vb.len() + vc.len() {
            return Err("append length homomorphism violated".into());
        }
        Ok(())
    });
}

#[test]
fn prop_map_state_machine_and_laws() {
    let strategy = map_ops_strategy(40);
    check_property("prop_map_state_machine_and_laws", &strategy, |ops| {
        let mut model: BTreeMap<i64, i64> = BTreeMap::new();
        let mut sut: IchorMap<i64, i64> = IchorMap::new();

        for op in ops {
            match *op {
                MapOp::Insert { key, value } => {
                    let exp_prev = model.insert(key, value);
                    let act_prev = sut.insert(key, value);
                    if exp_prev != act_prev {
                        return Err(format!(
                            "insert return mismatch for key {}: expected {:?}, got {:?}",
                            key, exp_prev, act_prev
                        ));
                    }
                    // Immediate read-after-write law
                    if sut.get(&key) != Some(&value) || !sut.contains_key(&key) {
                        return Err(format!("read-after-write failed for key {}", key));
                    }
                }
                MapOp::Remove { key } => {
                    let exp_prev = model.remove(&key);
                    let act_prev = sut.remove(&key);
                    if exp_prev != act_prev {
                        return Err(format!(
                            "remove return mismatch for key {}: expected {:?}, got {:?}",
                            key, exp_prev, act_prev
                        ));
                    }
                    // Idempotence of remove
                    if sut.remove(&key).is_some() || sut.contains_key(&key) {
                        return Err(format!("second remove of key {} was not None", key));
                    }
                }
                MapOp::Clear => {
                    model.clear();
                    sut.clear();
                }
            }

            if sut.len() != model.len() || sut.is_empty() != model.is_empty() {
                return Err(format!(
                    "len/is_empty mismatch: expected {}, got {}",
                    model.len(),
                    sut.len()
                ));
            }
            for k in 0..=15 {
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

#[test]
fn prop_set_algebraic_laws() {
    let strategy = Tuple3(
        set_ops_strategy(16),
        set_ops_strategy(16),
        set_ops_strategy(16),
    );

    check_property("prop_set_algebraic_laws", &strategy, |(ops_a, ops_b, ops_c)| {
        let apply = |ops: &[SetOp]| {
            let mut s = IchorSet::new();
            for op in ops {
                match *op {
                    SetOp::Insert(v) => {
                        s.insert(v);
                    }
                    SetOp::Remove(v) => {
                        s.remove(&v);
                    }
                }
            }
            s
        };

        let a = apply(ops_a);
        let b = apply(ops_b);
        let c = apply(ops_c);

        // Commutativity
        if a.union(&b) != b.union(&a) {
            return Err("union commutativity failed".into());
        }
        if a.intersection(&b) != b.intersection(&a) {
            return Err("intersection commutativity failed".into());
        }

        // Associativity
        if a.union(&b).union(&c) != a.union(&b.union(&c)) {
            return Err("union associativity failed".into());
        }
        if a.intersection(&b).intersection(&c) != a.intersection(&b.intersection(&c)) {
            return Err("intersection associativity failed".into());
        }

        // Idempotence
        if a.union(&a) != a || a.intersection(&a) != a {
            return Err("set idempotence failed".into());
        }

        // Absorption: A ∪ (A ∩ B) == A and A ∩ (A ∪ B) == A
        if a.union(&a.intersection(&b)) != a || a.intersection(&a.union(&b)) != a {
            return Err("set absorption law failed".into());
        }

        // Difference partition: (A \ B) ∪ (A ∩ B) == A and (A \ B) ∩ B == ∅
        let diff = a.difference(&b);
        if diff.union(&a.intersection(&b)) != a {
            return Err("set difference reconstruction law failed".into());
        }
        if !diff.intersection(&b).is_empty() {
            return Err("set difference disjointness law failed".into());
        }

        // Subset monotonicity: A ∩ B ⊆ A ⊆ A ∪ B
        if !a.intersection(&b).is_subset(&a) || !a.is_subset(&a.union(&b)) {
            return Err("subset monotonicity failed".into());
        }

        Ok(())
    });
}
