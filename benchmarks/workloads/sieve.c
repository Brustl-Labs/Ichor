#include <stdint.h>
#include <stdio.h>

static int64_t sieve_once(void) {
    int64_t is_prime[10000];
    int64_t init_i = 0;
    while (init_i < 10000) {
        is_prime[init_i] = 1;
        init_i += 1;
    }
    is_prime[0] = 0;
    is_prime[1] = 0;
    int64_t p = 2;
    while (p * p < 10000) {
        if (is_prime[p] == 1) {
            int64_t m = p * p;
            while (m < 10000) {
                is_prime[m] = 0;
                m += p;
            }
        }
        p += 1;
    }
    int64_t count = 0;
    int64_t i = 0;
    while (i < 10000) {
        count += is_prime[i];
        i += 1;
    }
    return count;
}

int main(void) {
    int64_t total = 0;
    int64_t iter = 0;
    while (iter < 1500) {
        total += sieve_once();
        iter += 1;
    }
    printf("%lld\n", (long long)total);
    return 0;
}
