#include <stdint.h>
#include <stdio.h>

static int64_t write_record(int64_t *buf, int64_t off, int64_t id, int64_t val, int64_t ok) {
    buf[off] = 123;
    buf[off + 1] = 34;
    buf[off + 2] = 105;
    buf[off + 3] = 100;
    buf[off + 4] = 34;
    buf[off + 5] = 58;
    buf[off + 6] = 48 + ((id / 100) % 10);
    buf[off + 7] = 48 + ((id / 10) % 10);
    buf[off + 8] = 48 + (id % 10);
    buf[off + 9] = 44;
    buf[off + 10] = 34;
    buf[off + 11] = 118;
    buf[off + 12] = 34;
    buf[off + 13] = 58;
    buf[off + 14] = 48 + ((val / 100) % 10);
    buf[off + 15] = 48 + ((val / 10) % 10);
    buf[off + 16] = 48 + (val % 10);
    buf[off + 17] = 44;
    buf[off + 18] = 34;
    buf[off + 19] = 111;
    buf[off + 20] = 107;
    buf[off + 21] = 34;
    buf[off + 22] = 58;
    buf[off + 23] = 48 + (ok & 1);
    buf[off + 24] = 125;
    buf[off + 25] = 10;
    return off + 26;
}

static int64_t parse_stream(const int64_t *buf, int64_t len) {
    int64_t pos = 0;
    int64_t acc = 0;
    int64_t records = 0;

    while (pos < len) {
        while (pos < len) {
            int64_t c = buf[pos];
            if (c == 123) {
                pos++;
                break;
            }
            pos++;
        }
        if (pos >= len) break;

        int64_t rec_id = 0, rec_val = 0, rec_ok = 0;
        while (pos < len) {
            int64_t c = buf[pos];
            if (c == 125) {
                pos++;
                break;
            }
            if (c == 44 || c == 32 || c == 10) {
                pos++;
                continue;
            }
            int64_t key_hash = 0;
            if (buf[pos] == 34) {
                pos++;
                while (pos < len) {
                    int64_t kc = buf[pos];
                    if (kc == 34) {
                        pos++;
                        break;
                    }
                    key_hash = (key_hash * 31 + kc) & 2147483647LL;
                    pos++;
                }
            }
            while (pos < len && buf[pos] != 58) pos++;
            if (pos < len && buf[pos] == 58) pos++;
            int64_t num = 0;
            while (pos < len) {
                int64_t dc = buf[pos];
                if (dc >= 48 && dc <= 57) {
                    num = num * 10 + (dc - 48);
                    pos++;
                } else {
                    break;
                }
            }
            if (key_hash == 3355) rec_id = num;
            else if (key_hash == 118) rec_val = num;
            else if (key_hash == 3548) rec_ok = num;
        }

        if (rec_ok == 1) {
            acc = (acc + rec_id * 13 + rec_val * 7) & 2147483647LL;
        } else {
            acc = (acc + rec_val) & 2147483647LL;
        }
        records++;
    }
    return (acc + records * 17) & 2147483647LL;
}

int main(void) {
    static int64_t buf[4096];
    int64_t off = 0;
    for (int64_t r = 0; r < 150; r++) {
        int64_t id = (r * 7 + 11) % 1000;
        int64_t val = (r * 29 + 5) % 1000;
        int64_t ok = r & 1;
        off = write_record(buf, off, id, val, ok);
    }
    int64_t stream_len = off;

    int64_t total = 0;
    for (int64_t iter = 0; iter < 1200; iter++) {
        int64_t rec_idx = iter % 150;
        buf[rec_idx * 26 + 16] = 48 + (iter % 10);
        int64_t h = parse_stream(buf, stream_len);
        total = (total + h) & 2147483647LL;
    }

    printf("%lld\n", (long long)total);
    return 0;
}
