// Domain 3: Lightweight concurrency & async scheduler
// Rust reference implementation using std::thread::scope + atomic work-stealing queue
// over deterministic dataset task_graph_v1.

use std::env;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

#[derive(Clone, Copy)]
struct Task {
    work_iters: i64,
    task_seed: i64,
}

fn run_task(work_iters: i64, task_seed: i64) -> i64 {
    let mut s = task_seed;
    for _ in 0..work_iters {
        s = (s * 1103515245 + 12345) & 2147483647;
    }
    s
}

fn load_tasks(path: Option<&str>) -> Vec<Task> {
    if let Some(p) = path {
        let text = fs::read_to_string(p).expect("failed to read task_graph_v1 dataset");
        let mut tasks = Vec::with_capacity(2048);
        for line in text.lines() {
            if line.is_empty() {
                continue;
            }
            let mut it = line.split_whitespace();
            let _id: i64 = it.next().unwrap().parse().unwrap();
            let work_iters: i64 = it.next().unwrap().parse().unwrap();
            let task_seed: i64 = it.next().unwrap().parse().unwrap();
            tasks.push(Task { work_iters, task_seed });
        }
        return tasks;
    }

    let mut tasks = Vec::with_capacity(2048);
    let mut state: i64 = 3003;
    for _ in 0..2048 {
        state = (state * 1103515245 + 12345) & 2147483647;
        let work_iters = 200 + (state % 1001);
        state = (state * 1103515245 + 12345) & 2147483647;
        let task_seed = state;
        tasks.push(Task { work_iters, task_seed });
    }
    tasks
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let tasks = load_tasks(args.get(1).map(|s| s.as_str()));
    let n = tasks.len();
    let next_idx = AtomicUsize::new(0);
    let num_workers = 4_usize;

    let mut partials = vec![(0_i64, 0_i64); num_workers];
    thread::scope(|s| {
        for slot in partials.iter_mut() {
            let tasks_ref = &tasks;
            let cursor = &next_idx;
            s.spawn(move || {
                let mut local_xor: i64 = 0;
                let mut local_sum: i64 = 0;
                loop {
                    let idx = cursor.fetch_add(1, Ordering::Relaxed);
                    if idx >= n {
                        break;
                    }
                    let t = tasks_ref[idx];
                    let res = run_task(t.work_iters, t.task_seed);
                    local_xor ^= res;
                    local_sum = (local_sum + (res & 65535)) & 2147483647;
                }
                *slot = (local_xor, local_sum);
            });
        }
    });

    let mut xor_acc: i64 = 0;
    let mut sum_acc: i64 = 0;
    for (lx, ls) in partials {
        xor_acc ^= lx;
        sum_acc = (sum_acc + ls) & 2147483647;
    }

    println!("{}", xor_acc);
    println!("{}", sum_acc);
}
