/* gen_pcre2.c: expected-result generator for the lane 309 regex corpus (std/regex).
 *
 * Build (under the git-ignored scratch/ tree, not under prototype/):
 *   gcc -O2 -o scratch/regex309/gen_pcre2 prototype/tests/regex/gen_pcre2.c -lpcre2-8
 * Run:
 *   scratch/regex309/gen_pcre2 ROWS.tsv > OUT.tsv
 *   scratch/regex309/gen_pcre2 --version        (prints the PCRE2 version: pcre2_config PCRE2_CONFIG_VERSION)
 *
 * Input rows: id, flags, pattern, text, expect (tab separated; pattern and text are percent-decoded here).
 * P rows: compiled with PCRE2_UTF | PCRE2_MATCH_INVALID_UTF | PCRE2_DOLLAR_ENDONLY, newline LF, and matched once
 *   from offset 0 with every group captured. Output: N, or "M s e g1s g1e ..." (-1 -1 for a group that did not
 *   take part). A P row PCRE2 refuses becomes "E 1 -" (note on stderr). A match error drops the row (note on stderr).
 * E rows keep their expect. E 1 and E 2 rows are checked: a warning on stderr when PCRE2 disagrees with the code.
 * X rows (PCRE2 not consulted, invalid UTF-8 or too big) pass through unchanged.
 * Every row is printed with its original id, flags, pattern and text fields (still percent-encoded).
 */
#define PCRE2_CODE_UNIT_WIDTH 8
#include <pcre2.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>

static int hexval(int c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

/* Percent-decode src (n bytes) into dst (at least n bytes); returns the decoded length. */
static size_t pct_decode(const char *src, size_t n, unsigned char *dst) {
    size_t i = 0, o = 0;
    while (i < n) {
        if (src[i] == '%' && i + 2 < n && hexval((unsigned char)src[i + 1]) >= 0 &&
            hexval((unsigned char)src[i + 2]) >= 0) {
            dst[o++] = (unsigned char)(hexval((unsigned char)src[i + 1]) * 16 + hexval((unsigned char)src[i + 2]));
            i += 3;
        } else {
            dst[o++] = (unsigned char)src[i++];
        }
    }
    return o;
}

/* Split line in place at tabs (empty fields kept); returns the number of fields. */
static int split_tabs(char *line, char *fld[], int max) {
    int k = 0;
    fld[k++] = line;
    for (char *p = line; *p; p++) {
        if (*p == '\t') {
            *p = '\0';
            if (k < max) fld[k] = p + 1;
            k++;
        }
    }
    return k;
}

static pcre2_code *compile_bytes(pcre2_compile_context *cctx, const unsigned char *pat, size_t len, int *errcode,
                                 PCRE2_SIZE *erroff) {
    uint32_t opts = PCRE2_UTF | PCRE2_MATCH_INVALID_UTF | PCRE2_DOLLAR_ENDONLY;
    return pcre2_compile(pat, len, opts, errcode, erroff, cctx);
}

int main(int argc, char **argv) {
    char verbuf[64];
    pcre2_config(PCRE2_CONFIG_VERSION, verbuf);
    if (argc == 2 && strcmp(argv[1], "--version") == 0) {
        printf("PCRE2 %s\n", verbuf);
        return 0;
    }
    if (argc != 2) {
        fprintf(stderr, "usage: gen_pcre2 ROWS.tsv | --version\n");
        return 2;
    }
    fprintf(stderr, "gen_pcre2: PCRE2 %s\n", verbuf);

    FILE *f = fopen(argv[1], "r");
    if (!f) {
        perror(argv[1]);
        return 2;
    }
    pcre2_compile_context *cctx = pcre2_compile_context_create(NULL);
    pcre2_set_newline(cctx, PCRE2_NEWLINE_LF);

    char *line = NULL;
    size_t cap = 0;
    ssize_t n;
    unsigned long lineno = 0;
    int rc_status = 0;
    while ((n = getline(&line, &cap, f)) != -1) {
        lineno++;
        while (n > 0 && (line[n - 1] == '\n' || line[n - 1] == '\r')) line[--n] = '\0';
        if (n == 0) continue;
        char *fld[5];
        int nf = split_tabs(line, fld, 5);
        if (nf != 5) {
            fprintf(stderr, "line %lu: %d fields, row dropped\n", lineno, nf);
            continue;
        }
        const char *id = fld[0], *flags = fld[1], *pat_s = fld[2], *txt_s = fld[3], *ex = fld[4];
        size_t pat_in = strlen(pat_s), txt_in = strlen(txt_s);
        unsigned char *pat = malloc(pat_in + 1), *txt = malloc(txt_in + 1);
        size_t pat_len = pct_decode(pat_s, pat_in, pat);
        size_t txt_len = pct_decode(txt_s, txt_in, txt);

        if (ex[0] == 'X') {
            printf("%s\t%s\t%s\t%s\t%s\n", id, flags, pat_s, txt_s, ex);
        } else if (ex[0] == 'E') {
            int code = ex[2] - '0';
            if (code == 1 || code == 2) {
                int errcode = 0;
                PCRE2_SIZE erroff = 0;
                pcre2_code *c = compile_bytes(cctx, pat, pat_len, &errcode, &erroff);
                if (code == 1 && c) fprintf(stderr, "WARNING row %s: PCRE2 accepts an E 1 row\n", id);
                if (code == 2 && !c) {
                    PCRE2_UCHAR msg[256];
                    pcre2_get_error_message(errcode, msg, sizeof msg);
                    fprintf(stderr, "WARNING row %s: PCRE2 refuses an E 2 row (%s)\n", id, (char *)msg);
                }
                if (c) pcre2_code_free(c);
            }
            printf("%s\t%s\t%s\t%s\t%s\n", id, flags, pat_s, txt_s, ex);
        } else if (ex[0] == 'P') {
            int errcode = 0;
            PCRE2_SIZE erroff = 0;
            pcre2_code *c = compile_bytes(cctx, pat, pat_len, &errcode, &erroff);
            if (!c) {
                PCRE2_UCHAR msg[256];
                pcre2_get_error_message(errcode, msg, sizeof msg);
                fprintf(stderr, "note row %s: PCRE2 refuses at %zu (%s), E 1 -\n", id, (size_t)erroff, (char *)msg);
                printf("%s\t%s\t%s\t%s\tE 1 -\n", id, flags, pat_s, txt_s);
            } else {
                uint32_t cc = 0;
                pcre2_pattern_info(c, PCRE2_INFO_CAPTURECOUNT, &cc);
                pcre2_match_data *md = pcre2_match_data_create_from_pattern(c, NULL);
                int rc = pcre2_match(c, txt, txt_len, 0, 0, md, NULL);
                if (rc == PCRE2_ERROR_NOMATCH) {
                    printf("%s\t%s\t%s\t%s\tN\n", id, flags, pat_s, txt_s);
                } else if (rc < 0) {
                    fprintf(stderr, "note row %s: PCRE2 match error %d, row dropped\n", id, rc);
                } else {
                    PCRE2_SIZE *ov = pcre2_get_ovector_pointer(md);
                    char *outex = malloc(64 + 40 * ((size_t)cc + 1));
                    char *p = outex;
                    p += sprintf(p, "M %ld %ld", (long)ov[0], (long)ov[1]);
                    for (uint32_t g = 1; g <= cc; g++) {
                        if ((int)g < rc && ov[2 * g] != PCRE2_UNSET)
                            p += sprintf(p, " %ld %ld", (long)ov[2 * g], (long)ov[2 * g + 1]);
                        else
                            p += sprintf(p, " -1 -1");
                    }
                    printf("%s\t%s\t%s\t%s\t%s\n", id, flags, pat_s, txt_s, outex);
                    free(outex);
                }
                pcre2_match_data_free(md);
                pcre2_code_free(c);
            }
        } else {
            fprintf(stderr, "row %s: unknown expect '%s', row dropped\n", id, ex);
            rc_status = 1;
        }
        free(pat);
        free(txt);
    }
    free(line);
    pcre2_compile_context_free(cctx);
    fclose(f);
    return rc_status;
}
