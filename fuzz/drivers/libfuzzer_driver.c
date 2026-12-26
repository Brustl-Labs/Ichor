/*
 * Shared libFuzzer driver for all Ichor fuzz targets.
 *
 * Compile with:
 *   clang -O1 -g -fsanitize=fuzzer,address,undefined \
 *     -DICHOR_FUZZ_ENTRY=ichor_fuzz_target_fuzz_lexer \
 *     fuzz/drivers/libfuzzer_driver.c libichor_fuzz.a -lpthread -ldl -lm -o fuzz_lexer_libfuzzer
 *
 * For structure-aware `.ichor` grammar targets, also pass:
 *   -DICHOR_USE_CUSTOM_MUTATOR=1
 */

#include <stddef.h>
#include <stdint.h>

#ifndef ICHOR_FUZZ_ENTRY
#error "ICHOR_FUZZ_ENTRY must be defined to one of ichor_fuzz_target_<name>"
#endif

extern void ICHOR_FUZZ_ENTRY(const uint8_t *data, size_t size);

int LLVMFuzzerTestOneInput(const uint8_t *data, size_t size) {
    ICHOR_FUZZ_ENTRY(data, size);
    return 0;
}

#if defined(ICHOR_USE_CUSTOM_MUTATOR) && ICHOR_USE_CUSTOM_MUTATOR
extern size_t ichor_fuzz_mutate_ichor(uint8_t *data, size_t size, size_t max_size, uint32_t seed);

size_t LLVMFuzzerCustomMutator(uint8_t *data, size_t size, size_t max_size, unsigned int seed) {
    return ichor_fuzz_mutate_ichor(data, size, max_size, (uint32_t)seed);
}
#endif
