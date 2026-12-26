// Domain 2: Zero-copy I/O & streaming (structured CLI log scanner & rolling checksum)
// Rust reference implementation performing zero-copy byte-slice parsing on cli_logs_v1.

use std::env;
use std::fs;

fn parse_u64_slice(bytes: &[u8]) -> i64 {
    let mut v: i64 = 0;
    for &b in bytes {
        if b >= b'0' && b <= b'9' {
            v = v * 10 + (b - b'0') as i64;
        }
    }
    v
}

fn status_from_idx(idx: i64) -> i64 {
    match idx {
        0 => 200,
        1 => 201,
        2 => 204,
        3 => 301,
        4 => 400,
        5 => 404,
        6 => 500,
        _ => 503,
    }
}

fn main() {
    let mut info_cnt: i64 = 0;
    let mut warn_cnt: i64 = 0;
    let mut err_cnt: i64 = 0;
    let mut dbg_cnt: i64 = 0;
    let mut status_5xx: i64 = 0;
    let mut total_bytes: i64 = 0;
    let mut rolling: i64 = 2166136261_i64 & 2147483647;

    let args: Vec<String> = env::args().collect();
    if args.len() > 1 {
        let data = fs::read(&args[1]).expect("failed to read cli_logs_v1 dataset");
        for line in data.split(|&b| b == b'\n') {
            if line.len() < 16 {
                continue;
            }
            let lvl: i64 = match &line[0..4] {
                b"INFO" => {
                    info_cnt += 1;
                    0
                }
                b"WARN" => {
                    warn_cnt += 1;
                    1
                }
                b"ERR " => {
                    err_cnt += 1;
                    2
                }
                _ => {
                    dbg_cnt += 1;
                    3
                }
            };
            // Zero-copy field scan: "... st=<status> sz=<bytes>"
            let mut st: i64 = 0;
            let mut sz: i64 = 0;
            for tok in line[5..].split(|&b| b == b' ') {
                if tok.starts_with(b"st=") {
                    st = parse_u64_slice(&tok[3..]);
                } else if tok.starts_with(b"sz=") {
                    sz = parse_u64_slice(&tok[3..]);
                }
            }
            if st >= 500 {
                status_5xx += 1;
            }
            total_bytes += sz;
            rolling = ((rolling ^ (lvl * 1009 + st * 31 + sz)) * 16777619) & 2147483647;
        }
    } else {
        let mut state: i64 = 2002;
        for _ in 0..150_000 {
            state = (state * 1103515245 + 12345) & 2147483647;
            let lvl = state & 3;
            state = (state * 1103515245 + 12345) & 2147483647;
            let st = status_from_idx(state & 7);
            state = (state * 1103515245 + 12345) & 2147483647;
            let sz = (state % 4096) + 64;
            match lvl {
                0 => info_cnt += 1,
                1 => warn_cnt += 1,
                2 => err_cnt += 1,
                _ => dbg_cnt += 1,
            }
            if st >= 500 {
                status_5xx += 1;
            }
            total_bytes += sz;
            rolling = ((rolling ^ (lvl * 1009 + st * 31 + sz)) * 16777619) & 2147483647;
        }
    }

    println!("{}", info_cnt);
    println!("{}", warn_cnt);
    println!("{}", err_cnt);
    println!("{}", dbg_cnt);
    println!("{}", status_5xx);
    println!("{}", total_bytes);
    println!("{}", rolling);
}
