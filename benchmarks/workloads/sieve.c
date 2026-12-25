#include <stdint.h>
#include <stdio.h>

static int64_t sieve_once(void) {
    int64_t is_prime[10000];
    for (int i = 0; i < 10000; ++i) {
        is_prime[i] = 1;
    }
    is_prime[0] = 0;
    is_prime[1] = 0;
    for (int64_t p = 2; p * p < 10000; ++p) {
        if (is_prime[p] == 1) {
            for (int64_t m = p * p; m < 10000; m += p) {
                is_prime[m] = 0;
            }
        }
    }
    int64_t count = 0;
    for (int i = 0; i < 10000; ++i) {
        count += is_prime[i];
    }
    return count;
}

int main(void) {
    int64_t total = 0;
    for (int iter = 0; iter < 1500; ++iter) {
        total += sieve_once();
    }
    printf("%lld\n", (long long)total);
    return 0;
}
