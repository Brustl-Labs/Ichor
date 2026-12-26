#include <stdint.h>
#include <stdio.h>

static void init_text(int64_t *buf) {
    int64_t i = 0;
    while (i < 4096) {
        int64_t m = i & 15;
        if (m == 0) {
            buf[i] = 32;
        } else {
            if (m == 1) {
                buf[i] = 73;
            } else {
                if (m == 2) {
                    buf[i] = 67;
                } else {
                    if (m == 3) {
                        buf[i] = 72;
                    } else {
                        if (m == 4) {
                            buf[i] = 79;
                        } else {
                            if (m == 5) {
                                buf[i] = 82;
                            } else {
                                if (m == 10) {
                                    buf[i] = 32;
                                } else {
                                    buf[i] = 65 + ((i * 7 + 3) % 26);
                                }
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
}

static void to_lower(int64_t *buf) {
    int64_t i = 0;
    while (i < 4096) {
        int64_t c = buf[i];
        if (c >= 65) {
            if (c <= 90) {
                buf[i] = c + 32;
            }
        }
        i += 1;
    }
}

static int64_t count_words(const int64_t *buf) {
    int64_t words = 0;
    int64_t in_word = 0;
    int64_t i = 0;
    while (i < 4096) {
        int64_t c = buf[i];
        if (c == 32) {
            in_word = 0;
        } else {
            if (in_word == 0) {
                words += 1;
                in_word = 1;
            }
        }
        i += 1;
    }
    return words;
}

static int64_t find_pattern_icho(const int64_t *buf) {
    int64_t count = 0;
    int64_t i = 0;
    while (i < 4093) {
        if (buf[i] == 105) {
            if (buf[i + 1] == 99) {
                if (buf[i + 2] == 104) {
                    if (buf[i + 3] == 111) {
                        count += 1;
                    }
                }
            }
        }
        i += 1;
    }
    return count;
}

static int64_t fnv1a_hash(const int64_t *buf) {
    int64_t h = 2166136261LL;
    int64_t i = 0;
    while (i < 4096) {
        h = ((h ^ buf[i]) * 16777619LL) & 2147483647LL;
        i += 1;
    }
    return h;
}

int main(void) {
    int64_t text[4096];
    init_text(text);

    int64_t total = 0;
    int64_t iter = 0;
    while (iter < 3000) {
        int64_t pos = (iter * 13) & 4095;
        text[pos] = 65 + (iter % 26);
        to_lower(text);
        int64_t w = count_words(text);
        int64_t p = find_pattern_icho(text);
        int64_t h = fnv1a_hash(text);
        total = (total + w + p * 17 + (h & 65535)) & 2147483647LL;
        iter += 1;
    }
    printf("%lld\n", (long long)total);
    return 0;
}
