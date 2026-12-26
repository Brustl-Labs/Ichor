#include <stdint.h>
#include <stdio.h>

static int64_t mix_c(int64_t a, int64_t b, int64_t c, int64_t d, int64_t e, int64_t f) {
    int64_t r = (a ^ b) + (c * 3) - d;
    if ((r & 1) == 0) {
        r = r + (e >> 1) + f;
    } else {
        r = r - (e & 255) + (f * 2);
    }
    return r & 2147483647LL;
}

static int64_t mix_b(int64_t a, int64_t b, int64_t c, int64_t d, int64_t e, int64_t f) {
    int64_t x = mix_c(b, c, d, e, f, a + 1);
    int64_t y = mix_c(x, a, b, c, d, e);
    return (x + y) & 2147483647LL;
}

static int64_t mix_a(int64_t a, int64_t b, int64_t c, int64_t d, int64_t e, int64_t f) {
    int64_t v = mix_b(a, b, c, d, e, f);
    if ((v & 3) == 0) {
        v = v + mix_c(v, f, e, d, c, b);
    }
    return v & 2147483647LL;
}

int main(void) {
    int64_t acc = 12345;
    int64_t i = 0;
    while (i < 10000000LL) {
        acc = mix_a(acc, i, i + 1, i + 2, i + 3, acc & 255);
        i += 1;
    }
    printf("%lld\n", (long long)acc);
    return 0;
}
