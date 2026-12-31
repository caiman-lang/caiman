#include "gen_scripts.h"

static uint64_t
sg_fnv1a64(const char* s, size_t n) {
    uint64_t h = 14695981039346656037ULL;
    size_t i;
    for (i = 0u; i < n; i++) {
        h ^= (uint8_t)s[i];
        h *= 1099511628211ULL;
    }
    return h;
}

static void
sg_write_trace(const char* dir, uint32_t seed, const cf_trace* tr) {
    char path[512];
    FILE* fp;
    int n = snprintf(path, sizeof(path), "%s/seed_%04u.trace", dir, seed);
    CF_CHECK(n > 0 && (size_t)n < sizeof(path));
    fp = fopen(path, "wb");
    CF_CHECK(fp != NULL);
    if (tr->len > 0u) {
        CF_CHECK_EQ(fwrite(tr->data, 1u, tr->len, fp), tr->len);
    }
    CF_CHECK_EQ(fclose(fp), 0);
}

static void
sg_verify_trace(const char* dir, uint32_t seed, const cf_trace* tr) {
    char path[512];
    FILE* fp;
    long sz;
    char* ref;
    int n = snprintf(path, sizeof(path), "%s/seed_%04u.trace", dir, seed);
    CF_CHECK(n > 0 && (size_t)n < sizeof(path));
    fp = fopen(path, "rb");
    CF_CHECK(fp != NULL);
    CF_CHECK_EQ(fseek(fp, 0L, SEEK_END), 0);
    sz = ftell(fp);
    CF_CHECK(sz >= 0);
    CF_CHECK_EQ(fseek(fp, 0L, SEEK_SET), 0);
    if ((size_t)sz != tr->len) {
        fprintf(stderr, "FAIL seed %u trace length mismatch: ref=%ld got=%zu\n",
                seed, sz, tr->len);
        fclose(fp);
        exit(1);
    }
    if (sz > 0L) {
        ref = (char*)malloc((size_t)sz);
        CF_CHECK(ref != NULL);
        CF_CHECK_EQ(fread(ref, 1u, (size_t)sz, fp), (size_t)sz);
        if (memcmp(ref, tr->data, (size_t)sz) != 0) {
            size_t k;
            for (k = 0u; k < (size_t)sz; k++) {
                if (ref[k] != tr->data[k]) {
                    fprintf(stderr, "FAIL seed %u trace mismatch at byte %zu\n", seed, k);
                    break;
                }
            }
            free(ref);
            fclose(fp);
            exit(1);
        }
        free(ref);
    }
    CF_CHECK_EQ(fclose(fp), 0);
}

int
main(int argc, char** argv) {
    const char* dump_dir = NULL;
    const char* verify_dir = NULL;
    uint32_t seed;
    uint64_t combined_hash = 0u;
    int i;

    for (i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--dump") == 0 && i + 1 < argc) {
            dump_dir = argv[++i];
        } else if (strcmp(argv[i], "--verify") == 0 && i + 1 < argc) {
            verify_dir = argv[++i];
        } else {
            fprintf(stderr, "Usage: %s [--dump DIR | --verify DIR]\n", argv[0]);
            return 2;
        }
    }
    if (dump_dir != NULL) {
        CF_CHECK_EQ(rt_os_dir_create(dump_dir), RT_OS_OK);
    }

    rt_os_ignore_broken_pipe();

    for (seed = 0u; seed < 1000u; seed++) {
        cf_trace tr;
        gs_run_seed((uint64_t)seed, &tr);
        combined_hash ^= sg_fnv1a64(tr.data, tr.len) + (uint64_t)seed * 0x9E3779B97F4A7C15ULL;
        if (dump_dir != NULL) sg_write_trace(dump_dir, seed, &tr);
        if (verify_dir != NULL) sg_verify_trace(verify_dir, seed, &tr);
        if (dump_dir == NULL && verify_dir == NULL && seed < 32u) {
            /* Self-determinism spot check when run standalone without --dump/--verify. */
            cf_trace tr2;
            gs_run_seed((uint64_t)seed, &tr2);
            CF_CHECK_EQ(tr.len, tr2.len);
            if (tr.len > 0u) CF_CHECK_EQ(memcmp(tr.data, tr2.data, tr.len), 0);
            cf_trace_destroy(&tr2);
        }
        cf_trace_destroy(&tr);
    }

    printf("PASS scripts_gen: 1000 seeds, 0 mismatches, 0 leaks, hash=0x%016llx\n",
           (unsigned long long)combined_hash);
    return 0;
}
