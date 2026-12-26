fn sieve_once() -> i64 {
    let mut is_prime = [1i64; 10000];
    is_prime[0] = 0;
    is_prime[1] = 0;
    let mut p = 2usize;
    while p * p < 10000 {
        if is_prime[p] == 1 {
            let mut m = p * p;
            while m < 10000 {
                is_prime[m] = 0;
                m += p;
            }
        }
        p += 1;
    }
    let mut count = 0i64;
    let mut i = 0usize;
    while i < 10000 {
        count += is_prime[i];
        i += 1;
    }
    return count;
}

fn main() {
    let mut total = 0i64;
    let mut iter: i64 = 0;
    while iter < 1500 {
        total += sieve_once();
        iter += 1;
    }
    println!("{}", total);
}
