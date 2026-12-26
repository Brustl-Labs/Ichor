#include <stdint.h>
#include <stdio.h>

static int64_t branch_kernel(int64_t iters) {
    int64_t x = 987654321;
    int64_t acc = 0;
    int64_t i = 0;
    while (i < iters) {
        x = (x * 1664525LL + 1013904223LL) & 2147483647LL;
        int64_t tag = x & 7;
        if (tag == 0) {
            acc = acc + (x >> 3);
        } else {
            if (tag == 1) {
                acc = acc - (x >> 4);
            } else {
                if (tag == 2) {
                    acc = acc ^ (x * 3);
                } else {
                    if (tag < 5) {
                        acc = acc + (x & 255) - 128;
                    } else {
                        if ((x & 8) != 0) {
                            acc = acc + (tag * 17);
                        } else {
                            acc = acc - (tag * 13);
                        }
                    }
                }
            }
        }
        acc = acc & 2147483647LL;
        i += 1;
    }
    return acc;
}

int main(void) {
    printf("%lld\n", (long long)branch_kernel(30000000LL));
    return 0;
}
