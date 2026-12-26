/*
 * Shared C-ABI corpus replay driver for sanitizer verification (ASan / UBSan / MSan).
 *
 * Replays every file passed on the command line (or discovered in directories)
 * through the exact same `ICHOR_FUZZ_ENTRY` symbol used by libFuzzer and AFL++.
 */

#include <dirent.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>

#ifndef ICHOR_FUZZ_ENTRY
#error "ICHOR_FUZZ_ENTRY must be defined to one of ichor_fuzz_target_<name>"
#endif

#define ICHOR_MAX_INPUT_BYTES (64u * 1024u)

extern void ICHOR_FUZZ_ENTRY(const uint8_t *data, size_t size);

static int replay_file(const char *path, size_t *count) {
    FILE *fp = fopen(path, "rb");
    if (!fp) {
        fprintf(stderr, "error: failed to open `%s`\n", path);
        return 1;
    }
    uint8_t *buf = (uint8_t *)malloc(ICHOR_MAX_INPUT_BYTES);
    if (!buf) {
        fclose(fp);
        return 1;
    }
    size_t n = fread(buf, 1, ICHOR_MAX_INPUT_BYTES, fp);
    fclose(fp);

    ICHOR_FUZZ_ENTRY(buf, n);
    free(buf);
    (*count)++;
    return 0;
}

static int replay_path(const char *path, size_t *count) {
    struct stat st;
    if (stat(path, &st) != 0) {
        return 0;
    }
    if (S_ISREG(st.st_mode)) {
        return replay_file(path, count);
    }
    if (S_ISDIR(st.st_mode)) {
        DIR *dir = opendir(path);
        if (!dir) {
            return 0;
        }
        struct dirent *ent;
        while ((ent = readdir(dir)) != NULL) {
            if (strcmp(ent->d_name, ".") == 0 ||
                strcmp(ent->d_name, "..") == 0 ||
                strcmp(ent->d_name, ".gitkeep") == 0 ||
                strcmp(ent->d_name, "README.md") == 0) {
                continue;
            }
            char child[4096];
            int written = snprintf(child, sizeof(child), "%s/%s", path, ent->d_name);
            if (written <= 0 || (size_t)written >= sizeof(child)) {
                continue;
            }
            if (replay_path(child, count) != 0) {
                closedir(dir);
                return 1;
            }
        }
        closedir(dir);
    }
    return 0;
}

int main(int argc, char **argv) {
    size_t count = 0;
    for (int i = 1; i < argc; ++i) {
        if (replay_path(argv[i], &count) != 0) {
            return 1;
        }
    }
    printf("c-replay: %zu input(s) passed\n", count);
    return 0;
}
