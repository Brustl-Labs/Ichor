// Domain 2: Zero-copy I/O & streaming (structured NDJSON record stream parser)
// Rust reference implementation reading deterministic dataset json_events_v1 from disk.

use std::env;
use std::fs;
use std::process;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        process::exit(1);
    }
    let data = match fs::read(&args[1]) {
        Ok(b) => b,
        Err(_) => process::exit(1),
    };

    let total_len = data.len();
    let mut pos: usize = 0;
    let mut records: i64 = 0;
    let mut ok_count: i64 = 0;
    let mut acc: i64 = 0;

    while pos < total_len {
        while pos < total_len && data[pos] != 123 {
            pos += 1;
        }
        if pos >= total_len {
            break;
        }
        pos += 1;

        let mut rec_id: i64 = 0;
        let mut rec_val: i64 = 0;
        let mut rec_ok: i64 = 0;

        while pos < total_len {
            let c = data[pos];
            if c == 125 {
                pos += 1;
                break;
            }
            if c == 44 || c == 32 || c == 10 || c == 13 {
                pos += 1;
                continue;
            }
            let mut key_hash: i64 = 0;
            if c == 34 {
                pos += 1;
                while pos < total_len {
                    let kc = data[pos];
                    if kc == 34 {
                        pos += 1;
                        break;
                    }
                    key_hash = (key_hash * 31 + (kc as i64)) & 2147483647;
                    pos += 1;
                }
            }
            while pos < total_len && data[pos] != 58 {
                pos += 1;
            }
            if pos < total_len && data[pos] == 58 {
                pos += 1;
            }
            let mut num: i64 = 0;
            while pos < total_len {
                let dc = data[pos];
                if (48..=57).contains(&dc) {
                    num = num * 10 + ((dc - 48) as i64);
                    pos += 1;
                } else {
                    break;
                }
            }
            if key_hash == 3355 {
                rec_id = num;
            } else if key_hash == 118 {
                rec_val = num;
            } else if key_hash == 3548 {
                rec_ok = num;
            }
        }

        if rec_ok == 1 {
            ok_count += 1;
            acc = (acc + rec_id * 13 + rec_val * 7) & 2147483647;
        } else {
            acc = (acc + rec_val) & 2147483647;
        }
        records += 1;
    }

    println!("{}", records);
    println!("{}", ok_count);
    println!("{}", acc);
}
