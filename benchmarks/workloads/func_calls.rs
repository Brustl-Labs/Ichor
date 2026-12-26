fn mix_c(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64) -> i64 {
    let mut r = (a ^ b).wrapping_add(c.wrapping_mul(3)).wrapping_sub(d);
    if (r & 1) == 0 {
        r = r.wrapping_add(e >> 1).wrapping_add(f);
    } else {
        r = r.wrapping_sub(e & 255).wrapping_add(f.wrapping_mul(2));
    }
    return r & 2147483647;
}

fn mix_b(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64) -> i64 {
    let x = mix_c(b, c, d, e, f, a.wrapping_add(1));
    let y = mix_c(x, a, b, c, d, e);
    return x.wrapping_add(y) & 2147483647;
}

fn mix_a(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64) -> i64 {
    let mut v = mix_b(a, b, c, d, e, f);
    if (v & 3) == 0 {
        v = v.wrapping_add(mix_c(v, f, e, d, c, b));
    }
    return v & 2147483647;
}

fn main() {
    let mut acc: i64 = 12345;
    let mut i: i64 = 0;
    while i < 10000000 {
        acc = mix_a(acc, i, i + 1, i + 2, i + 3, acc & 255);
        i += 1;
    }
    println!("{}", acc);
}
