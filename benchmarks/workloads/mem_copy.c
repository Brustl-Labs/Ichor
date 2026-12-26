#include <stdint.h>
#include <stdio.h>

static void copy_buf(int64_t *restrict dst, const int64_t *restrict src) {
    int64_t i = 0;
    while (i < 8192) {
        dst[i] = src[i];
        i += 1;
    }
}

static int64_t checksum_buf(const int64_t *buf) {
    int64_t sum = 0;
    int64_t i = 0;
    while (i < 8192) {
        sum = (sum + buf[i]) & 2147483647LL;
        i += 1;
    }
    return sum;
}

int main(void) {
    int64_t a[8192];
    int64_t b[8192];
    int64_t i = 0;
    while (i < 8192) {
        a[i] = (i * 31 + 17) & 65535;
        b[i] = 0;
        i += 1;
    }

    int64_t acc = 0;
    int64_t iter = 0;
    while (iter < 8000) {
        int64_t idx1 = iter & 8191;
        a[idx1] = (a[idx1] + iter) & 65535;
        copy_buf(b, a);
        int64_t idx2 = (iter + 7) & 8191;
        b[idx2] = (b[idx2] ^ 255) & 65535;
        copy_buf(a, b);
        acc = (acc + a[idx1]) & 2147483647LL;
        iter += 1;
    }

    acc = (acc + checksum_buf(a)) & 2147483647LL;
    printf("%lld\n", (long long)acc);
    return 0;
}
