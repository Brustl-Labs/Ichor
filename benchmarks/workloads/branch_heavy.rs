fn branch_kernel(iters: i64) -> i64 {
    let mut x: i64 = 987654321;
    let mut acc: i64 = 0;
    let mut i: i64 = 0;
    while i < iters {
        x = (x.wrapping_mul(1664525).wrapping_add(1013904223)) & 2147483647;
        let tag = x & 7;
        if tag == 0 {
            acc = acc.wrapping_add(x >> 3);
        } else {
            if tag == 1 {
                acc = acc.wrapping_sub(x >> 4);
            } else {
                if tag == 2 {
                    acc = acc ^ x.wrapping_mul(3);
                } else {
                    if tag < 5 {
                        acc = acc.wrapping_add(x & 255).wrapping_sub(128);
                    } else {
                        if (x & 8) != 0 {
                            acc = acc.wrapping_add(tag * 17);
                        } else {
                            acc = acc.wrapping_sub(tag * 13);
                        }
                    }
                }
            }
        }
        acc = acc & 2147483647;
        i += 1;
    }
    return acc;
}

fn main() {
    println!("{}", branch_kernel(30000000));
}
