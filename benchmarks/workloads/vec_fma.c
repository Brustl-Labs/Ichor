#include <stdint.h>
#include <stdio.h>

typedef struct {
    int64_t len;
    double data[4096];
} Vec4096;

static void init_arrays(double *restrict a, double *restrict b) {
    for (int64_t i = 0; i < 4096; ++i) {
        a[i] = (double)((i & 7) + 1) * 0.25;
        b[i] = (double)((i & 3) + 1) * 0.5;
    }
}

static void fma_accum(const double *a, const double *b, double *restrict out, double scale) {
    for (int64_t i = 0; i < 4096; ++i) {
        out[i] = out[i] + a[i] * b[i] * scale;
    }
}

static double dot_reduce(const double *a, const double *b) {
    double acc = 0.0;
    for (int64_t i = 0; i < 4096; ++i) {
        acc = acc + a[i] * b[i];
    }
    return acc;
}

int main(void) {
    Vec4096 va;
    Vec4096 vb;
    Vec4096 vc;
    va.len = 4096;
    vb.len = 4096;
    vc.len = 4096;
    for (int64_t i = 0; i < 4096; ++i) {
        va.data[i] = 0.0;
        vb.data[i] = 0.0;
        vc.data[i] = 0.0;
    }
    init_arrays(va.data, vb.data);

    for (int64_t step = 0; step < 20000; ++step) {
        fma_accum(va.data, vb.data, vc.data, 0.125);
    }

    double total = dot_reduce(va.data, vc.data);
    printf("%lld\n", (long long)((int64_t)total + (va.len - vb.len)));
    return 0;
}
