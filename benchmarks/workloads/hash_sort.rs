// Collections workload: open-addressing hash map + deduplication + in-place heapsort.
// Identical algorithm across Ichor, Rust, Blood, and C.

fn hash_insert(keys: &mut [i64; 2048], vals: &mut [i64; 2048], key: i64, val: i64) {
    let mut idx = ((key.wrapping_mul(2654435761)) >> 12) & 2047;
    let mut probes: i64 = 0;
    while probes < 2048 {
        let cur = keys[idx as usize];
        if cur == -1 {
            keys[idx as usize] = key;
            vals[idx as usize] = val;
            return;
        }
        if cur == key {
            vals[idx as usize] = (vals[idx as usize] + val) & 2147483647;
            return;
        }
        idx = (idx + 1) & 2047;
        probes += 1;
    }
}

fn sift_down(arr: &mut [i64; 2048], start: i64, end: i64) {
    let mut root = start;
    while (root * 2 + 1) <= end {
        let left = root * 2 + 1;
        let mut swap = root;
        if arr[swap as usize] < arr[left as usize] {
            swap = left;
        }
        if (left + 1) <= end && arr[swap as usize] < arr[(left + 1) as usize] {
            swap = left + 1;
        }
        if swap == root {
            return;
        }
        arr.swap(root as usize, swap as usize);
        root = swap;
    }
}

fn heapsort(arr: &mut [i64; 2048], n: i64) {
    if n <= 1 {
        return;
    }
    let mut start = (n - 2) / 2;
    while start >= 0 {
        sift_down(arr, start, n - 1);
        start -= 1;
    }
    let mut end = n - 1;
    while end > 0 {
        arr.swap(0, end as usize);
        end -= 1;
        sift_down(arr, 0, end);
    }
}

fn main() {
    let mut keys = [-1i64; 2048];
    let mut vals = [0i64; 2048];
    let mut sorted = [0i64; 2048];

    let mut rng: i64 = 123456789;
    let mut checksum: i64 = 0;
    let mut round: i64 = 0;

    while round < 400 {
        let mut i: usize = 0;
        while i < 2048 {
            keys[i] = -1;
            vals[i] = 0;
            i += 1;
        }

        let mut ins: i64 = 0;
        while ins < 1400 {
            rng = (rng.wrapping_mul(1103515245).wrapping_add(12345)) & 2147483647;
            let k = rng & 1023;
            rng = (rng.wrapping_mul(1103515245).wrapping_add(12345)) & 2147483647;
            let v = (rng & 65535) + 1;
            hash_insert(&mut keys, &mut vals, k, v);
            ins += 1;
        }

        let mut n: i64 = 0;
        let mut j: usize = 0;
        while j < 2048 {
            if keys[j] != -1 {
                sorted[n as usize] = vals[j];
                n += 1;
            }
            j += 1;
        }

        heapsort(&mut sorted, n);

        if n > 0 {
            let mid = (n / 2) as usize;
            checksum = (checksum + sorted[0] + sorted[mid] * 3 + sorted[(n - 1) as usize] * 7 + n)
                & 2147483647;
        }
        round += 1;
    }

    println!("{}", checksum);
}
