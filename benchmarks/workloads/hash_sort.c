#include <stdint.h>
#include <stdio.h>

static void hash_insert(int64_t *keys, int64_t *vals, int64_t key, int64_t val) {
    int64_t idx = ((key * 2654435761LL) >> 12) & 2047;
    for (int64_t probes = 0; probes < 2048; probes++) {
        int64_t cur = keys[idx];
        if (cur == -1) {
            keys[idx] = key;
            vals[idx] = val;
            return;
        }
        if (cur == key) {
            vals[idx] = (vals[idx] + val) & 2147483647LL;
            return;
        }
        idx = (idx + 1) & 2047;
    }
}

static void sift_down(int64_t *arr, int64_t start, int64_t end) {
    int64_t root = start;
    while ((root * 2 + 1) <= end) {
        int64_t left = root * 2 + 1;
        int64_t swap = root;
        if (arr[swap] < arr[left]) {
            swap = left;
        }
        if ((left + 1) <= end && arr[swap] < arr[left + 1]) {
            swap = left + 1;
        }
        if (swap == root) {
            return;
        }
        int64_t tmp = arr[root];
        arr[root] = arr[swap];
        arr[swap] = tmp;
        root = swap;
    }
}

static void heapsort(int64_t *arr, int64_t n) {
    if (n <= 1) return;
    for (int64_t start = (n - 2) / 2; start >= 0; start--) {
        sift_down(arr, start, n - 1);
    }
    for (int64_t end = n - 1; end > 0; end--) {
        int64_t tmp = arr[end];
        arr[end] = arr[0];
        arr[0] = tmp;
        sift_down(arr, 0, end - 1);
    }
}

int main(void) {
    static int64_t keys[2048];
    static int64_t vals[2048];
    static int64_t sorted[2048];

    int64_t rng = 123456789LL;
    int64_t checksum = 0;

    for (int64_t round = 0; round < 400; round++) {
        for (int64_t i = 0; i < 2048; i++) {
            keys[i] = -1;
            vals[i] = 0;
        }
        for (int64_t ins = 0; ins < 1400; ins++) {
            rng = (rng * 1103515245LL + 12345LL) & 2147483647LL;
            int64_t k = rng & 1023;
            rng = (rng * 1103515245LL + 12345LL) & 2147483647LL;
            int64_t v = (rng & 65535) + 1;
            hash_insert(keys, vals, k, v);
        }
        int64_t n = 0;
        for (int64_t j = 0; j < 2048; j++) {
            if (keys[j] != -1) {
                sorted[n++] = vals[j];
            }
        }
        heapsort(sorted, n);
        if (n > 0) {
            int64_t mid = n / 2;
            checksum = (checksum + sorted[0] + sorted[mid] * 3 + sorted[n - 1] * 7 + n) & 2147483647LL;
        }
    }

    printf("%lld\n", (long long)checksum);
    return 0;
}
