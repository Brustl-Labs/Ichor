fn lcg_checksum(iters: i64) -> i64 {
    let mut state: i64 = 1234567;
    let mut acc: i64 = 0;
    let mut i: i64 = 0;
    while i < iters {
        state = (state * 1103515245 + 12345) & 2147483647;
        acc = (acc + (state & 1023)) & 2147483647;
        i += 1;
    }
    return acc;
}

fn main() {
    println!("{}", lcg_checksum(50000000));
}
