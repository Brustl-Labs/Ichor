// Domain 4: Memory allocation & data access throughput (arena allocation + tree traversal)
// Rust reference implementation reading deterministic dataset arena_graph_v1.

use std::env;
use std::fs;

fn main() {
    let mut left = [-1_i64; 4096];
    let mut right = [-1_i64; 4096];
    let mut weight = [0_i64; 4096];
    let mut subtree = [0_i64; 4096];
    let mut stack = [0_usize; 4096];

    for i in 0..4096_usize {
        let l = 2 * i + 1;
        let r = 2 * i + 2;
        if l < 4096 {
            left[i] = l as i64;
        }
        if r < 4096 {
            right[i] = r as i64;
        }
    }

    let args: Vec<String> = env::args().collect();
    if args.len() > 1 {
        let text = fs::read_to_string(&args[1]).expect("failed to read arena_graph_v1 dataset");
        for line in text.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut it = line.split_whitespace();
            let node_id: usize = it.next().unwrap().parse().unwrap();
            let _parent: i64 = it.next().unwrap().parse().unwrap();
            let w: i64 = it.next().unwrap().parse().unwrap();
            weight[node_id] = w;
        }
    } else {
        let mut state: i64 = 4004;
        for i in 0..4096_usize {
            state = (state * 1103515245 + 12345) & 2147483647;
            weight[i] = (state % 1024) + 1;
        }
    }

    let mut total_checksum: i64 = 0;
    for round in 0..60_i64 {
        let mut idx: isize = 4095;
        while idx >= 0 {
            let u = idx as usize;
            let mut s = (weight[u] + round) & 1023;
            let l = left[u];
            let r = right[u];
            if l != -1 {
                s = (s + subtree[l as usize]) & 2147483647;
            }
            if r != -1 {
                s = (s + subtree[r as usize]) & 2147483647;
            }
            subtree[u] = s;
            idx -= 1;
        }

        let mut sp: usize = 1;
        stack[0] = 0;
        let mut round_acc: i64 = 0;
        while sp > 0 {
            sp -= 1;
            let cur = stack[sp];
            round_acc = ((round_acc * 31) + (subtree[cur] & 65535)) & 2147483647;
            let r = right[cur];
            let l = left[cur];
            if r != -1 {
                stack[sp] = r as usize;
                sp += 1;
            }
            if l != -1 {
                stack[sp] = l as usize;
                sp += 1;
            }
        }
        total_checksum = (total_checksum ^ round_acc) & 2147483647;
    }

    println!("{}", subtree[0]);
    println!("{}", total_checksum);
}
