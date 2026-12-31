// area: float: text to Float (parse_float, bytes_parse_float), lane 161
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
/* The number text of the RFC 8259 grammar, over the whole text: -? (0 | [1-9][0-9]*) (. [0-9]+)? ([eE] [+-]? [0-9]+)?
   No sign but `-`, no spaces, no hex, no inf or NaN. Mirrors json_number in interp.rs (R-FLT-6, R-FLT-8). */
// core: id=runtime.rt_float.rt_json_digit cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_json_digit(char c) {
    return c >= '0' && c <= '9';
}
// core: id=runtime.rt_float.rt_json_number cost=On alloc=no syscalls=0 hot=none tune=none
static inline int rt_json_number(const char* p, size_t n) {
    size_t i = 0;
    if (n == 0) return 0;
    if (p[i] == '-') i++;
    if (i == n) return 0;
    if (p[i] == '0') {
        i++;
    } else if (p[i] >= '1' && p[i] <= '9') {
        while (i < n && rt_json_digit(p[i])) i++;
    } else {
        return 0;
    }
    if (i < n && p[i] == '.') {
        i++;
        if (i == n || !rt_json_digit(p[i])) return 0;
        while (i < n && rt_json_digit(p[i])) i++;
    }
    if (i < n && (p[i] == 'e' || p[i] == 'E')) {
        i++;
        if (i < n && (p[i] == '+' || p[i] == '-')) i++;
        if (i == n || !rt_json_digit(p[i])) return 0;
        while (i < n && rt_json_digit(p[i])) i++;
    }
    return i == n;
}

/* The value of a text of the grammar: strtod on a NUL-terminated copy (the C locale: no setlocale is called).
   Overflow gives an infinity and underflow zero or a subnormal, as strtod and Rust do. 1 with *out, or 0 when the text
   is not a number of the grammar. */
// core: id=runtime.rt_float.rt_float_text cost=alloc alloc=bounded syscalls=0 hot=none tune=copies the text once; a text of 127 bytes or more is copied to a heap block
static inline int rt_float_text(const char* p, size_t n, double* out) {
    char small[128];
    char* buf = small;
    if (!rt_json_number(p, n)) return 0;
    if (n >= sizeof small) buf = (char*)rt_alloc(n + 1);
    memcpy(buf, p, n);
    buf[n] = '\0';
    *out = strtod(buf, NULL);
    if (buf != small) rt_free_block(buf);
    return 1;
}

/* parse_float (R-FLT-6): 1 with the value, or 0 for a Format error (the caller builds the ConvertError). */
// core: id=runtime.rt_float.rt_parse_float cost=alloc alloc=bounded syscalls=0 hot=none tune=copies the text once; a text of 127 bytes or more is copied to a heap block
static inline int rt_parse_float(rt_str s, double* out) {
    return rt_float_text(s.p, s.n, out);
}

/* bytes_parse_float (R-FLT-8): 1 with the value of the text at [off, off+n), or 0 for a bad token, n < 1, off < 0 or a
   range outside the buffer. Never stops the program. */
// core: id=runtime.rt_float.rt_bytes_parse_float cost=alloc alloc=bounded syscalls=0 hot=none tune=copies the token once; a token of 127 bytes or more is copied to a heap block
static inline int rt_bytes_parse_float(rt_bytes b, int64_t off, int64_t n, double* out) {
    if (n < 1 || off < 0 || off > b.n || n > b.n - off) return 0;
    return rt_float_text((const char*)b.p + off, (size_t)n, out);
}
