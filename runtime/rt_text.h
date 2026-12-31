// area: text: message buffers, Str helpers, decode
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
// core: id=runtime.rt_text.rt_b_bytes cost=On alloc=bounded syscalls=0 hot=none tune=copies n bytes; the buffer doubles when full
static inline void rt_b_bytes(rt_buf* b, const char* s, size_t n) {
#ifdef RT_ALLOC_PROFILE
    RT_ZONE(RT_Z_TEXT);
#endif
    if (b->n + n > b->cap) {
        size_t nc = b->cap ? b->cap : 64;
        char* np;
        while (nc < b->n + n) nc *= 2;
        np = (char*)rt_alloc(nc);
        if (b->n > 0) memcpy(np, b->p, b->n);
        if (b->p != NULL) rt_free_block(b->p);
        b->p = np;
        b->cap = nc;
    }
    if (n > 0) memcpy(b->p + b->n, s, n);
    b->n += n;
}

/* Frees a message buffer built by rt_b_bytes (an rt_alloc block). */
// core: id=runtime.rt_text.rt_buf_free cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_buf_free(rt_buf* m) {
    if (m->p != NULL) rt_free_block(m->p);
    m->p = NULL;
    m->n = 0;
    m->cap = 0;
}

// core: id=runtime.rt_text.rt_b_str cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_b_str(rt_buf* b, const char* s) {
    rt_b_bytes(b, s, strlen(s));
}

// core: id=runtime.rt_text.rt_b_int cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_b_int(rt_buf* b, int64_t v) {
    char tmp[32];
    int k = snprintf(tmp, sizeof tmp, "%lld", (long long)v);
    rt_b_bytes(b, tmp, (size_t)k);
}
// core: id=runtime.rt_text.rt_b_uint cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_b_uint(rt_buf* b, uint64_t v) {
    char tmp[32];
    int k = snprintf(tmp, sizeof tmp, "%llu", (unsigned long long)v);
    rt_b_bytes(b, tmp, (size_t)k);
}

// Lane 161 (B-677): the comment below is true since interp.rs float_text runs this same loop (first precision whose correctly rounded
// text reads back, so an exact tie rounds half to even, as printf does). Line comments are not embedded; the block is unchanged.
/* A Float as text, the same as interp.rs's float_text: the shortest digits that read back as the same number, then
   positional for decimal exponents -5 to 15 (always with a ".0" or a fraction) and scientific outside (1e16, 1.5e-7).
   NaN, inf and -inf are words; -0.0 keeps its sign. */
// core: id=runtime.rt_text.rt_b_float cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_b_float(rt_buf* b, double x) {
    char tmp[48];
    char dig[24];
    int p, nd = 0, e, i;
    double ax;
    if (x != x) { rt_b_str(b, "NaN"); return; }
    if (x > 1.7976931348623157e308) { rt_b_str(b, "inf"); return; }
    if (x < -1.7976931348623157e308) { rt_b_str(b, "-inf"); return; }
    if (x == 0.0) { rt_b_str(b, __builtin_signbit(x) ? "-0.0" : "0.0"); return; }
    ax = x < 0.0 ? -x : x;
    for (p = 0; p < 17; p++) {
        snprintf(tmp, sizeof tmp, "%.*e", p, ax);
        if (strtod(tmp, NULL) == ax) break;
    }
    /* tmp is d[.ddd]e[+-]XX */
    dig[nd++] = tmp[0];
    i = 1;
    if (tmp[1] == '.') {
        for (i = 2; tmp[i] != 'e'; i++) dig[nd++] = tmp[i];
    }
    e = atoi(tmp + i + 1);
    if (x < 0.0) rt_b_str(b, "-");
    if (e >= -5 && e < 16) {
        if (e >= 0) {
            int il = e + 1;
            for (i = 0; i < il; i++) rt_b_bytes(b, i < nd ? &dig[i] : "0", 1);
            rt_b_str(b, ".");
            if (nd > il) rt_b_bytes(b, dig + il, (size_t)(nd - il)); else rt_b_str(b, "0");
        } else {
            rt_b_str(b, "0.");
            for (i = 0; i < -e - 1; i++) rt_b_str(b, "0");
            rt_b_bytes(b, dig, (size_t)nd);
        }
    } else {
        rt_b_bytes(b, dig, 1);
        if (nd > 1) { rt_b_str(b, "."); rt_b_bytes(b, dig + 1, (size_t)(nd - 1)); }
        snprintf(tmp, sizeof tmp, "e%d", e);
        rt_b_str(b, tmp);
    }
}

/* floor, ceil and round without libm. A double with magnitude 2^52 or more, a NaN and an infinity are whole already.
   The sign of a zero result follows the argument, as in IEEE. round is half away from zero. */
// core: id=runtime.rt_text.rt_f_floor cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline double rt_f_floor(double x) {
    double t;
    if (!(x > -4503599627370496.0 && x < 4503599627370496.0)) return x;
    t = (double)(int64_t)x;
    if (t > x) t -= 1.0;
    return __builtin_copysign(t, x);
}
// core: id=runtime.rt_text.rt_f_ceil cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline double rt_f_ceil(double x) {
    double t;
    if (!(x > -4503599627370496.0 && x < 4503599627370496.0)) return x;
    t = (double)(int64_t)x;
    if (t < x) t += 1.0;
    return __builtin_copysign(t, x);
}
// core: id=runtime.rt_text.rt_f_round cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline double rt_f_round(double x) {
    double t, d;
    if (!(x > -4503599627370496.0 && x < 4503599627370496.0)) return x;
    t = (double)(int64_t)x;
    d = x - t;
    if (d >= 0.5) t += 1.0; else if (d <= -0.5) t -= 1.0;
    return __builtin_copysign(t, x);
}
// core: id=runtime.rt_text.rt_f_bits cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_f_bits(double x) {
    uint64_t u;
    int64_t i;
    if (x != x) {
        u = UINT64_C(0x7ff8000000000000);
    } else {
        memcpy(&u, &x, sizeof u);
    }
    memcpy(&i, &u, sizeof i);
    return i;
}
// core: id=runtime.rt_text.rt_f_from_bits cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline double rt_f_from_bits(int64_t b) {
    uint64_t u;
    double x;
    memcpy(&u, &b, sizeof u);
    if (((u >> 52) & 2047u) == 2047u && (u & UINT64_C(0x000fffffffffffff)) != 0) {
        u = UINT64_C(0x7ff8000000000000);
    }
    memcpy(&x, &u, sizeof x);
    return x;
}
static rt_buf rt_sb; /* scratch: the text of one value or one message */

// core: id=runtime.rt_text.rt_sb_reset cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_sb_reset(void) {
    rt_sb.n = 0;
}

// core: id=runtime.rt_text.rt_str_is cost=On alloc=no syscalls=0 hot=none tune=none
static inline int rt_str_is(rt_str s, const char* lit) {
    size_t n = strlen(lit);
    return s.n == n && memcmp(s.p, lit, n) == 0;
}

/* The first `key=value` pair of `raw` (pairs are split at `;`; a piece without `=` is skipped). */
// core: id=runtime.rt_text.rt_dec_find cost=On alloc=no syscalls=0 hot=none tune=none
static inline int rt_dec_find(rt_str raw, const char* key, size_t klen, rt_str* out) {
    size_t i = 0;
    while (i <= raw.n) {
        size_t j = i, e = i;
        while (j < raw.n && raw.p[j] != ';') j++;
        while (e < j && raw.p[e] != '=') e++;
        if (e < j && (size_t)(e - i) == klen && memcmp(raw.p + i, key, klen) == 0) {
            out->p = raw.p + e + 1;
            out->n = j - e - 1;
            out->h = raw.h;
            return 1;
        }
        i = j + 1;
    }
    return 0;
}

/* Parses an optional sign and decimal digits, and checks the value against the width's range (DECISIONS.md 24.2).
   lomag is the magnitude of the lowest value (0 for an unsigned width), hi the highest. The magnitude is a uint64_t built
   with the overflow builtins: a value past 2^64 is out of every width's range. *out holds the two's complement bits. */
// core: id=runtime.rt_text.rt_dec_int cost=On alloc=no syscalls=0 hot=none tune=none
static inline int rt_dec_int(rt_str s, uint64_t lomag, uint64_t hi, uint64_t* out) {
    size_t i = 0;
    int neg = 0;
    uint64_t acc = 0;
    if (s.n == 0) return 0;
    if (s.p[0] == '+' || s.p[0] == '-') {
        neg = s.p[0] == '-';
        i = 1;
    }
    if (i >= s.n) return 0;
    for (; i < s.n; i++) {
        if (s.p[i] < '0' || s.p[i] > '9') return 0;
        if (__builtin_mul_overflow(acc, (uint64_t)10, &acc) || __builtin_add_overflow(acc, (uint64_t)(s.p[i] - '0'), &acc)) return 0;
    }
    if (neg ? acc > lomag : acc > hi) return 0;
    *out = neg ? (uint64_t)0 - acc : acc;
    return 1;
}

// core: id=runtime.rt_text.rt_str_cat cost=alloc alloc=yes syscalls=0 hot=none tune=none
static inline rt_str rt_str_cat(rt_str a, rt_str b) {
#ifdef RT_ALLOC_PROFILE
    RT_ZONE(RT_Z_TEXT);
#endif
    char* p;
    if (__builtin_expect(a.n > RT_STR_MAX || b.n > RT_STR_MAX, 0)) rt_str_toolong();
    rt_str r = rt_str_new(a.n + b.n, &p);
    if (a.n > 0) memcpy(p, a.p, a.n);
    if (b.n > 0) memcpy(p + a.n, b.p, b.n);
    rt_stat_copy_user((uint64_t)(a.n + b.n));
    return r;
}

// core: id=runtime.rt_text.rt_net_call cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline rt_str rt_net_call(rt_str addr) {
    rt_buf m;
    rt_str s;
    memset(&m, 0, sizeof m);
    rt_b_str(&m, "stub response from ");
    rt_b_bytes(&m, addr.p, addr.n);
    s.p = m.p;
    s.n = m.n;
    s.h = NULL;
    return s;
}

