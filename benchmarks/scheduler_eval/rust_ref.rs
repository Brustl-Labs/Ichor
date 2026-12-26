// benchmarks/scheduler_eval/rust_ref.rs
// Zero-dependency Rust multi-core reference for head-to-head comparison with Ichor's
// `scheduler_eval.ichor` across core task spawn/join, channel ping-pong, MPMC throughput,
// atomic contention, barrier synchronization, and 10k lightweight tasks.

use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Barrier};
use std::thread;
use std::time::Instant;

fn main() {
    // w1: 4,000 lightweight tasks distributed across 4 workers
    let t1 = Instant::now();
    let cursor = AtomicUsize::new(0);
    let mut total1: i64 = 0;
    let mut partials = [0i64; 4];
    thread::scope(|s| {
        for slot in partials.iter_mut() {
            let cur = &cursor;
            s.spawn(move || {
                let mut acc = 0i64;
                loop {
                    let i = cur.fetch_add(1, Ordering::Relaxed);
                    if i >= 4000 { break; }
                    acc += ((i as i64) * 3 + 1) & 1023;
                }
                *slot = acc;
            });
        }
    });
    for p in partials { total1 += p; }
    let w1_ns = t1.elapsed().as_nanos() as i64;
    assert!(total1 > 0);

    // w4: Bounded channel ping-pong (2,000 round-trips)
    let (tx_ping, rx_ping) = mpsc::sync_channel::<i64>(1);
    let (tx_pong, rx_pong) = mpsc::sync_channel::<i64>(1);
    let t4 = Instant::now();
    let pong_handle = thread::spawn(move || {
        for _ in 0..2000 {
            let v = rx_ping.recv().unwrap();
            tx_pong.send(v + 1).unwrap();
        }
    });
    for r in 0..2000i64 {
        tx_ping.send(r).unwrap();
        let v = rx_pong.recv().unwrap();
        assert_eq!(v, r + 1);
    }
    pong_handle.join().unwrap();
    let w4_ns = t4.elapsed().as_nanos() as i64;

    // w6: 4P x 2000 -> 1M/4C channel throughput (8,000 msgs)
    let (tx6, rx6) = mpsc::sync_channel::<i64>(64);
    let t6 = Instant::now();
    let mut sum6 = 0i64;
    thread::scope(|s| {
        for _ in 0..4 {
            let txc = tx6.clone();
            s.spawn(move || {
                for i in 0..2000i64 {
                    txc.send(i + 1).unwrap();
                }
            });
        }
        drop(tx6);
        for v in rx6 {
            sum6 += v;
        }
    });
    let w6_ns = t6.elapsed().as_nanos() as i64;
    assert!(sum6 > 0);

    // w7: Atomic contention (8 tasks x 10,000 = 80,000)
    let atom = Arc::new(AtomicI64::new(0));
    let t7 = Instant::now();
    thread::scope(|s| {
        for _ in 0..8 {
            let a = Arc::clone(&atom);
            s.spawn(move || {
                for _ in 0..10000 {
                    a.fetch_add(1, Ordering::AcqRel);
                }
            });
        }
    });
    let w7_ns = t7.elapsed().as_nanos() as i64;
    assert_eq!(atom.load(Ordering::SeqCst), 80000);

    // w8: Barrier 4 workers x 25 phases
    let bar = Arc::new(Barrier::new(4));
    let t8 = Instant::now();
    thread::scope(|s| {
        for _ in 0..4 {
            let b = Arc::clone(&bar);
            s.spawn(move || {
                for _ in 0..25 {
                    b.wait();
                }
            });
        }
    });
    let w8_ns = t8.elapsed().as_nanos() as i64;

    println!("{}", w1_ns);
    println!("{}", w4_ns);
    println!("{}", w6_ns);
    println!("{}", w7_ns);
    println!("{}", w8_ns);
}
