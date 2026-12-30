/*
 * Shared AFL++ driver for all Ichor fuzz targets.
 *
 * Supports:
 * - AFL++ persistent mode (`__AFL_LOOP` + `__AFL_FUZZ_TESTCASE_BUF`) when compiled
 *   with `afl-clang-fast` or `afl-clang-lto`.
 * - Standard file-path (`argv[1]`) and `stdin` execution for `afl-tmin`, crash
 *   reproduction, and non-persistent builds.
 */

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#ifndef ICHOR_FUZZ_ENTRY
#error "ICHOR_FUZZ_ENTRY must be defined to one of ichor_fuzz_target_<name>"
#endif

#define ICHOR_MAX_INPUT_BYTES (64u * 1024u)

extern void ICHOR_FUZZ_ENTRY(const uint8_t *data, size_t size);

#ifdef __AFL_FUZZ_INIT
__AFL_FUZZ_INIT();
#endif

static int run_from_stream(FILE *fp) {
    uint8_t *buf = (uint8_t *)malloc(ICHOR_MAX_INPUT_BYTES);
    if (!buf) {
        return 1;
    }
    size_t n = fread(buf, 1, ICHOR_MAX_INPUT_BYTES, fp);
    ICHOR_FUZZ_ENTRY(buf, n);
    free(buf);
    return 0;
}

int main(int argc, char **argv) {
#ifdef __AFL_HAVE_MANUAL_CONTROL
    __AFL_INIT();
#endif

#ifdef __AFL_FUZZ_TESTCASE_BUF
    unsigned char *buf = __AFL_FUZZ_TESTCASE_BUF;
    while (__AFL_LOOP(10000)) {
        size_t len = (size_t)__AFL_FUZZ_TESTCASE_LEN;
        if (len > ICHOR_MAX_INPUT_BYTES) {
            len = ICHOR_MAX_INPUT_BYTES;
        }
        ICHOR_FUZZ_ENTRY(buf, len);
    }
    return 0;
#else
    if (argc > 1) {
        for (int i = 1; i < argc; ++i) {
            FILE *fp = fopen(argv[i], "rb");
            if (!fp) {
                fprintf(stderr, "error: failed to open `%s`\n", argv[i]);
                return 1;
            }
            int rc = run_from_stream(fp);
            fclose(fp);
            if (rc != 0) {
                return rc;
            }
        }
        return 0;
    }
    return run_from_stream(stdin);
#endif
}
