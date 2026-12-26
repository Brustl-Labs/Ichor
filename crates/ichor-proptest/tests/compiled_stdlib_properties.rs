//! Compiled `.ichor` standard library differential property tests under ASan + UBSan.
//!
//! Each `.ichor` container driver (`vec`, `hash_map`, `btree_map`, `slot_map`) is
//! compiled **once** per test binary using `Backend::C` + `SanitizerMode::AddressAndUndefined`.
//! Randomized operation sequences from `ichor-proptest` strategies are streamed over
//! stdin and compared step-by-step against Rust reference models, with full counterexample
//! shrinking and seed persistence in `tests/property_seeds/`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use ichor_proptest::generators::collections::{
    map_ops_strategy, slotmap_ops_strategy, vec_ops_strategy, MapOp, SlotMapOp, VecOp,
};
use ichor_proptest::{
    check_property, load_regression_seeds, seed_file_path, CompiledIchorDriver, PropConfig,
    PropRunner, ICHOR_STDIN_READER,
};

fn vec_driver() -> &'static CompiledIchorDriver {
    static DRIVER: OnceLock<CompiledIchorDriver> = OnceLock::new();
    DRIVER.get_or_init(|| {
        let src = format!(
            r#"
import std::alloc::allocator;
import std::collections::vec;
{reader}
fn main() -> i64 {{
    let alloc = allocator_tracking();
    let mut v = vec_new_in(alloc);

    while true {{
        let op = read_next_i64();
        if !op.ok {{
            break;
        }}
        if op.val == 0 {{
            // Push(val) -> prints err
            let a = read_next_i64();
            let err = vec_try_push(&mut v, a.val);
            println_i64(err);
        }} else if op.val == 1 {{
            // Pop -> prints found (1/0), val
            let r = vec_pop(&mut v);
            if r.found {{
                println_i64(1);
                println_i64(r.value);
            }} else {{
                println_i64(0);
                println_i64(0);
            }}
        }} else if op.val == 2 {{
            // Get(idx) -> prints found (1/0), val
            let a = read_next_i64();
            let r = vec_get(&v, a.val);
            if r.found {{
                println_i64(1);
                println_i64(r.value);
            }} else {{
                println_i64(0);
                println_i64(0);
            }}
        }} else if op.val == 3 {{
            // Set(idx, val) -> prints ok (1/0)
            let a = read_next_i64();
            let b = read_next_i64();
            if vec_set(&mut v, a.val, b.val) {{
                println_i64(1);
            }} else {{
                println_i64(0);
            }}
        }} else if op.val == 4 {{
            // SwapRemove(idx) -> prints found (1/0), val
            let a = read_next_i64();
            let r = vec_swap_remove(&mut v, a.val);
            if r.found {{
                println_i64(1);
                println_i64(r.value);
            }} else {{
                println_i64(0);
                println_i64(0);
            }}
        }} else if op.val == 5 {{
            // Truncate(new_len) -> prints len
            let a = read_next_i64();
            vec_truncate(&mut v, a.val);
            println_i64(vec_len(&v));
        }} else if op.val == 6 {{
            // Clear -> prints len
            vec_clear(&mut v);
            println_i64(vec_len(&v));
        }}
    }}

    // Dump final length and contents
    let n = vec_len(&v);
    println_i64(n);
    let mut i = 0;
    while i < n {{
        let r = vec_get(&v, i);
        println_i64(r.value);
        i += 1;
    }}

    let end_alloc = vec_free(v);
    println_i64(end_alloc.live_bytes);
    return 0;
}}
"#,
            reader = ICHOR_STDIN_READER
        );
        CompiledIchorDriver::compile("std_vec_proptest", &src)
    })
}

fn hash_map_driver() -> &'static CompiledIchorDriver {
    static DRIVER: OnceLock<CompiledIchorDriver> = OnceLock::new();
    DRIVER.get_or_init(|| {
        let src = format!(
            r#"
import std::alloc::allocator;
import std::collections::hash_map;
{reader}
fn main() -> i64 {{
    let alloc = allocator_tracking();
    let mut m = hash_map_new_in(alloc);

    while true {{
        let op = read_next_i64();
        if !op.ok {{
            break;
        }}
        if op.val == 0 {{
            // Insert(k, v) -> prints err, replaced (1/0), prev_value
            let k = read_next_i64();
            let v = read_next_i64();
            let r = hash_map_try_insert(&mut m, k.val, v.val);
            println_i64(r.err);
            if r.replaced {{
                println_i64(1);
            }} else {{
                println_i64(0);
            }}
            println_i64(r.prev_value);
        }} else if op.val == 1 {{
            // Remove(k) -> prints found (1/0), val
            let k = read_next_i64();
            let r = hash_map_remove(&mut m, k.val);
            if r.found {{
                println_i64(1);
                println_i64(r.value);
            }} else {{
                println_i64(0);
                println_i64(0);
            }}
        }} else if op.val == 2 {{
            // Get(k) -> prints found (1/0), val
            let k = read_next_i64();
            let r = hash_map_get(&m, k.val);
            if r.found {{
                println_i64(1);
                println_i64(r.value);
            }} else {{
                println_i64(0);
                println_i64(0);
            }}
        }} else if op.val == 3 {{
            // Clear -> prints len
            hash_map_clear(&mut m);
            println_i64(hash_map_len(&m));
        }}
    }}

    // Dump final len and key probes 0..=24
    println_i64(hash_map_len(&m));
    let mut k = 0;
    while k <= 24 {{
        let r = hash_map_get(&m, k);
        if r.found {{
            println_i64(1);
            println_i64(r.value);
        }} else {{
            println_i64(0);
            println_i64(0);
        }}
        k += 1;
    }}

    let end_alloc = hash_map_free(m);
    println_i64(end_alloc.live_bytes);
    return 0;
}}
"#,
            reader = ICHOR_STDIN_READER
        );
        CompiledIchorDriver::compile("std_hash_map_proptest", &src)
    })
}

fn btree_map_driver() -> &'static CompiledIchorDriver {
    static DRIVER: OnceLock<CompiledIchorDriver> = OnceLock::new();
    DRIVER.get_or_init(|| {
        let src = format!(
            r#"
import std::alloc::allocator;
import std::collections::btree_map;
{reader}
fn main() -> i64 {{
    let alloc = allocator_tracking();
    let mut m = btree_map_new_in(alloc);

    while true {{
        let op = read_next_i64();
        if !op.ok {{
            break;
        }}
        if op.val == 0 {{
            // Insert(k, v) -> prints err, replaced (1/0), prev_value
            let k = read_next_i64();
            let v = read_next_i64();
            let r = btree_map_try_insert(&mut m, k.val, v.val);
            println_i64(r.err);
            if r.replaced {{
                println_i64(1);
            }} else {{
                println_i64(0);
            }}
            println_i64(r.prev_value);
        }} else if op.val == 1 {{
            // Remove(k) -> prints found (1/0), val
            let k = read_next_i64();
            let r = btree_map_remove(&mut m, k.val);
            if r.found {{
                println_i64(1);
                println_i64(r.value);
            }} else {{
                println_i64(0);
                println_i64(0);
            }}
        }} else if op.val == 2 {{
            // Get(k) -> prints found (1/0), val
            let k = read_next_i64();
            let r = btree_map_get(&m, k.val);
            if r.found {{
                println_i64(1);
                println_i64(r.value);
            }} else {{
                println_i64(0);
                println_i64(0);
            }}
        }} else if op.val == 3 {{
            // Clear by recreating map cleanly
            let a2 = btree_map_free(m);
            m = btree_map_new_in(a2);
            println_i64(btree_map_len(&m));
        }}
    }}

    // Dump final len and ordered in-order traversal (key, value pairs)
    println_i64(btree_map_len(&m));
    let mut it = btree_map_iter(&m);
    while true {{
        let e = btree_range_next(&m, &mut it);
        if !e.found {{
            break;
        }}
        println_i64(e.key);
        println_i64(e.value);
    }}

    let end_alloc = btree_map_free(m);
    println_i64(end_alloc.live_bytes);
    return 0;
}}
"#,
            reader = ICHOR_STDIN_READER
        );
        CompiledIchorDriver::compile("std_btree_map_proptest", &src)
    })
}

fn slot_map_driver() -> &'static CompiledIchorDriver {
    static DRIVER: OnceLock<CompiledIchorDriver> = OnceLock::new();
    DRIVER.get_or_init(|| {
        let src = format!(
            r#"
import std::alloc::allocator;
import std::collections::slot_map;
{reader}
fn main() -> i64 {{
    let alloc = allocator_tracking();
    let mut sm = slot_map_new_in(alloc);

    // Track up to 64 returned SlotKeys in parallel arrays so host can test stale keys too
    let mut k_idx: [i64; 64] = [-1; 64];
    let mut k_gen: [i64; 64] = [0; 64];
    let mut k_len: i64 = 0;

    while true {{
        let op = read_next_i64();
        if !op.ok {{
            break;
        }}
        if op.val == 0 {{
            // Insert(val) -> prints err, len
            let v = read_next_i64();
            let r = slot_map_try_insert(&mut sm, v.val);
            if r.err == 0 && k_len < 64 {{
                k_idx[k_len] = r.key.index;
                k_gen[k_len] = r.key.generation;
                k_len += 1;
            }}
            println_i64(r.err);
            println_i64(slot_map_len(&sm));
        }} else if op.val == 1 {{
            // Get(handle_idx) -> prints found (1/0), val
            let h = read_next_i64();
            if h.val >= 0 && h.val < k_len {{
                let key = SlotKey {{ index: k_idx[h.val], generation: k_gen[h.val] }};
                let r = slot_map_get(&sm, &key);
                if r.found {{
                    println_i64(1);
                    println_i64(r.value);
                }} else {{
                    println_i64(0);
                    println_i64(0);
                }}
            }} else {{
                println_i64(0);
                println_i64(0);
            }}
        }} else if op.val == 2 {{
            // Set(handle_idx, val) -> prints ok (1/0)
            let h = read_next_i64();
            let v = read_next_i64();
            if h.val >= 0 && h.val < k_len {{
                let key = SlotKey {{ index: k_idx[h.val], generation: k_gen[h.val] }};
                if slot_map_set(&mut sm, &key, v.val) {{
                    println_i64(1);
                }} else {{
                    println_i64(0);
                }}
            }} else {{
                println_i64(0);
            }}
        }} else if op.val == 3 {{
            // Remove(handle_idx) -> prints found (1/0), val
            let h = read_next_i64();
            if h.val >= 0 && h.val < k_len {{
                let key = SlotKey {{ index: k_idx[h.val], generation: k_gen[h.val] }};
                let r = slot_map_remove(&mut sm, &key);
                if r.found {{
                    println_i64(1);
                    println_i64(r.value);
                }} else {{
                    println_i64(0);
                    println_i64(0);
                }}
            }} else {{
                println_i64(0);
                println_i64(0);
            }}
        }} else if op.val == 4 {{
            // Clear -> prints len
            slot_map_clear(&mut sm);
            println_i64(slot_map_len(&sm));
        }}
    }}

    println_i64(slot_map_len(&sm));
    let end_alloc = slot_map_free(sm);
    println_i64(end_alloc.live_bytes);
    return 0;
}}
"#,
            reader = ICHOR_STDIN_READER
        );
        CompiledIchorDriver::compile("std_slot_map_proptest", &src)
    })
}

#[test]
fn prop_compiled_std_vec_differential() {
    let driver = vec_driver();
    let strategy = vec_ops_strategy(40);

    check_property("prop_compiled_std_vec_differential", &strategy, |ops| {
        let mut script = String::new();
        let mut expected: Vec<i64> = Vec::new();
        let mut model: Vec<i64> = Vec::new();

        for op in ops {
            match *op {
                VecOp::Push(v) => {
                    let _ = writeln!(script, "0 {}", v);
                    model.push(v);
                    expected.push(0); // alloc_ok
                }
                VecOp::Pop => {
                    let _ = writeln!(script, "1");
                    match model.pop() {
                        Some(v) => {
                            expected.push(1);
                            expected.push(v);
                        }
                        None => {
                            expected.push(0);
                            expected.push(0);
                        }
                    }
                }
                VecOp::Get { index } => {
                    let _ = writeln!(script, "2 {}", index);
                    match model.get(index) {
                        Some(&v) => {
                            expected.push(1);
                            expected.push(v);
                        }
                        None => {
                            expected.push(0);
                            expected.push(0);
                        }
                    }
                }
                VecOp::Set { index, value } => {
                    let _ = writeln!(script, "3 {} {}", index, value);
                    if index < model.len() {
                        model[index] = value;
                        expected.push(1);
                    } else {
                        expected.push(0);
                    }
                }
                VecOp::SwapRemove { index } => {
                    let _ = writeln!(script, "4 {}", index);
                    if index < model.len() {
                        let v = model.swap_remove(index);
                        expected.push(1);
                        expected.push(v);
                    } else {
                        expected.push(0);
                        expected.push(0);
                    }
                }
                VecOp::Truncate { new_len } => {
                    let _ = writeln!(script, "5 {}", new_len);
                    model.truncate(new_len);
                    expected.push(model.len() as i64);
                }
                VecOp::Clear => {
                    let _ = writeln!(script, "6");
                    model.clear();
                    expected.push(0);
                }
            }
        }

        // Final length + elements + live_bytes == 0
        expected.push(model.len() as i64);
        expected.extend_from_slice(&model);
        expected.push(0);

        let actual = driver.run_i64_stream(&script)?;
        if actual != expected {
            return Err(format!(
                "compiled std/collections/vec.ichor diverged from Rust Vec model:\n  expected: {:?}\n  actual:   {:?}",
                expected, actual
            ));
        }
        Ok(())
    });
}

#[test]
fn prop_compiled_std_hash_map_differential() {
    let driver = hash_map_driver();
    let strategy = map_ops_strategy(40);

    check_property("prop_compiled_std_hash_map_differential", &strategy, |ops| {
        let mut script = String::new();
        let mut expected: Vec<i64> = Vec::new();
        let mut model: BTreeMap<i64, i64> = BTreeMap::new();

        for op in ops {
            match *op {
                MapOp::Insert { key, value } => {
                    let _ = writeln!(script, "0 {} {}", key, value);
                    expected.push(0); // alloc_ok
                    match model.insert(key, value) {
                        Some(prev) => {
                            expected.push(1);
                            expected.push(prev);
                        }
                        None => {
                            expected.push(0);
                            expected.push(0);
                        }
                    }
                }
                MapOp::Remove { key } => {
                    let _ = writeln!(script, "1 {}", key);
                    match model.remove(&key) {
                        Some(prev) => {
                            expected.push(1);
                            expected.push(prev);
                        }
                        None => {
                            expected.push(0);
                            expected.push(0);
                        }
                    }
                }
                MapOp::Get { key } => {
                    let _ = writeln!(script, "2 {}", key);
                    match model.get(&key) {
                        Some(&v) => {
                            expected.push(1);
                            expected.push(v);
                        }
                        None => {
                            expected.push(0);
                            expected.push(0);
                        }
                    }
                }
                MapOp::Clear => {
                    let _ = writeln!(script, "3");
                    model.clear();
                    expected.push(0);
                }
            }
        }

        // Final len + probes 0..=24 + live_bytes == 0
        expected.push(model.len() as i64);
        for k in 0..=24 {
            match model.get(&k) {
                Some(&v) => {
                    expected.push(1);
                    expected.push(v);
                }
                None => {
                    expected.push(0);
                    expected.push(0);
                }
            }
        }
        expected.push(0);

        let actual = driver.run_i64_stream(&script)?;
        if actual != expected {
            return Err(format!(
                "compiled std/collections/hash_map.ichor diverged from Rust model:\n  expected: {:?}\n  actual:   {:?}",
                expected, actual
            ));
        }
        Ok(())
    });
}

#[test]
fn prop_compiled_std_btree_map_differential() {
    let driver = btree_map_driver();
    let strategy = map_ops_strategy(48);

    check_property("prop_compiled_std_btree_map_differential", &strategy, |ops| {
        let mut script = String::new();
        let mut expected: Vec<i64> = Vec::new();
        let mut model: BTreeMap<i64, i64> = BTreeMap::new();

        for op in ops {
            match *op {
                MapOp::Insert { key, value } => {
                    let _ = writeln!(script, "0 {} {}", key, value);
                    expected.push(0);
                    match model.insert(key, value) {
                        Some(prev) => {
                            expected.push(1);
                            expected.push(prev);
                        }
                        None => {
                            expected.push(0);
                            expected.push(0);
                        }
                    }
                }
                MapOp::Remove { key } => {
                    let _ = writeln!(script, "1 {}", key);
                    match model.remove(&key) {
                        Some(prev) => {
                            expected.push(1);
                            expected.push(prev);
                        }
                        None => {
                            expected.push(0);
                            expected.push(0);
                        }
                    }
                }
                MapOp::Get { key } => {
                    let _ = writeln!(script, "2 {}", key);
                    match model.get(&key) {
                        Some(&v) => {
                            expected.push(1);
                            expected.push(v);
                        }
                        None => {
                            expected.push(0);
                            expected.push(0);
                        }
                    }
                }
                MapOp::Clear => {
                    let _ = writeln!(script, "3");
                    model.clear();
                    expected.push(0);
                }
            }
        }

        // Final len + sorted (k, v) pairs + live_bytes == 0
        expected.push(model.len() as i64);
        for (&k, &v) in &model {
            expected.push(k);
            expected.push(v);
        }
        expected.push(0);

        let actual = driver.run_i64_stream(&script)?;
        if actual != expected {
            return Err(format!(
                "compiled std/collections/btree_map.ichor diverged from Rust BTreeMap model:\n  expected: {:?}\n  actual:   {:?}",
                expected, actual
            ));
        }
        Ok(())
    });
}

#[test]
fn prop_compiled_std_slot_map_differential() {
    let driver = slot_map_driver();
    let strategy = slotmap_ops_strategy(40);

    check_property("prop_compiled_std_slot_map_differential", &strategy, |ops| {
        let mut script = String::new();
        let mut expected: Vec<i64> = Vec::new();
        // Model: each returned handle index maps to Option<i64> (None once removed or cleared).
        let mut handles: Vec<Option<i64>> = Vec::new();
        let mut live_count: i64 = 0;

        for op in ops {
            match *op {
                SlotMapOp::Insert { value } => {
                    let _ = writeln!(script, "0 {}", value);
                    if handles.len() < 64 {
                        handles.push(Some(value));
                    }
                    live_count += 1;
                    expected.push(0); // alloc_ok
                    expected.push(live_count);
                }
                SlotMapOp::Get { handle_idx } => {
                    let _ = writeln!(script, "1 {}", handle_idx);
                    match handles.get(handle_idx).copied().flatten() {
                        Some(v) => {
                            expected.push(1);
                            expected.push(v);
                        }
                        None => {
                            expected.push(0);
                            expected.push(0);
                        }
                    }
                }
                SlotMapOp::Set { handle_idx, value } => {
                    let _ = writeln!(script, "2 {} {}", handle_idx, value);
                    if let Some(slot @ Some(_)) = handles.get_mut(handle_idx) {
                        *slot = Some(value);
                        expected.push(1);
                    } else {
                        expected.push(0);
                    }
                }
                SlotMapOp::Remove { handle_idx } => {
                    let _ = writeln!(script, "3 {}", handle_idx);
                    if let Some(slot) = handles.get_mut(handle_idx) {
                        if let Some(prev) = slot.take() {
                            live_count -= 1;
                            expected.push(1);
                            expected.push(prev);
                        } else {
                            expected.push(0);
                            expected.push(0);
                        }
                    } else {
                        expected.push(0);
                        expected.push(0);
                    }
                }
                SlotMapOp::Clear => {
                    let _ = writeln!(script, "4");
                    for slot in &mut handles {
                        *slot = None;
                    }
                    live_count = 0;
                    expected.push(0);
                }
            }
        }

        // Final len + live_bytes == 0
        expected.push(live_count);
        expected.push(0);

        let actual = driver.run_i64_stream(&script)?;
        if actual != expected {
            return Err(format!(
                "compiled std/collections/slot_map.ichor diverged from Rust model:\n  expected: {:?}\n  actual:   {:?}",
                expected, actual
            ));
        }
        Ok(())
    });
}

#[test]
fn compiled_harness_shrinks_and_persists_failing_seed() {
    static TMP_ID: AtomicUsize = AtomicUsize::new(0);
    let seed_dir = std::env::temp_dir().join(format!(
        "ichor_compiled_proptest_seeds_{}_{}",
        std::process::id(),
        TMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&seed_dir);

    let driver = vec_driver();
    let strategy = vec_ops_strategy(16);
    let runner = PropRunner::new(PropConfig {
        cases: 32,
        max_shrink_iters: 128,
        explicit_seed: None,
        seed_dir: seed_dir.clone(),
        persist_failures: true,
    });

    // Artificial failing invariant on the real compiled ASan+UBSan Vec binary:
    // fails whenever the final compiled Vec length reaches >= 2.
    let failure = runner
        .run("prop_compiled_vec_shrink_check", &strategy, |ops| {
            let mut script = String::new();
            for op in ops {
                match *op {
                    VecOp::Push(v) => {
                        let _ = writeln!(script, "0 {}", v);
                    }
                    VecOp::Pop => {
                        let _ = writeln!(script, "1");
                    }
                    VecOp::Get { index } => {
                        let _ = writeln!(script, "2 {}", index);
                    }
                    VecOp::Set { index, value } => {
                        let _ = writeln!(script, "3 {} {}", index, value);
                    }
                    VecOp::SwapRemove { index } => {
                        let _ = writeln!(script, "4 {}", index);
                    }
                    VecOp::Truncate { new_len } => {
                        let _ = writeln!(script, "5 {}", new_len);
                    }
                    VecOp::Clear => {
                        let _ = writeln!(script, "6");
                    }
                }
            }
            let out = driver.run_i64_stream(&script)?;
            // Last element is live_bytes (0); check if final len >= 2 by inspecting model
            let mut len: usize = 0;
            for op in ops {
                match *op {
                    VecOp::Push(_) => len += 1,
                    VecOp::Pop => len = len.saturating_sub(1),
                    VecOp::SwapRemove { index } if index < len => len -= 1,
                    VecOp::Truncate { new_len } => len = len.min(new_len),
                    VecOp::Clear => len = 0,
                    _ => {}
                }
            }
            assert_eq!(out.last().copied(), Some(0), "compiled vec leaked bytes");
            if len >= 2 {
                Err(format!("len reached {}", len))
            } else {
                Ok(())
            }
        })
        .expect_err("expected synthetic invariant to fail and shrink");

    assert_eq!(
        failure.minimal_input,
        vec![VecOp::Push(0), VecOp::Push(0)],
        "compiled harness should shrink to two minimal Push(0) ops"
    );
    assert!(seed_file_path(&seed_dir, "prop_compiled_vec_shrink_check").exists());
    let saved = load_regression_seeds(&seed_dir, "prop_compiled_vec_shrink_check").unwrap();
    assert_eq!(saved, vec![failure.seed]);

    let _ = std::fs::remove_dir_all(&seed_dir);
}
