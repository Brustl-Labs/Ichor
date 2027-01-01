#include <stdint.h>
#include <stdio.h>

static int64_t poll_task(
    int64_t tid,
    int64_t *stages,
    int64_t *budgets,
    int64_t *accs,
    int64_t *io_ring,
    int64_t io_head
) {
    int64_t st = stages[tid];
    if (st == 0) {
        int64_t a = accs[tid];
        for (int64_t k = 0; k < 4; k++) {
            int64_t slot = (io_head + k) & 1023;
            a = (a * 1664525LL + 1013904223LL + tid + k) & 2147483647LL;
            io_ring[slot] = a;
        }
        accs[tid] = a;
        stages[tid] = 1;
        return 0;
    }
    if (st == 1) {
        int64_t h = accs[tid];
        for (int64_t k = 0; k < 4; k++) {
            int64_t slot = (io_head + k) & 1023;
            h = ((h ^ io_ring[slot]) * 16777619LL) & 2147483647LL;
        }
        accs[tid] = h;
        stages[tid] = 2;
        return 0;
    }
    int64_t rem = budgets[tid] - 1;
    budgets[tid] = rem;
    if (rem <= 0) {
        stages[tid] = 3;
        return 1;
    }
    stages[tid] = 0;
    return 0;
}

int main(void) {
    static int64_t stages[256];
    static int64_t budgets[256];
    static int64_t accs[256];
    static int64_t ready_q[512];
    static int64_t io_ring[1024];

    int64_t total_checksum = 0;
    for (int64_t round = 0; round < 450; round++) {
        int64_t q_head = 0;
        int64_t q_tail = 0;
        int64_t io_head = round & 1023;

        for (int64_t t = 0; t < 256; t++) {
            stages[t] = 0;
            budgets[t] = 1 + ((t + round) & 3);
            accs[t] = (t * 31 + round * 17 + 7) & 2147483647LL;
            ready_q[q_tail & 511] = t;
            q_tail++;
        }

        while (q_head < q_tail) {
            int64_t tid = ready_q[q_head & 511];
            q_head++;
            int64_t done = poll_task(tid, stages, budgets, accs, io_ring, io_head);
            io_head = (io_head + 4) & 1023;
            if (done == 0) {
                ready_q[q_tail & 511] = tid;
                q_tail++;
            } else {
                total_checksum = (total_checksum + accs[tid]) & 2147483647LL;
            }
        }
    }

    printf("%lld\n", (long long)total_checksum);
    return 0;
}
