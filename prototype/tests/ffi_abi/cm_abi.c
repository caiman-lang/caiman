/* Lane 315 (check C3): the shims of package `ffi_abi`. cm_pt has the layout the Caiman declaration `Pt` says; the name and
   the Option[Str] results are static text, valid for the life of the program. */
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct {
    int32_t x;
    int32_t y;
    bool on;
} cm_pt;

cm_pt cm_pt_scale(cm_pt p, int32_t k) {
    cm_pt r;
    r.x = p.x * k;
    r.y = p.y * k;
    r.on = !p.on;
    return r;
}

const char *cm_name(void) {
    return "caiman";
}

const char *cm_no_name(void) {
    return NULL;
}
