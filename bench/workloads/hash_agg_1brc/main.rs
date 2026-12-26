// Domain 1: Data structures & aggregation (1BRC-style open-addressing hash table + sort)
// Rust reference implementation reading deterministic dataset stations_1brc_v1.

use std::env;
use std::fs;

fn hash_insert(
    keys: &mut [i64; 512],
    counts: &mut [i64; 512],
    sums: &mut [i64; 512],
    mins: &mut [i64; 512],
    maxs: &mut [i64; 512],
    station: i64,
    temp: i64,
) {
    let mut slot: usize = (((station.wrapping_mul(2654435761)) >> 23) & 511) as usize;
    loop {
        let cur = keys[slot];
        if cur == -1 {
            keys[slot] = station;
            counts[slot] = 1;
            sums[slot] = temp;
            mins[slot] = temp;
            maxs[slot] = temp;
            break;
        } else if cur == station {
            counts[slot] += 1;
            sums[slot] += temp;
            if temp < mins[slot] {
                mins[slot] = temp;
            }
            if temp > maxs[slot] {
                maxs[slot] = temp;
            }
            break;
        } else {
            slot = (slot + 1) & 511;
        }
    }
}

fn parse_i64(bytes: &[u8]) -> i64 {
    let mut neg = false;
    let mut i = 0;
    if !bytes.is_empty() && bytes[0] == b'-' {
        neg = true;
        i = 1;
    }
    let mut val: i64 = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b >= b'0' && b <= b'9' {
            val = val * 10 + (b - b'0') as i64;
        }
        i += 1;
    }
    if neg { -val } else { val }
}

fn main() {
    let mut keys = [-1_i64; 512];
    let mut counts = [0_i64; 512];
    let mut sums = [0_i64; 512];
    let mut mins = [0_i64; 512];
    let mut maxs = [0_i64; 512];

    let args: Vec<String> = env::args().collect();
    if args.len() > 1 {
        let data = fs::read(&args[1]).expect("failed to read stations_1brc_v1 dataset");
        for line in data.split(|&b| b == b'\n') {
            if line.is_empty() {
                continue;
            }
            if let Some(semi) = line.iter().position(|&b| b == b';') {
                // Format: S###;<temp>
                let station = parse_i64(&line[1..semi]);
                let temp = parse_i64(&line[semi + 1..]);
                hash_insert(&mut keys, &mut counts, &mut sums, &mut mins, &mut maxs, station, temp);
            }
        }
    } else {
        let mut state: i64 = 1001;
        for _ in 0..200_000 {
            state = (state * 1103515245 + 12345) & 2147483647;
            let station = state % 256;
            state = (state * 1103515245 + 12345) & 2147483647;
            let temp = (state % 1000) - 500;
            hash_insert(&mut keys, &mut counts, &mut sums, &mut mins, &mut maxs, station, temp);
        }
    }

    let mut s_keys = [0_i64; 256];
    let mut s_idx = [0_usize; 256];
    let mut n: usize = 0;
    for slot in 0..512 {
        if keys[slot] != -1 {
            let k = keys[slot];
            let mut pos = n;
            while pos > 0 && s_keys[pos - 1] > k {
                s_keys[pos] = s_keys[pos - 1];
                s_idx[pos] = s_idx[pos - 1];
                pos -= 1;
            }
            s_keys[pos] = k;
            s_idx[pos] = slot;
            n += 1;
        }
    }

    let mut checksum: i64 = 0;
    for j in 0..n {
        let idx = s_idx[j];
        let entry_val = (s_keys[j] * 31
            + counts[idx] * 17
            + (mins[idx] + 500) * 13
            + (maxs[idx] + 500) * 7
            + (sums[idx] & 65535))
            & 2147483647;
        checksum = ((checksum * 33) + entry_val) & 2147483647;
    }
    println!("{}", n);
    println!("{}", checksum);
}
