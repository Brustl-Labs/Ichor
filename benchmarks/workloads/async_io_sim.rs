// Async/IO workload: cooperative event-loop task-ring scheduler with buffered I/O framing.
// Identical algorithm across Ichor, Rust, Blood, and C.

fn poll_task(
    tid: usize,
    stages: &mut [i64; 256],
    budgets: &mut [i64; 256],
    accs: &mut [i64; 256],
    io_ring: &mut [i64; 1024],
    io_head: i64,
) -> i64 {
    let st = stages[tid];
    if st == 0 {
        let mut k: i64 = 0;
        let mut a = accs[tid];
        while k < 4 {
            let slot = ((io_head + k) & 1023) as usize;
            a = (a.wrapping_mul(1664525).wrapping_add(1013904223) + (tid as i64) + k) & 2147483647;
            io_ring[slot] = a;
            k += 1;
        }
        accs[tid] = a;
        stages[tid] = 1;
        return 0;
    }
    if st == 1 {
        let mut k: i64 = 0;
        let mut h = accs[tid];
        while k < 4 {
            let slot = ((io_head + k) & 1023) as usize;
            h = ((h ^ io_ring[slot]).wrapping_mul(16777619)) & 2147483647;
            k += 1;
        }
        accs[tid] = h;
        stages[tid] = 2;
        return 0;
    }
    let rem = budgets[tid] - 1;
    budgets[tid] = rem;
    if rem <= 0 {
        stages[tid] = 3;
        return 1;
    }
    stages[tid] = 0;
    0
}

fn main() {
    let mut stages = [0i64; 256];
    let mut budgets = [0i64; 256];
    let mut accs = [0i64; 256];
    let mut ready_q = [0i64; 512];
    let mut io_ring = [0i64; 1024];

    let mut total_checksum: i64 = 0;
    let mut round: i64 = 0;

    while round < 450 {
        let mut q_head: i64 = 0;
        let mut q_tail: i64 = 0;
        let mut io_head: i64 = round & 1023;

        let mut t: i64 = 0;
        while t < 256 {
            let tu = t as usize;
            stages[tu] = 0;
            budgets[tu] = 1 + ((t + round) & 3);
            accs[tu] = (t * 31 + round * 17 + 7) & 2147483647;
            ready_q[(q_tail & 511) as usize] = t;
            q_tail += 1;
            t += 1;
        }

        while q_head < q_tail {
            let tid = ready_q[(q_head & 511) as usize];
            q_head += 1;
            let done = poll_task(
                tid as usize,
                &mut stages,
                &mut budgets,
                &mut accs,
                &mut io_ring,
                io_head,
            );
            io_head = (io_head + 4) & 1023;
            if done == 0 {
                ready_q[(q_tail & 511) as usize] = tid;
                q_tail += 1;
            } else {
                total_checksum = (total_checksum + accs[tid as usize]) & 2147483647;
            }
        }
        round += 1;
    }

    println!("{}", total_checksum);
}
