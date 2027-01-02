/* Area text: the float bit-pattern pair (rt_f_bits, rt_f_from_bits). rt_f_bits returns the IEEE-754 word of a double as an
   integer, with every NaN answered as the one canonical quiet NaN; rt_f_from_bits is its inverse and canonicalizes any NaN
   payload the same way, so a value that goes out through one and back through the other keeps its bits. The infinities, the
   zeros (both signs), the denormals and the largest finite double are the edges. */
#include "harness.h"
#include <float.h>
#include <math.h>

/* The words of the values whose bits are fixed by IEEE-754. */
#define BITS_POS_ZERO UINT64_C(0x0000000000000000)
#define BITS_NEG_ZERO UINT64_C(0x8000000000000000)
#define BITS_ONE UINT64_C(0x3ff0000000000000)
#define BITS_NEG_ONE UINT64_C(0xbff0000000000000)
#define BITS_TWO_AND_A_HALF UINT64_C(0x4004000000000000)
#define BITS_POS_INF UINT64_C(0x7ff0000000000000)
#define BITS_NEG_INF UINT64_C(0xfff0000000000000)
#define BITS_CANONICAL_NAN UINT64_C(0x7ff8000000000000)
#define BITS_DBL_MAX UINT64_C(0x7fefffffffffffff)
#define BITS_DBL_MIN UINT64_C(0x0010000000000000)
#define BITS_TRUE_MIN UINT64_C(0x0000000000000001)

static int64_t word(uint64_t u) { return (int64_t)u; }

/* A double built from a bit word, so a signalling NaN or a NaN payload reaches the function under test unchanged. */
static double from_word(uint64_t u) {
    double x;
    memcpy(&x, &u, sizeof x);
    return x;
}

static void the_bits_of_a_finite_double_are_its_ieee754_word(void) {
    CHECK_EQ(rt_f_bits(0.0), word(BITS_POS_ZERO));
    CHECK_EQ(rt_f_bits(-0.0), word(BITS_NEG_ZERO)); /* the sign of a zero is in the word */
    CHECK_EQ(rt_f_bits(1.0), word(BITS_ONE));
    CHECK_EQ(rt_f_bits(-1.0), word(BITS_NEG_ONE));
    CHECK_EQ(rt_f_bits(2.5), word(BITS_TWO_AND_A_HALF));
    CHECK_EQ(rt_f_bits(DBL_MAX), word(BITS_DBL_MAX));
    CHECK_EQ(rt_f_bits(DBL_MIN), word(BITS_DBL_MIN));
    CHECK_EQ(rt_f_bits(DBL_TRUE_MIN), word(BITS_TRUE_MIN)); /* the smallest denormal is the word 1 */
}

static void every_nan_reads_as_the_one_canonical_quiet_nan(void) {
    CHECK_EQ(rt_f_bits(NAN), word(BITS_CANONICAL_NAN));
    /* A signalling NaN and a NaN with a payload and a negative NaN all answer the same word. */
    CHECK_EQ(rt_f_bits(from_word(UINT64_C(0x7ff0000000000001))), word(BITS_CANONICAL_NAN));
    CHECK_EQ(rt_f_bits(from_word(UINT64_C(0x7fffffffffffffff))), word(BITS_CANONICAL_NAN));
    CHECK_EQ(rt_f_bits(from_word(UINT64_C(0xfff8000000000000))), word(BITS_CANONICAL_NAN));
    CHECK_EQ(rt_f_bits(from_word(UINT64_C(0xfff0000000000001))), word(BITS_CANONICAL_NAN));
}

static void a_finite_double_survives_the_round_trip_bit_for_bit(void) {
    double vals[8];
    int i;
    vals[0] = 0.0;
    vals[1] = -0.0;
    vals[2] = 1.0;
    vals[3] = -2.5;
    vals[4] = 3.141592653589793;
    vals[5] = 1e300;
    vals[6] = DBL_MIN;
    vals[7] = DBL_TRUE_MIN;
    for (i = 0; i < 8; i++) CHECK_EQ(rt_f_bits(rt_f_from_bits(rt_f_bits(vals[i]))), rt_f_bits(vals[i]));
}

static void from_bits_rebuilds_the_finite_values_and_keeps_their_sign(void) {
    double x;
    x = rt_f_from_bits(word(BITS_POS_ZERO));
    CHECK_EQ(rt_f_bits(x), word(BITS_POS_ZERO));
    CHECK(x == 0.0);
    x = rt_f_from_bits(word(BITS_NEG_ZERO));
    CHECK_EQ(rt_f_bits(x), word(BITS_NEG_ZERO)); /* negative zero stays negative */
    CHECK(x == 0.0);
    CHECK(rt_f_from_bits(word(BITS_ONE)) == 1.0);
    CHECK(rt_f_from_bits(word(BITS_NEG_ONE)) == -1.0);
    CHECK(rt_f_from_bits(word(BITS_TWO_AND_A_HALF)) == 2.5);
    CHECK(rt_f_from_bits(word(BITS_DBL_MAX)) == DBL_MAX);
    CHECK(rt_f_from_bits(word(BITS_DBL_MIN)) == DBL_MIN);
    x = rt_f_from_bits(word(BITS_TRUE_MIN));
    CHECK_EQ(rt_f_bits(x), word(BITS_TRUE_MIN));
    CHECK(x > 0.0 && x < DBL_MIN); /* a denormal is not flushed to zero */
}

static void from_bits_keeps_the_infinities_and_canonicalizes_every_nan(void) {
    double x;
    x = rt_f_from_bits(word(BITS_POS_INF));
    CHECK_EQ(rt_f_bits(x), word(BITS_POS_INF)); /* exponent all ones, mantissa zero: an infinity, not a NaN */
    CHECK(x > DBL_MAX);
    x = rt_f_from_bits(word(BITS_NEG_INF));
    CHECK_EQ(rt_f_bits(x), word(BITS_NEG_INF));
    CHECK(x < -DBL_MAX);
    /* The smallest NaN payload is one bit above the infinity; every NaN answer is the canonical quiet NaN. */
    CHECK_EQ(rt_f_bits(rt_f_from_bits(word(UINT64_C(0x7ff0000000000001)))), word(BITS_CANONICAL_NAN));
    CHECK_EQ(rt_f_bits(rt_f_from_bits(word(UINT64_C(0x7fffffffffffffff)))), word(BITS_CANONICAL_NAN));
    CHECK_EQ(rt_f_bits(rt_f_from_bits(word(UINT64_C(0xfff8000000000000)))), word(BITS_CANONICAL_NAN));
    /* And a NaN that is already canonical is unchanged. */
    CHECK_EQ(rt_f_bits(rt_f_from_bits(word(BITS_CANONICAL_NAN))), word(BITS_CANONICAL_NAN));
}

int main(void) {
    t_init();
    RUN(the_bits_of_a_finite_double_are_its_ieee754_word);
    RUN(every_nan_reads_as_the_one_canonical_quiet_nan);
    RUN(a_finite_double_survives_the_round_trip_bit_for_bit);
    RUN(from_bits_rebuilds_the_finite_values_and_keeps_their_sign);
    RUN(from_bits_keeps_the_infinities_and_canonicalizes_every_nan);
    T_DONE();
}
