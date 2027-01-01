// Parsing workload: deterministic JSON record stream tokenizer and parser.
// Identical algorithm across Ichor, Rust, Blood, and C.

fn write_record(buf: &mut [i64; 4096], off: usize, id: i64, val: i64, ok: i64) -> usize {
    buf[off] = 123;
    buf[off + 1] = 34;
    buf[off + 2] = 105;
    buf[off + 3] = 100;
    buf[off + 4] = 34;
    buf[off + 5] = 58;
    buf[off + 6] = 48 + ((id / 100) % 10);
    buf[off + 7] = 48 + ((id / 10) % 10);
    buf[off + 8] = 48 + (id % 10);
    buf[off + 9] = 44;
    buf[off + 10] = 34;
    buf[off + 11] = 118;
    buf[off + 12] = 34;
    buf[off + 13] = 58;
    buf[off + 14] = 48 + ((val / 100) % 10);
    buf[off + 15] = 48 + ((val / 10) % 10);
    buf[off + 16] = 48 + (val % 10);
    buf[off + 17] = 44;
    buf[off + 18] = 34;
    buf[off + 19] = 111;
    buf[off + 20] = 107;
    buf[off + 21] = 34;
    buf[off + 22] = 58;
    buf[off + 23] = 48 + (ok & 1);
    buf[off + 24] = 125;
    buf[off + 25] = 10;
    off + 26
}

fn parse_stream(buf: &[i64; 4096], len: usize) -> i64 {
    let mut pos: usize = 0;
    let mut acc: i64 = 0;
    let mut records: i64 = 0;

    while pos < len {
        while pos < len {
            let c = buf[pos];
            if c == 123 {
                pos += 1;
                break;
            }
            pos += 1;
        }
        if pos >= len {
            break;
        }

        let mut rec_id: i64 = 0;
        let mut rec_val: i64 = 0;
        let mut rec_ok: i64 = 0;

        while pos < len {
            let c = buf[pos];
            if c == 125 {
                pos += 1;
                break;
            }
            if c == 44 || c == 32 || c == 10 {
                pos += 1;
                continue;
            }
            let mut key_hash: i64 = 0;
            if buf[pos] == 34 {
                pos += 1;
                while pos < len {
                    let kc = buf[pos];
                    if kc == 34 {
                        pos += 1;
                        break;
                    }
                    key_hash = (key_hash * 31 + kc) & 2147483647;
                    pos += 1;
                }
            }
            while pos < len && buf[pos] != 58 {
                pos += 1;
            }
            if pos < len && buf[pos] == 58 {
                pos += 1;
            }
            let mut num: i64 = 0;
            while pos < len {
                let dc = buf[pos];
                if (48..=57).contains(&dc) {
                    num = num * 10 + (dc - 48);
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
            acc = (acc + rec_id * 13 + rec_val * 7) & 2147483647;
        } else {
            acc = (acc + rec_val) & 2147483647;
        }
        records += 1;
    }

    (acc + records * 17) & 2147483647
}

fn main() {
    let mut buf = [0i64; 4096];
    let mut off: usize = 0;
    let mut r: i64 = 0;
    while r < 150 {
        let id = (r * 7 + 11) % 1000;
        let val = (r * 29 + 5) % 1000;
        let ok = r & 1;
        off = write_record(&mut buf, off, id, val, ok);
        r += 1;
    }
    let stream_len = off;

    let mut total: i64 = 0;
    let mut iter: i64 = 0;
    while iter < 1200 {
        let rec_idx = (iter % 150) as usize;
        buf[rec_idx * 26 + 16] = 48 + (iter % 10);
        let h = parse_stream(&buf, stream_len);
        total = (total + h) & 2147483647;
        iter += 1;
    }

    println!("{}", total);
}
