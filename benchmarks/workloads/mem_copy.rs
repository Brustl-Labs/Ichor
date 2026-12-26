fn copy_buf(dst: &mut [i64; 8192], src: &[i64; 8192]) {
    let mut i: usize = 0;
    while i < 8192 {
        dst[i] = src[i];
        i += 1;
    }
}

fn checksum_buf(buf: &[i64; 8192]) -> i64 {
    let mut sum: i64 = 0;
    let mut i: usize = 0;
    while i < 8192 {
        sum = (sum + buf[i]) & 2147483647;
        i += 1;
    }
    return sum;
}

fn main() {
    let mut a = [0i64; 8192];
    let mut b = [0i64; 8192];
    let mut i: usize = 0;
    while i < 8192 {
        a[i] = ((i as i64) * 31 + 17) & 65535;
        i += 1;
    }

    let mut acc: i64 = 0;
    let mut iter: i64 = 0;
    while iter < 8000 {
        let idx1 = (iter & 8191) as usize;
        a[idx1] = (a[idx1] + iter) & 65535;
        copy_buf(&mut b, &a);
        let idx2 = ((iter + 7) & 8191) as usize;
        b[idx2] = (b[idx2] ^ 255) & 65535;
        copy_buf(&mut a, &b);
        acc = (acc + a[idx1]) & 2147483647;
        iter += 1;
    }

    acc = (acc + checksum_buf(&a)) & 2147483647;
    println!("{}", acc);
}
