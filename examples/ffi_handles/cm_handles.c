/* Lane 315 (DECISIONS 117.315 D3): the shim of package `ffi_handles`. getline wants a FILE * and two out-parameters (a char **
   and a size_t *), none of which a Caiman declaration can say, so the scratch buffer lives inside the handle and each function
   has only stable parameter types: a Str, a void * handle, a returned handle or a returned const char *. */
#define _GNU_SOURCE
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>

typedef struct {
    FILE *fp;
    char *line; /* getline's scratch buffer, grown by getline and freed by the closer */
    size_t cap;
} cm_lines;

static int64_t cm_opened = 0;
static int64_t cm_closed = 0;

/* NULL when the file cannot be opened. A Caiman Str is not NUL-terminated, so the path is copied. */
void *cm_lines_open(const char *path, size_t n) {
    char *z = malloc(n + 1);
    FILE *fp;
    cm_lines *h;
    if (z == NULL) return NULL;
    memcpy(z, path, n);
    z[n] = '\0';
    fp = fopen(z, "r");
    free(z);
    if (fp == NULL) return NULL;
    h = calloc(1, sizeof *h);
    if (h == NULL) {
        fclose(fp);
        return NULL;
    }
    h->fp = fp;
    cm_opened++;
    return h;
}

/* The next line without its newline, or NULL at the end. The text lives in the handle until the next call. */
const char *cm_lines_next(void *p) {
    cm_lines *h = p;
    ssize_t len = getline(&h->line, &h->cap, h->fp);
    if (len < 0) return NULL;
    if (len > 0 && h->line[len - 1] == '\n') h->line[len - 1] = '\0';
    return h->line;
}

/* The closer: called once by Caiman, by close() or by the unwind of a cancelled riverflow. */
void cm_lines_close(void *p) {
    cm_lines *h = p;
    free(h->line);
    fclose(h->fp);
    free(h);
    cm_closed++;
}

int64_t cm_handles_live(void) {
    return cm_opened - cm_closed;
}

int64_t cm_handles_closed(void) {
    return cm_closed;
}
