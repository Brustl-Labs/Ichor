//! Raw-byte bytecode-driven differential fuzz target for `ichor_std::collections`.
//!
//! Compares `IchorVec`, `IchorRingBuf`, and `IchorMap` step-by-step against
//! `std::vec::Vec`, `std::collections::VecDeque`, and `std::collections::HashMap`.

use std::collections::{HashMap, VecDeque};

use ichor_std::collections::{IchorMap, IchorRingBuf, IchorVec};

use crate::mutator::ByteCursor;
use crate::FuzzTarget;

pub struct StdCollectionsTarget;

impl FuzzTarget for StdCollectionsTarget {
    const NAME: &'static str = "fuzz_std_collections";

    fn run(data: &[u8]) {
        const MAX_CAP: usize = 64;
        const MAX_OPS: usize = 256;

        let mut cur = ByteCursor::new(data);

        let mut iv = IchorVec::<u8>::with_max_capacity(MAX_CAP);
        let mut rv = Vec::<u8>::new();

        let mut irb = IchorRingBuf::<u8>::with_capacity(MAX_CAP);
        let mut rrb = VecDeque::<u8>::new();

        let mut imap = IchorMap::<u8, u8>::with_max_entries(MAX_CAP);
        let mut rmap = HashMap::<u8, u8>::new();

        let ops = cur.remaining().min(MAX_OPS);
        for _ in 0..ops {
            let op = cur.next_u8();
            let a = cur.next_u8();
            let b = cur.next_u8();

            match op % 15 {
                // IchorVec operations
                0 => {
                    let res = iv.push(a);
                    if rv.len() < MAX_CAP {
                        assert!(res.is_ok());
                        rv.push(a);
                    } else {
                        assert!(res.is_err());
                    }
                }
                1 => {
                    assert_eq!(iv.pop(), rv.pop());
                }
                2 => {
                    let idx = (a as usize) % (rv.len().max(1) + 2);
                    assert_eq!(iv.get(idx), rv.get(idx));
                }
                3 => {
                    let idx = (a as usize) % (rv.len().max(1) + 2);
                    let res = iv.insert(idx, b);
                    if rv.len() < MAX_CAP && idx <= rv.len() {
                        assert!(res.is_ok());
                        rv.insert(idx, b);
                    } else {
                        assert!(res.is_err());
                    }
                }
                4 => {
                    let idx = (a as usize) % (rv.len().max(1) + 2);
                    let res = iv.remove(idx);
                    if idx < rv.len() {
                        assert_eq!(res.ok(), Some(rv.remove(idx)));
                    } else {
                        assert!(res.is_err());
                    }
                }
                5 => {
                    let idx = (a as usize) % (rv.len().max(1) + 2);
                    let res = iv.swap_remove(idx);
                    if idx < rv.len() {
                        assert_eq!(res.ok(), Some(rv.swap_remove(idx)));
                    } else {
                        assert!(res.is_err());
                    }
                }
                6 => {
                    let new_len = (a as usize) % (MAX_CAP + 4);
                    iv.truncate(new_len);
                    rv.truncate(new_len);
                }

                // IchorRingBuf operations
                7 => {
                    let res = irb.push_back(a);
                    if rrb.len() < MAX_CAP {
                        assert!(res.is_ok());
                        rrb.push_back(a);
                    } else {
                        assert!(res.is_err());
                    }
                }
                8 => {
                    let res = irb.push_front(a);
                    if rrb.len() < MAX_CAP {
                        assert!(res.is_ok());
                        rrb.push_front(a);
                    } else {
                        assert!(res.is_err());
                    }
                }
                9 => {
                    assert_eq!(irb.pop_front(), rrb.pop_front());
                }
                10 => {
                    assert_eq!(irb.pop_back(), rrb.pop_back());
                }
                11 => {
                    let idx = (a as usize) % (rrb.len().max(1) + 2);
                    assert_eq!(irb.get(idx), rrb.get(idx));
                }

                // IchorMap operations
                12 => {
                    let k = a % 96;
                    let res = imap.insert(k, b);
                    if rmap.contains_key(&k) || rmap.len() < MAX_CAP {
                        let expected = rmap.insert(k, b);
                        assert_eq!(res.ok(), Some(expected));
                    } else {
                        assert!(res.is_err());
                    }
                }
                13 => {
                    let k = a % 96;
                    assert_eq!(imap.get(&k), rmap.get(&k));
                    assert_eq!(imap.contains_key(&k), rmap.contains_key(&k));
                }
                _ => {
                    let k = a % 96;
                    assert_eq!(imap.remove(&k), rmap.remove(&k));
                }
            }

            assert_eq!(iv.as_slice(), rv.as_slice());
            assert_eq!(irb.len(), rrb.len());
            assert_eq!(imap.len(), rmap.len());
        }
    }
}
