// Domain 1: Data structures & aggregation using Rust `std::collections::HashMap` and `Vec`.
// Parity target for `bench/workloads/collections_hash_agg/main.ichor` over `stations_1brc_v1`.

use std::collections::HashMap;
use std::env;
use std::fs;

fn parse_i64_range(bytes: &[u8], start: usize, end: usize) -> i64 {
    let mut i = start;
    let mut neg = false;
    if i < end && bytes[i] == b'-' {
        neg = true;
        i += 1;
    }
    let mut val: i64 = 0;
    while i < end {
        let b = bytes[i];
        if b >= b'0' && b <= b'9' {
            val = val * 10 + (b - b'0') as i64;
        }
        i += 1;
    }
    if neg { -val } else { val }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let path = args.get(1).expect("usage: collections_hash_agg <dataset>");
    let data = fs::read(path).expect("failed to read stations_1brc_v1 dataset");

    let mut station_map: HashMap<i64, usize> = HashMap::with_capacity(512);
    let mut counts: Vec<i64> = Vec::with_capacity(256);
    let mut sums: Vec<i64> = Vec::with_capacity(256);
    let mut mins: Vec<i64> = Vec::with_capacity(256);
    let mut maxs: Vec<i64> = Vec::with_capacity(256);

    let mut pos = 0;
    let total_len = data.len();
    while pos < total_len {
        let line_start = pos;
        let mut semi: Option<usize> = None;
        while pos < total_len && data[pos] != b'\n' {
            if data[pos] == b';' && semi.is_none() {
                semi = Some(pos);
            }
            pos += 1;
        }
        let line_end = pos;
        if pos < total_len && data[pos] == b'\n' {
            pos += 1;
        }
        if let Some(s) = semi {
            if s > line_start + 1 && s < line_end {
                let station = parse_i64_range(&data, line_start + 1, s);
                let temp = parse_i64_range(&data, s + 1, line_end);
                if let Some(&idx) = station_map.get(&station) {
                    counts[idx] += 1;
                    sums[idx] += temp;
                    if temp < mins[idx] {
                        mins[idx] = temp;
                    }
                    if temp > maxs[idx] {
                        maxs[idx] = temp;
                    }
                } else {
                    let idx = counts.len();
                    counts.push(1);
                    sums.push(temp);
                    mins.push(temp);
                    maxs.push(temp);
                    station_map.insert(station, idx);
                }
            }
        }
    }

    let mut entries: Vec<(i64, usize)> = station_map.into_iter().collect();
    entries.sort_unstable_by_key(|&(k, _)| k);

    let mut checksum: i64 = 0;
    for &(k, idx) in &entries {
        let entry_val = (k * 31
            + counts[idx] * 17
            + (mins[idx] + 500) * 13
            + (maxs[idx] + 500) * 7
            + (sums[idx] & 65535))
            & 2147483647;
        checksum = ((checksum * 33) + entry_val) & 2147483647;
    }

    println!("{}", entries.len());
    println!("{}", checksum);
}
