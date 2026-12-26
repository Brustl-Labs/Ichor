#include <stdint.h>
#include <stdio.h>

static int64_t lcg_checksum(int64_t iters) {
    int64_t state = 1234567;
    int64_t acc = 0;
    int64_t i = 0;
    while (i < iters) {
        state = (state * 1103515245LL + 12345LL) & 2147483647LL;
        acc = (acc + (state & 1023LL)) & 2147483647LL;
        i += 1;
    }
    return acc;
}

int main(void) {
    printf("%lld\n", (long long)lcg_checksum(50000000LL));
    return 0;
}
