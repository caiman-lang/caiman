//! B-2390 (Tier-2 `std/opt` HiGHS + OR-Tools proto3 + Stage F3 pool + `isolation = "worker"`):
//! Self-contained integration test suite building a dynamic C11 mock/reference LP/MILP solver
//! shared library (`libmock_opt.so`) in `scratch/opt_pkg/` (no pre-installed solver required),
//! plus an opportunistic probe of host system `libhighs` / `libortools` if present.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");
const SAN_FLAGS: &str = "-O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer";
const MARKERS: [&str; 4] = [
    "AddressSanitizer",
    "LeakSanitizer",
    "runtime error:",
    "UndefinedBehaviorSanitizer",
];

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = repo().join("scratch").join("opt_pkg").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir {}: {e}", dir.display()));
    dir
}

fn san_cc() -> PathBuf {
    if cfg!(target_os = "macos") {
        let p = repo().join("tools/macos/bin/cc");
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("cc")
}

fn run_in(dir: &Path, args: &[&str], env: &[(&str, &str)], limit: Duration) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(dir);
    for (k, v) in env {
        cmd.env(k, v);
    }
    output_within(&mut cmd, limit, &format!("caiman-proto {}", args.join(" ")))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn report(out: &Output) -> String {
    format!(
        "exit code {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

fn assert_clean_san(out: &Output) {
    let err = text(&out.stderr);
    if let Some(setup_err) = common::sanitizer_setup_error(&err) {
        panic!("{setup_err}\n{}", report(out));
    }
    for marker in MARKERS {
        assert!(
            !err.contains(marker),
            "sanitized run reported `{marker}`\n{}",
            report(out)
        );
    }
}

const MOCK_SOLVER_C: &str = r#"
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#include <math.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define MOCK_INF 1.0e20
#define MOCK_MAX_ITERS 20000
#define MOCK_MAX_NODES 2000

enum {
    ST_OPTIMAL = 0,
    ST_FEASIBLE = 1,
    ST_INFEASIBLE = 2,
    ST_UNBOUNDED = 3,
    ST_DEADLINE = 4,
    ST_ITER_LIMIT = 5,
    ST_NUMERICAL = 6
};

typedef struct {
    int n_vars;
    int n_cons;
    int maximize;
    double* var_lo;
    double* var_hi;
    double* var_obj;
    int* var_int;
    double* con_lo;
    double* con_hi;
    double* coef; /* n_cons * n_vars */
} MockModel;

typedef struct {
    int status;
    double objective;
    double* values;
    double* duals;
    double* proof;
    int proof_len;
} MockResult;

static void mock_result_free(MockResult* r) {
    free(r->values);
    free(r->duals);
    free(r->proof);
    memset(r, 0, sizeof *r);
}

static uint64_t mock_now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000ull + (uint64_t)ts.tv_nsec / 1000000ull;
}

static int mock_is_neg_inf(double x) { return x <= -MOCK_INF; }
static int mock_is_pos_inf(double x) { return x >= MOCK_INF; }

static int apply_test_hooks(double time_limit_sec) {
    const char* ab = getenv("CAIMAN_MOCK_OPT_ABORT");
    if (ab && strcmp(ab, "1") == 0) {
        abort();
    }
    const char* sv = getenv("CAIMAN_MOCK_OPT_SEGV");
    if (sv && strcmp(sv, "1") == 0) {
        raise(SIGSEGV);
    }
    const char* dl_s = getenv("CAIMAN_MOCK_OPT_DELAY_MS");
    if (dl_s && dl_s[0] != '\0') {
        long delay_ms = strtol(dl_s, NULL, 10);
        if (delay_ms > 0) {
            const char* ign = getenv("CAIMAN_MOCK_OPT_IGNORE_TIME_LIMIT");
            int ignore_tl = (ign && strcmp(ign, "1") == 0);
            uint64_t start = mock_now_ms();
            uint64_t target = start + (uint64_t)delay_ms;
            for (;;) {
                uint64_t now = mock_now_ms();
                if (!ignore_tl && time_limit_sec > 0.0) {
                    double elapsed = (double)(now - start) / 1000.0;
                    if (elapsed >= time_limit_sec) {
                        return 1; /* timed out */
                    }
                }
                if (now >= target) break;
                struct timespec ts = { 0, 10000000L }; /* 10 ms */
                nanosleep(&ts, NULL);
            }
        }
    }
    return 0;
}

/* ---------- Reference Two-Phase Bland Simplex + MILP Branch-and-Bound ---------- */

static void pivot_op(double* tab, double* rc, int m_rows, int stride, int n_rc, int pr, int pc) {
    double* prow = tab + (size_t)pr * (size_t)stride;
    double piv = prow[pc];
    for (int c = 0; c < stride; c++) prow[c] /= piv;
    prow[pc] = 1.0;
    for (int r = 0; r < m_rows; r++) {
        if (r == pr) continue;
        double* row = tab + (size_t)r * (size_t)stride;
        double fac = row[pc];
        if (fac != 0.0) {
            for (int c = 0; c < stride; c++) row[c] -= fac * prow[c];
            row[pc] = 0.0;
        }
    }
    double rpc = rc[pc];
    for (int c = 0; c < n_rc; c++) rc[c] -= rpc * prow[c];
    rc[pc] = 0.0;
}

static int bland_enter(const double* rc, int n) {
    for (int j = 0; j < n; j++) {
        if (rc[j] < -1.0e-9) return j;
    }
    return -1;
}

static int bland_leave(const double* tab, const int* basis, int m_rows, int stride, int pc) {
    int rhs_col = stride - 1;
    int best_r = -1;
    double best_ratio = 0.0;
    int best_var = 0;
    for (int r = 0; r < m_rows; r++) {
        double a = tab[(size_t)r * (size_t)stride + (size_t)pc];
        if (a > 1.0e-11) {
            double rhs = tab[(size_t)r * (size_t)stride + (size_t)rhs_col];
            if (rhs < 0.0) rhs = 0.0;
            double ratio = rhs / a;
            double diff = ratio - best_ratio;
            if (best_r < 0 || diff < -1.0e-12 || (fabs(diff) <= 1.0e-12 && basis[r] < best_var)) {
                best_r = r;
                best_ratio = ratio;
                best_var = basis[r];
            }
        }
    }
    return best_r;
}

static int simplex_run(double* tab, int* basis, double* rc, int m_rows, int stride, int n_rc) {
    for (int it = 0; it < MOCK_MAX_ITERS; it++) {
        int pc = bland_enter(rc, n_rc);
        if (pc < 0) return -1;
        int pr = bland_leave(tab, basis, m_rows, stride, pc);
        if (pr < 0) return pc;
        pivot_op(tab, rc, m_rows, stride, n_rc, pr, pc);
        basis[pr] = pc;
    }
    return -2;
}

static MockResult lp_solve_bounds(const MockModel* m, const double* lo_b, const double* hi_b) {
    MockResult res;
    memset(&res, 0, sizeof res);
    int nv = m->n_vars;
    int nc = m->n_cons;
    for (int j = 0; j < nv; j++) {
        if (isnan(lo_b[j]) || isnan(hi_b[j]) || isnan(m->var_obj[j])) {
            res.status = ST_NUMERICAL;
            return res;
        }
        if (lo_b[j] > hi_b[j] + 1.0e-9) {
            res.status = ST_INFEASIBLE;
            return res;
        }
    }

    int* vkind = (int*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(int));
    int* zp1 = (int*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(int));
    int* zp2 = (int*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(int));
    double* shift = (double*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(double));
    int nz = 0;
    for (int j = 0; j < nv; j++) {
        zp2[j] = -1;
        if (!mock_is_neg_inf(lo_b[j])) {
            vkind[j] = 0;
            shift[j] = lo_b[j];
            zp1[j] = nz++;
        } else if (!mock_is_pos_inf(hi_b[j])) {
            vkind[j] = 1;
            shift[j] = hi_b[j];
            zp1[j] = nz++;
        } else {
            vkind[j] = 2;
            shift[j] = 0.0;
            zp1[j] = nz++;
            zp2[j] = nz++;
        }
    }

    int max_rows = 2 * nc + nv + 1;
    int* rtag = (int*)calloc((size_t)max_rows, sizeof(int));
    int* rkind = (int*)calloc((size_t)max_rows, sizeof(int));
    double* rsign = (double*)calloc((size_t)max_rows, sizeof(double));
    double* rrhs = (double*)calloc((size_t)max_rows, sizeof(double));
    int m_rows = 0;

    for (int i = 0; i < nc; i++) {
        double lo = m->con_lo[i];
        double hi = m->con_hi[i];
        int has_lo = !mock_is_neg_inf(lo);
        int has_hi = !mock_is_pos_inf(hi);
        int eq = has_lo && has_hi && fabs(hi - lo) <= 1.0e-12;
        if (eq) {
            double rhs = hi;
            for (int j = 0; j < nv; j++) rhs -= m->coef[(size_t)i * (size_t)nv + (size_t)j] * shift[j];
            double sgn = rhs < 0.0 ? -1.0 : 1.0;
            if (rhs < 0.0) rhs = -rhs;
            rtag[m_rows] = i; rkind[m_rows] = 2; rsign[m_rows] = sgn; rrhs[m_rows] = rhs; m_rows++;
        } else {
            if (has_hi) {
                double rhs = hi;
                for (int j = 0; j < nv; j++) rhs -= m->coef[(size_t)i * (size_t)nv + (size_t)j] * shift[j];
                double sgn = rhs < 0.0 ? -1.0 : 1.0;
                if (rhs < 0.0) rhs = -rhs;
                rtag[m_rows] = i; rkind[m_rows] = 0; rsign[m_rows] = sgn; rrhs[m_rows] = rhs; m_rows++;
            }
            if (has_lo) {
                double rhs = lo;
                for (int j = 0; j < nv; j++) rhs -= m->coef[(size_t)i * (size_t)nv + (size_t)j] * shift[j];
                double sgn = rhs < 0.0 ? -1.0 : 1.0;
                if (rhs < 0.0) rhs = -rhs;
                rtag[m_rows] = i; rkind[m_rows] = 1; rsign[m_rows] = sgn; rrhs[m_rows] = rhs; m_rows++;
            }
        }
    }
    for (int j = 0; j < nv; j++) {
        if (vkind[j] == 0 && !mock_is_pos_inf(hi_b[j])) {
            rtag[m_rows] = -1 - j; rkind[m_rows] = 0; rsign[m_rows] = 1.0; rrhs[m_rows] = hi_b[j] - lo_b[j]; m_rows++;
        }
    }

    if (m_rows == 0) {
        res.values = (double*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(double));
        res.duals = (double*)calloc((size_t)(nc > 0 ? nc : 1), sizeof(double));
        double obj = 0.0;
        for (int j = 0; j < nv; j++) {
            double c = m->var_obj[j];
            double ceff = m->maximize ? -c : c;
            if ((vkind[j] == 0 && ceff < -1.0e-12) || (vkind[j] == 1 && ceff > 1.0e-12) || (vkind[j] == 2 && fabs(ceff) > 1.0e-12)) {
                res.status = ST_UNBOUNDED;
                res.proof_len = nv;
                res.proof = (double*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(double));
                res.proof[j] = (vkind[j] == 1 || (vkind[j] == 2 && ceff > 0.0)) ? -1.0 : 1.0;
                goto done_lp;
            }
            res.values[j] = shift[j];
            obj += c * shift[j];
        }
        res.objective = obj;
        res.status = ST_OPTIMAL;
        goto done_lp;
    }

    int n_slacks = 0;
    for (int r = 0; r < m_rows; r++) if (rkind[r] != 2) n_slacks++;
    int n_cols = nz + n_slacks;
    int stride = n_cols + m_rows + 1;
    double* tab = (double*)calloc((size_t)m_rows * (size_t)stride, sizeof(double));
    int* basis = (int*)calloc((size_t)m_rows, sizeof(int));
    int slack_idx = nz;

    for (int r = 0; r < m_rows; r++) {
        double* row = tab + (size_t)r * (size_t)stride;
        if (rtag[r] < 0) {
            int vj = -1 - rtag[r];
            row[zp1[vj]] = 1.0;
        } else {
            for (int j = 0; j < nv; j++) {
                double a = m->coef[(size_t)rtag[r] * (size_t)nv + (size_t)j] * rsign[r];
                if (vkind[j] == 0) row[zp1[j]] = a;
                else if (vkind[j] == 1) row[zp1[j]] = -a;
                else { row[zp1[j]] = a; row[zp2[j]] = -a; }
            }
        }
        row[n_cols + r] = 1.0;
        row[stride - 1] = rrhs[r];
        basis[r] = n_cols + r;
        if (rkind[r] != 2) {
            double sc = (rkind[r] == 0) ? rsign[r] : -rsign[r];
            row[slack_idx] = sc;
            if (sc > 0.0) basis[r] = slack_idx;
            slack_idx++;
        }
    }

    /* Phase 1 */
    double* rc = (double*)calloc((size_t)(n_cols > 0 ? n_cols : 1), sizeof(double));
    int has_art = 0;
    for (int r = 0; r < m_rows; r++) {
        if (basis[r] >= n_cols) {
            has_art = 1;
            for (int j = 0; j < n_cols; j++) rc[j] -= tab[(size_t)r * (size_t)stride + (size_t)j];
        }
    }
    if (has_art) {
        int p1 = simplex_run(tab, basis, rc, m_rows, stride, n_cols);
        if (p1 == -2) { res.status = ST_ITER_LIMIT; goto free_tab; }
        if (p1 >= 0) { res.status = ST_NUMERICAL; goto free_tab; }
        double p1_sum = 0.0;
        for (int r = 0; r < m_rows; r++) if (basis[r] >= n_cols) p1_sum += tab[(size_t)r * (size_t)stride + (size_t)stride - 1];
        if (p1_sum > 1.0e-6) {
            res.status = ST_INFEASIBLE;
            res.proof_len = nc;
            res.proof = (double*)calloc((size_t)(nc > 0 ? nc : 1), sizeof(double));
            for (int k = 0; k < m_rows; k++) {
                if (rtag[k] >= 0) {
                    double yk = 0.0;
                    for (int r = 0; r < m_rows; r++) if (basis[r] >= n_cols) yk += tab[(size_t)r * (size_t)stride + (size_t)(n_cols + k)];
                    res.proof[rtag[k]] -= yk * rsign[k];
                }
            }
            goto free_tab;
        }
        for (int r = 0; r < m_rows; r++) {
            if (basis[r] >= n_cols) {
                for (int j = 0; j < n_cols; j++) {
                    if (fabs(tab[(size_t)r * (size_t)stride + (size_t)j]) > 1.0e-9) {
                        pivot_op(tab, rc, m_rows, stride, n_cols, r, j);
                        basis[r] = j;
                        break;
                    }
                }
            }
        }
    }

    /* Phase 2 */
    double* cost = (double*)calloc((size_t)(n_cols > 0 ? n_cols : 1), sizeof(double));
    for (int j = 0; j < nv; j++) {
        double c = m->var_obj[j];
        double ceff = m->maximize ? -c : c;
        if (vkind[j] == 0) cost[zp1[j]] = ceff;
        else if (vkind[j] == 1) cost[zp1[j]] = -ceff;
        else { cost[zp1[j]] = ceff; cost[zp2[j]] = -ceff; }
    }
    for (int j = 0; j < n_cols; j++) {
        double s = cost[j];
        for (int r = 0; r < m_rows; r++) {
            if (basis[r] < n_cols) s -= cost[basis[r]] * tab[(size_t)r * (size_t)stride + (size_t)j];
        }
        rc[j] = s;
    }
    int p2 = simplex_run(tab, basis, rc, m_rows, stride, n_cols);
    if (p2 == -2) { res.status = ST_ITER_LIMIT; free(cost); goto free_tab; }
    if (p2 >= 0) {
        res.status = ST_UNBOUNDED;
        res.proof_len = nv;
        res.proof = (double*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(double));
        double* dz = (double*)calloc((size_t)(nz > 0 ? nz : 1), sizeof(double));
        if (p2 < nz) dz[p2] = 1.0;
        for (int r = 0; r < m_rows; r++) {
            if (basis[r] < nz) dz[basis[r]] = -tab[(size_t)r * (size_t)stride + (size_t)p2];
        }
        for (int j = 0; j < nv; j++) {
            if (vkind[j] == 0) res.proof[j] = dz[zp1[j]];
            else if (vkind[j] == 1) res.proof[j] = -dz[zp1[j]];
            else res.proof[j] = dz[zp1[j]] - dz[zp2[j]];
        }
        free(dz);
        free(cost);
        goto free_tab;
    }

    double* z = (double*)calloc((size_t)(nz > 0 ? nz : 1), sizeof(double));
    for (int r = 0; r < m_rows; r++) {
        double rhs = tab[(size_t)r * (size_t)stride + (size_t)stride - 1];
        if (rhs < -1.0e-5) { res.status = ST_NUMERICAL; free(z); free(cost); goto free_tab; }
        if (basis[r] < nz) z[basis[r]] = rhs < 0.0 ? 0.0 : rhs;
    }
    res.values = (double*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(double));
    res.duals = (double*)calloc((size_t)(nc > 0 ? nc : 1), sizeof(double));
    double obj = 0.0;
    for (int j = 0; j < nv; j++) {
        double x = shift[j];
        if (vkind[j] == 0) x += z[zp1[j]];
        else if (vkind[j] == 1) x -= z[zp1[j]];
        else x = z[zp1[j]] - z[zp2[j]];
        if (isnan(x)) { res.status = ST_NUMERICAL; free(z); free(cost); goto free_tab; }
        res.values[j] = x;
        obj += m->var_obj[j] * x;
    }
    for (int k = 0; k < m_rows; k++) {
        if (rtag[k] >= 0) {
            double yk = 0.0;
            for (int r = 0; r < m_rows; r++) {
                if (basis[r] < n_cols) yk += cost[basis[r]] * tab[(size_t)r * (size_t)stride + (size_t)(n_cols + k)];
            }
            res.duals[rtag[k]] += m->maximize ? (-yk * rsign[k]) : (yk * rsign[k]);
        }
    }
    res.objective = obj;
    res.status = ST_OPTIMAL;
    free(z);
    free(cost);

free_tab:
    free(rc);
    free(tab);
    free(basis);
done_lp:
    free(vkind);
    free(zp1);
    free(zp2);
    free(shift);
    free(rtag);
    free(rkind);
    free(rsign);
    free(rrhs);
    return res;
}

static MockResult solve_mock_model(const MockModel* m, double time_limit_sec) {
    MockResult out;
    memset(&out, 0, sizeof out);
    if (apply_test_hooks(time_limit_sec)) {
        out.status = ST_DEADLINE;
        return out;
    }
    int nv = m->n_vars;
    int nc = m->n_cons;
    for (int i = 0; i < nc; i++) {
        if (isnan(m->con_lo[i]) || isnan(m->con_hi[i])) {
            out.status = ST_NUMERICAL;
            return out;
        }
        if (m->con_lo[i] > m->con_hi[i] + 1.0e-9) {
            out.status = ST_INFEASIBLE;
            return out;
        }
        for (int j = 0; j < nv; j++) {
            if (isnan(m->coef[(size_t)i * (size_t)nv + (size_t)j])) {
                out.status = ST_NUMERICAL;
                return out;
            }
        }
    }
    int has_int = 0;
    for (int j = 0; j < nv; j++) if (m->var_int[j]) has_int = 1;
    if (!has_int) {
        return lp_solve_bounds(m, m->var_lo, m->var_hi);
    }

    double* b0_lo = (double*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(double));
    double* b0_hi = (double*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(double));
    for (int j = 0; j < nv; j++) {
        b0_lo[j] = m->var_lo[j];
        b0_hi[j] = m->var_hi[j];
        if (m->var_int[j]) {
            if (!mock_is_neg_inf(b0_lo[j])) b0_lo[j] = ceil(b0_lo[j] - 1.0e-9);
            if (!mock_is_pos_inf(b0_hi[j])) b0_hi[j] = floor(b0_hi[j] + 1.0e-9);
            if (b0_lo[j] > b0_hi[j] + 1.0e-9) {
                free(b0_lo); free(b0_hi);
                out.status = ST_INFEASIBLE;
                return out;
            }
        }
    }

    size_t stk_cap = 64;
    size_t stk_len = 0;
    double* stk = (double*)malloc(stk_cap * (size_t)(2 * (nv > 0 ? nv : 1)) * sizeof(double));
    memcpy(stk, b0_lo, (size_t)nv * sizeof(double));
    memcpy(stk + nv, b0_hi, (size_t)nv * sizeof(double));
    stk_len = 1;
    free(b0_lo);
    free(b0_hi);

    double* cur_lo = (double*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(double));
    double* cur_hi = (double*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(double));
    int has_best = 0;
    double best_obj = 0.0;
    double* best_vals = (double*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(double));
    int nodes = 0;

    while (stk_len > 0 && nodes < MOCK_MAX_NODES) {
        stk_len--;
        double* top = stk + stk_len * (size_t)(2 * nv);
        if (nv > 0) {
            memcpy(cur_lo, top, (size_t)nv * sizeof(double));
            memcpy(cur_hi, top + nv, (size_t)nv * sizeof(double));
        }
        nodes++;
        MockResult lr = lp_solve_bounds(m, cur_lo, cur_hi);
        if (lr.status == ST_INFEASIBLE) {
            mock_result_free(&lr);
            continue;
        }
        if (lr.status == ST_UNBOUNDED) {
            if (!has_best) {
                free(stk); free(cur_lo); free(cur_hi); free(best_vals);
                return lr;
            }
            mock_result_free(&lr);
            continue;
        }
        if (lr.status != ST_OPTIMAL) {
            if (!has_best) {
                free(stk); free(cur_lo); free(cur_hi); free(best_vals);
                return lr;
            }
            mock_result_free(&lr);
            break;
        }
        double eff = m->maximize ? -lr.objective : lr.objective;
        double best_eff = m->maximize ? -best_obj : best_obj;
        if (!has_best || eff < best_eff - 1.0e-7) {
            int fk = -1;
            for (int j = 0; j < nv; j++) {
                if (m->var_int[j] && fabs(lr.values[j] - round(lr.values[j])) > 1.0e-6) {
                    fk = j;
                    break;
                }
            }
            if (fk < 0) {
                has_best = 1;
                best_obj = lr.objective;
                if (nv > 0) memcpy(best_vals, lr.values, (size_t)nv * sizeof(double));
            } else {
                double v = lr.values[fk];
                double fv = floor(v);
                double cv = fv + 1.0;
                if (stk_len + 2 >= stk_cap) {
                    stk_cap *= 2;
                    stk = (double*)realloc(stk, stk_cap * (size_t)(2 * nv) * sizeof(double));
                }
                int first_hi = (v - fv <= 0.5);
                for (int branch = 0; branch < 2; branch++) {
                    int do_lo = (first_hi && branch == 0) || (!first_hi && branch == 1);
                    if (do_lo && cv <= cur_hi[fk] + 1.0e-9) {
                        double* dst = stk + stk_len * (size_t)(2 * nv);
                        memcpy(dst, cur_lo, (size_t)nv * sizeof(double));
                        memcpy(dst + nv, cur_hi, (size_t)nv * sizeof(double));
                        dst[fk] = cv;
                        stk_len++;
                    } else if (!do_lo && fv >= cur_lo[fk] - 1.0e-9) {
                        double* dst = stk + stk_len * (size_t)(2 * nv);
                        memcpy(dst, cur_lo, (size_t)nv * sizeof(double));
                        memcpy(dst + nv, cur_hi, (size_t)nv * sizeof(double));
                        dst[nv + fk] = fv;
                        stk_len++;
                    }
                }
            }
        }
        mock_result_free(&lr);
    }
    free(cur_lo);
    free(cur_hi);
    if (!has_best) {
        free(stk);
        free(best_vals);
        out.status = (nodes >= MOCK_MAX_NODES) ? ST_ITER_LIMIT : ST_INFEASIBLE;
        return out;
    }
    out.status = (stk_len > 0) ? ST_FEASIBLE : ST_OPTIMAL;
    out.objective = best_obj;
    out.values = best_vals;
    out.duals = (double*)calloc((size_t)(nc > 0 ? nc : 1), sizeof(double));
    free(stk);
    return out;
}

/* ---------- Exported HiGHS C ABI ---------- */

typedef struct {
    MockModel model;
    MockResult res;
    double time_limit;
    int has_model;
    int has_res;
} MockHighs;

void* Highs_create(void) {
    MockHighs* h = (MockHighs*)calloc(1, sizeof(MockHighs));
    if (h) h->time_limit = -1.0;
    return h;
}

void Highs_destroy(void* highs) {
    MockHighs* h = (MockHighs*)highs;
    if (!h) return;
    free(h->model.var_lo);
    free(h->model.var_hi);
    free(h->model.var_obj);
    free(h->model.var_int);
    free(h->model.con_lo);
    free(h->model.con_hi);
    free(h->model.coef);
    mock_result_free(&h->res);
    free(h);
}

int Highs_setDoubleOptionValue(void* highs, const char* option, double value) {
    MockHighs* h = (MockHighs*)highs;
    if (!h || !option) return -1;
    if (strcmp(option, "time_limit") == 0) h->time_limit = value;
    return 0;
}

int Highs_setIntOptionValue(void* highs, const char* option, int value) {
    (void)highs; (void)option; (void)value;
    return 0;
}

int Highs_setBoolOptionValue(void* highs, const char* option, int value) {
    (void)highs; (void)option; (void)value;
    return 0;
}

static int highs_pass_common(
    void* highs, int num_col, int num_row, int num_nz, int a_format, int sense, double offset,
    const double* col_cost, const double* col_lower, const double* col_upper,
    const double* row_lower, const double* row_upper,
    const int* a_start, const int* a_index, const double* a_value,
    const int* integrality
) {
    (void)offset;
    MockHighs* h = (MockHighs*)highs;
    if (!h || num_col < 0 || num_row < 0 || num_nz < 0) return -1;
    free(h->model.var_lo); free(h->model.var_hi); free(h->model.var_obj); free(h->model.var_int);
    free(h->model.con_lo); free(h->model.con_hi); free(h->model.coef);
    memset(&h->model, 0, sizeof h->model);

    h->model.n_vars = num_col;
    h->model.n_cons = num_row;
    h->model.maximize = (sense == -1) ? 1 : 0;
    h->model.var_lo = (double*)calloc((size_t)(num_col > 0 ? num_col : 1), sizeof(double));
    h->model.var_hi = (double*)calloc((size_t)(num_col > 0 ? num_col : 1), sizeof(double));
    h->model.var_obj = (double*)calloc((size_t)(num_col > 0 ? num_col : 1), sizeof(double));
    h->model.var_int = (int*)calloc((size_t)(num_col > 0 ? num_col : 1), sizeof(int));
    h->model.con_lo = (double*)calloc((size_t)(num_row > 0 ? num_row : 1), sizeof(double));
    h->model.con_hi = (double*)calloc((size_t)(num_row > 0 ? num_row : 1), sizeof(double));
    size_t mat_n = (size_t)(num_row > 0 ? num_row : 1) * (size_t)(num_col > 0 ? num_col : 1);
    h->model.coef = (double*)calloc(mat_n, sizeof(double));

    for (int j = 0; j < num_col; j++) {
        h->model.var_lo[j] = col_lower ? col_lower[j] : 0.0;
        h->model.var_hi[j] = col_upper ? col_upper[j] : MOCK_INF;
        h->model.var_obj[j] = col_cost ? col_cost[j] : 0.0;
        h->model.var_int[j] = integrality ? integrality[j] : 0;
    }
    for (int i = 0; i < num_row; i++) {
        h->model.con_lo[i] = row_lower ? row_lower[i] : -MOCK_INF;
        h->model.con_hi[i] = row_upper ? row_upper[i] : MOCK_INF;
    }
    if (num_nz > 0 && a_start && a_index && a_value) {
        if (a_format == 1) { /* colwise CSC */
            for (int j = 0; j < num_col; j++) {
                int s = a_start[j];
                int e = (j + 1 < num_col) ? a_start[j + 1] : num_nz;
                for (int k = s; k < e; k++) {
                    int i = a_index[k];
                    if (i >= 0 && i < num_row) {
                        h->model.coef[(size_t)i * (size_t)num_col + (size_t)j] += a_value[k];
                    }
                }
            }
        } else { /* rowwise CSR */
            for (int i = 0; i < num_row; i++) {
                int s = a_start[i];
                int e = (i + 1 < num_row) ? a_start[i + 1] : num_nz;
                for (int k = s; k < e; k++) {
                    int j = a_index[k];
                    if (j >= 0 && j < num_col) {
                        h->model.coef[(size_t)i * (size_t)num_col + (size_t)j] += a_value[k];
                    }
                }
            }
        }
    }
    h->has_model = 1;
    return 0;
}

int Highs_passLp(
    void* highs, int num_col, int num_row, int num_nz, int a_format, int sense, double offset,
    const double* col_cost, const double* col_lower, const double* col_upper,
    const double* row_lower, const double* row_upper,
    const int* a_start, const int* a_index, const double* a_value
) {
    return highs_pass_common(highs, num_col, num_row, num_nz, a_format, sense, offset,
                             col_cost, col_lower, col_upper, row_lower, row_upper,
                             a_start, a_index, a_value, NULL);
}

int Highs_passMip(
    void* highs, int num_col, int num_row, int num_nz, int a_format, int sense, double offset,
    const double* col_cost, const double* col_lower, const double* col_upper,
    const double* row_lower, const double* row_upper,
    const int* a_start, const int* a_index, const double* a_value,
    const int* integrality
) {
    return highs_pass_common(highs, num_col, num_row, num_nz, a_format, sense, offset,
                             col_cost, col_lower, col_upper, row_lower, row_upper,
                             a_start, a_index, a_value, integrality);
}

int Highs_run(void* highs) {
    MockHighs* h = (MockHighs*)highs;
    if (!h || !h->has_model) return -1;
    mock_result_free(&h->res);
    h->res = solve_mock_model(&h->model, h->time_limit);
    h->has_res = 1;
    return 0;
}

int Highs_getModelStatus(void* highs) {
    MockHighs* h = (MockHighs*)highs;
    if (!h || !h->has_res) return 0;
    switch (h->res.status) {
        case ST_OPTIMAL: return 7;
        case ST_FEASIBLE: return 13;
        case ST_INFEASIBLE: return 8;
        case ST_UNBOUNDED: return 10;
        case ST_DEADLINE: return 13;
        case ST_ITER_LIMIT: return 14;
        default: return 0;
    }
}

int Highs_getSolution(void* highs, double* col_value, double* col_dual, double* row_value, double* row_dual) {
    MockHighs* h = (MockHighs*)highs;
    if (!h || !h->has_res) return -1;
    if (col_value && h->res.values && h->model.n_vars > 0) {
        memcpy(col_value, h->res.values, (size_t)h->model.n_vars * sizeof(double));
    }
    if (col_dual && h->model.n_vars > 0) {
        memset(col_dual, 0, (size_t)h->model.n_vars * sizeof(double));
    }
    if (row_value && h->model.n_cons > 0) {
        for (int i = 0; i < h->model.n_cons; i++) {
            double v = 0.0;
            for (int j = 0; j < h->model.n_vars; j++) {
                v += h->model.coef[(size_t)i * (size_t)h->model.n_vars + (size_t)j] * (h->res.values ? h->res.values[j] : 0.0);
            }
            row_value[i] = v;
        }
    }
    if (row_dual && h->res.duals && h->model.n_cons > 0) {
        memcpy(row_dual, h->res.duals, (size_t)h->model.n_cons * sizeof(double));
    }
    return 0;
}

int Highs_getDoubleInfoValue(void* highs, const char* info, double* value) {
    MockHighs* h = (MockHighs*)highs;
    if (!h || !h->has_res || !info || !value) return -1;
    if (strcmp(info, "objective_function_value") == 0) {
        *value = h->res.objective;
        return 0;
    }
    return -1;
}

/* ---------- Exported OR-Tools Proto3 C ABI ---------- */

typedef struct {
    uint8_t* data;
    size_t len;
    size_t cap;
} PbBuf;

static int pb_grow(PbBuf* b, size_t need) {
    if (b->len + need <= b->cap) return 1;
    size_t nc = b->cap ? b->cap * 2 : 128;
    while (nc < b->len + need) nc *= 2;
    uint8_t* nd = (uint8_t*)realloc(b->data, nc);
    if (!nd) return 0;
    b->data = nd;
    b->cap = nc;
    return 1;
}

static int pb_put_varint(PbBuf* b, uint64_t v) {
    if (!pb_grow(b, 10)) return 0;
    while (v >= 0x80u) {
        b->data[b->len++] = (uint8_t)((v & 0x7Fu) | 0x80u);
        v >>= 7;
    }
    b->data[b->len++] = (uint8_t)v;
    return 1;
}

static int pb_put_tag(PbBuf* b, int fnum, int wt) {
    return pb_put_varint(b, ((uint64_t)(uint32_t)fnum << 3) | (uint64_t)(wt & 7));
}

static int pb_put_f64(PbBuf* b, double d) {
    if (!pb_grow(b, 8)) return 0;
    uint64_t u = 0;
    memcpy(&u, &d, 8);
    for (int i = 0; i < 8; i++) b->data[b->len++] = (uint8_t)((u >> (8 * i)) & 0xFFu);
    return 1;
}

static int pb_put_str(PbBuf* b, int fnum, const char* s) {
    size_t n = strlen(s);
    if (!pb_put_tag(b, fnum, 2) || !pb_put_varint(b, (uint64_t)n) || !pb_grow(b, n)) return 0;
    if (n > 0) memcpy(b->data + b->len, s, n);
    b->len += n;
    return 1;
}

static int pb_get_varint(const uint8_t* p, size_t n, size_t* pos, uint64_t* out) {
    uint64_t v = 0;
    for (int i = 0; i < 10; i++) {
        if (*pos >= n) return 0;
        uint8_t b = p[(*pos)++];
        v |= (uint64_t)(b & 0x7Fu) << (i * 7);
        if ((b & 0x80u) == 0) { *out = v; return 1; }
    }
    return 0;
}

static int pb_get_f64(const uint8_t* p, size_t n, size_t* pos, double* out) {
    if (*pos + 8 > n) return 0;
    uint64_t u = 0;
    for (int i = 0; i < 8; i++) u |= (uint64_t)p[(*pos) + (size_t)i] << (8 * i);
    *pos += 8;
    memcpy(out, &u, 8);
    return 1;
}

static int pb_skip(const uint8_t* p, size_t n, size_t* pos, int wt) {
    uint64_t v = 0;
    if (wt == 0) return pb_get_varint(p, n, pos, &v);
    if (wt == 1) { if (*pos + 8 > n) return 0; *pos += 8; return 1; }
    if (wt == 2) {
        if (!pb_get_varint(p, n, pos, &v) || v > n - *pos) return 0;
        *pos += (size_t)v;
        return 1;
    }
    if (wt == 5) { if (*pos + 4 > n) return 0; *pos += 4; return 1; }
    return 0;
}

typedef struct {
    double lo, hi, obj;
    int is_int;
} PbVar;

typedef struct {
    double lo, hi;
    int* idx;
    double* coef;
    int len;
    int cap;
} PbCon;

static int parse_mp_var(const uint8_t* p, size_t n, PbVar* v) {
    v->lo = 0.0; v->hi = 0.0; v->obj = 0.0; v->is_int = 0;
    size_t pos = 0;
    while (pos < n) {
        uint64_t tag = 0;
        if (!pb_get_varint(p, n, &pos, &tag)) return 0;
        int fn = (int)(tag >> 3);
        int wt = (int)(tag & 7);
        if (fn == 1 && wt == 1) { if (!pb_get_f64(p, n, &pos, &v->lo)) return 0; }
        else if (fn == 2 && wt == 1) { if (!pb_get_f64(p, n, &pos, &v->hi)) return 0; }
        else if (fn == 3 && wt == 1) { if (!pb_get_f64(p, n, &pos, &v->obj)) return 0; }
        else if (fn == 4 && wt == 0) { uint64_t b = 0; if (!pb_get_varint(p, n, &pos, &b)) return 0; v->is_int = (b != 0); }
        else { if (!pb_skip(p, n, &pos, wt)) return 0; }
    }
    return 1;
}

static int parse_mp_con(const uint8_t* p, size_t n, PbCon* c) {
    memset(c, 0, sizeof *c);
    c->lo = -MOCK_INF; c->hi = MOCK_INF;
    int n_idx = 0, cap_idx = 0;
    int n_coef = 0, cap_coef = 0;
    size_t pos = 0;
    while (pos < n) {
        uint64_t tag = 0;
        if (!pb_get_varint(p, n, &pos, &tag)) return 0;
        int fn = (int)(tag >> 3);
        int wt = (int)(tag & 7);
        if (fn == 2 && wt == 1) { if (!pb_get_f64(p, n, &pos, &c->lo)) return 0; }
        else if (fn == 3 && wt == 1) { if (!pb_get_f64(p, n, &pos, &c->hi)) return 0; }
        else if (fn == 6 && wt == 0) {
            uint64_t vi = 0;
            if (!pb_get_varint(p, n, &pos, &vi)) return 0;
            if (n_idx == cap_idx) { cap_idx = cap_idx ? cap_idx * 2 : 8; c->idx = (int*)realloc(c->idx, (size_t)cap_idx * sizeof(int)); }
            c->idx[n_idx++] = (int)(int32_t)(uint32_t)vi;
        } else if (fn == 6 && wt == 2) {
            uint64_t sl = 0;
            if (!pb_get_varint(p, n, &pos, &sl) || sl > n - pos) return 0;
            size_t end = pos + (size_t)sl;
            while (pos < end) {
                uint64_t vi = 0;
                if (!pb_get_varint(p, n, &pos, &vi)) return 0;
                if (n_idx == cap_idx) { cap_idx = cap_idx ? cap_idx * 2 : 8; c->idx = (int*)realloc(c->idx, (size_t)cap_idx * sizeof(int)); }
                c->idx[n_idx++] = (int)(int32_t)(uint32_t)vi;
            }
        } else if (fn == 7 && wt == 1) {
            double cf = 0.0;
            if (!pb_get_f64(p, n, &pos, &cf)) return 0;
            if (n_coef == cap_coef) { cap_coef = cap_coef ? cap_coef * 2 : 8; c->coef = (double*)realloc(c->coef, (size_t)cap_coef * sizeof(double)); }
            c->coef[n_coef++] = cf;
        } else if (fn == 7 && wt == 2) {
            uint64_t sl = 0;
            if (!pb_get_varint(p, n, &pos, &sl) || sl > n - pos) return 0;
            size_t end = pos + (size_t)sl;
            while (pos + 8 <= end) {
                double cf = 0.0;
                if (!pb_get_f64(p, n, &pos, &cf)) return 0;
                if (n_coef == cap_coef) { cap_coef = cap_coef ? cap_coef * 2 : 8; c->coef = (double*)realloc(c->coef, (size_t)cap_coef * sizeof(double)); }
                c->coef[n_coef++] = cf;
            }
            pos = end;
        } else {
            if (!pb_skip(p, n, &pos, wt)) return 0;
        }
    }
    c->len = n_idx < n_coef ? n_idx : n_coef;
    return 1;
}

int ortools_solve_proto3(const uint8_t* req, size_t req_len, uint8_t** resp_out, size_t* resp_len_out) {
    if (!req || !resp_out || !resp_len_out) return -1;
    *resp_out = NULL;
    *resp_len_out = 0;

    PbVar* vars = NULL; int nv = 0, cap_v = 0;
    PbCon* cons = NULL; int nc = 0, cap_c = 0;
    int maximize = 0;
    double time_limit = -1.0;

    size_t pos = 0;
    while (pos < req_len) {
        uint64_t tag = 0;
        if (!pb_get_varint(req, req_len, &pos, &tag)) goto parse_err;
        int fn = (int)(tag >> 3);
        int wt = (int)(tag & 7);
        if (fn == 1 && wt == 2) {
            uint64_t mlen = 0;
            if (!pb_get_varint(req, req_len, &pos, &mlen) || mlen > req_len - pos) goto parse_err;
            const uint8_t* mp = req + pos;
            size_t mn = (size_t)mlen;
            size_t mpos = 0;
            while (mpos < mn) {
                uint64_t mtag = 0;
                if (!pb_get_varint(mp, mn, &mpos, &mtag)) goto parse_err;
                int mfn = (int)(mtag >> 3);
                int mwt = (int)(mtag & 7);
                if (mfn == 1 && mwt == 0) {
                    uint64_t mx = 0;
                    if (!pb_get_varint(mp, mn, &mpos, &mx)) goto parse_err;
                    maximize = (mx != 0);
                } else if (mfn == 3 && mwt == 2) {
                    uint64_t vlen = 0;
                    if (!pb_get_varint(mp, mn, &mpos, &vlen) || vlen > mn - mpos) goto parse_err;
                    if (nv == cap_v) { cap_v = cap_v ? cap_v * 2 : 8; vars = (PbVar*)realloc(vars, (size_t)cap_v * sizeof(PbVar)); }
                    if (!parse_mp_var(mp + mpos, (size_t)vlen, &vars[nv++])) goto parse_err;
                    mpos += (size_t)vlen;
                } else if (mfn == 4 && mwt == 2) {
                    uint64_t clen = 0;
                    if (!pb_get_varint(mp, mn, &mpos, &clen) || clen > mn - mpos) goto parse_err;
                    if (nc == cap_c) { cap_c = cap_c ? cap_c * 2 : 8; cons = (PbCon*)realloc(cons, (size_t)cap_c * sizeof(PbCon)); }
                    if (!parse_mp_con(mp + mpos, (size_t)clen, &cons[nc++])) goto parse_err;
                    mpos += (size_t)clen;
                } else {
                    if (!pb_skip(mp, mn, &mpos, mwt)) goto parse_err;
                }
            }
            pos += (size_t)mlen;
        } else if (fn == 3 && wt == 1) {
            if (!pb_get_f64(req, req_len, &pos, &time_limit)) goto parse_err;
        } else {
            if (!pb_skip(req, req_len, &pos, wt)) goto parse_err;
        }
    }

    MockModel model;
    memset(&model, 0, sizeof model);
    model.n_vars = nv;
    model.n_cons = nc;
    model.maximize = maximize;
    model.var_lo = (double*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(double));
    model.var_hi = (double*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(double));
    model.var_obj = (double*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(double));
    model.var_int = (int*)calloc((size_t)(nv > 0 ? nv : 1), sizeof(int));
    model.con_lo = (double*)calloc((size_t)(nc > 0 ? nc : 1), sizeof(double));
    model.con_hi = (double*)calloc((size_t)(nc > 0 ? nc : 1), sizeof(double));
    model.coef = (double*)calloc((size_t)(nc > 0 ? nc : 1) * (size_t)(nv > 0 ? nv : 1), sizeof(double));
    for (int j = 0; j < nv; j++) {
        model.var_lo[j] = vars[j].lo;
        model.var_hi[j] = vars[j].hi;
        model.var_obj[j] = vars[j].obj;
        model.var_int[j] = vars[j].is_int;
    }
    for (int i = 0; i < nc; i++) {
        model.con_lo[i] = cons[i].lo;
        model.con_hi[i] = cons[i].hi;
        for (int k = 0; k < cons[i].len; k++) {
            int j = cons[i].idx[k];
            if (j >= 0 && j < nv) model.coef[(size_t)i * (size_t)nv + (size_t)j] += cons[i].coef[k];
        }
    }

    MockResult mr = solve_mock_model(&model, time_limit);

    PbBuf out;
    memset(&out, 0, sizeof out);
    uint64_t mp_status = 4; /* ABNORMAL */
    const char* status_str = "OK";
    if (mr.status == ST_OPTIMAL) mp_status = 0;
    else if (mr.status == ST_FEASIBLE) mp_status = 1;
    else if (mr.status == ST_INFEASIBLE) mp_status = 2;
    else if (mr.status == ST_UNBOUNDED) mp_status = 3;
    else if (mr.status == ST_DEADLINE) { mp_status = 6; status_str = "TIME_LIMIT"; }
    else if (mr.status == ST_ITER_LIMIT) { mp_status = 6; status_str = "ITERATION_LIMIT"; }

    pb_put_tag(&out, 1, 0); pb_put_varint(&out, mp_status);
    if (mr.status == ST_OPTIMAL || mr.status == ST_FEASIBLE) {
        pb_put_tag(&out, 2, 1); pb_put_f64(&out, mr.objective);
        for (int j = 0; j < nv; j++) {
            pb_put_tag(&out, 3, 1); pb_put_f64(&out, mr.values ? mr.values[j] : 0.0);
        }
        for (int i = 0; i < nc; i++) {
            pb_put_tag(&out, 4, 1); pb_put_f64(&out, mr.duals ? mr.duals[i] : 0.0);
        }
    }
    pb_put_str(&out, 5, status_str);

    *resp_out = out.data;
    *resp_len_out = out.len;

    mock_result_free(&mr);
    free(model.var_lo); free(model.var_hi); free(model.var_obj); free(model.var_int);
    free(model.con_lo); free(model.con_hi); free(model.coef);
    for (int i = 0; i < nc; i++) { free(cons[i].idx); free(cons[i].coef); }
    free(cons); free(vars);
    return 0;

parse_err:
    for (int i = 0; i < nc; i++) { free(cons[i].idx); free(cons[i].coef); }
    free(cons); free(vars);
    return -1;
}

void ortools_free_proto3(uint8_t* resp) {
    free(resp);
}
"#;

fn build_mock_solver_lib(dir: &Path) -> PathBuf {
    let src = dir.join("mock_opt_solver.c");
    let so = dir.join("libmock_opt.so");
    std::fs::write(&src, MOCK_SOLVER_C).expect("write mock_opt_solver.c");
    let mut cmd = Command::new("cc");
    cmd.args([
        "-std=c11",
        "-O2",
        "-Wall",
        "-Wextra",
        "-Wno-unused-parameter",
        "-Werror",
        "-fPIC",
        "-shared",
        "-o",
    ])
    .arg(&so)
    .arg(&src)
    .arg("-lm");
    let out = output_within(&mut cmd, scaled(60), "cc mock_opt_solver.c").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.status.code(), Some(0), "mock_opt_solver compile failed:\n{}", report(&out));
    so
}

fn compile_emit_c_with_opt(cm_path: &Path, dir: &Path, name: &str, san: bool) -> PathBuf {
    let c_path = dir.join(format!("{name}.c"));
    let bin_path = dir.join(name);
    let emit = run_in(
        dir,
        &["--emit-c", cm_path.to_str().unwrap(), "-o", c_path.to_str().unwrap()],
        &[],
        scaled(120),
    );
    assert_eq!(emit.status.code(), Some(0), "emit-c {name} failed:\n{}", report(&emit));

    let opt_dir = repo().join("std/opt");
    let highs_o = dir.join("cm_opt_highs.o");
    let ortools_o = dir.join("cm_opt_ortools.o");
    for (src_name, obj_path) in [
        ("cm_opt_highs.c", &highs_o),
        ("cm_opt_ortools.c", &ortools_o),
    ] {
        let mut c_obj = Command::new(san_cc());
        if san {
            c_obj.args(SAN_FLAGS.split_whitespace());
        } else {
            c_obj.arg("-O2");
        }
        c_obj
            .args([
                "-std=c11",
                "-Wall",
                "-Wextra",
                "-Wno-unused-parameter",
                "-Werror",
                "-c",
            ])
            .arg(opt_dir.join(src_name))
            .arg("-o")
            .arg(obj_path);
        let o_res = output_within(&mut c_obj, scaled(60), &format!("cc {src_name}"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(o_res.status.code(), Some(0), "cc {src_name} failed:\n{}", report(&o_res));
    }

    let mut cc = Command::new(san_cc());
    if san {
        cc.args(SAN_FLAGS.split_whitespace());
    } else {
        let def = std::fs::read_to_string(repo().join("tools/default_cflags.txt")).expect("default_cflags");
        let fp = std::fs::read_to_string(repo().join("tools/fp_cflags.txt")).expect("fp_cflags");
        cc.args(def.split_whitespace()).args(fp.split_whitespace());
    }
    cc.args(["-std=gnu11", "-Wall", "-Werror", "-o"])
        .arg(&bin_path)
        .arg(&c_path)
        .arg(&highs_o)
        .arg(&ortools_o)
        .args(["-ldl", "-pthread", "-lm"]);
    let cc_out = output_within(&mut cc, scaled(120), &format!("cc {name}")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cc_out.status.code(), Some(0), "cc {name} failed:\n{}", report(&cc_out));
    bin_path
}

fn run_bin(bin: &Path, env: &[(&str, &str)], san: bool, limit: Duration) -> (Output, Duration) {
    let mut cmd = Command::new(bin);
    if san {
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let t0 = Instant::now();
    let out = output_within(&mut cmd, limit, &bin.display().to_string()).unwrap_or_else(|e| panic!("{e}"));
    (out, t0.elapsed())
}

const CORPUS_MAIN_CM: &str = r#"import std.opt.status;
import std.opt.model;
import std.opt.micro_simplex;
import std.opt.highs;
import std.opt.ortools;

fn _near(a: Float, b: Float, tol: Float): Bool {
    abs(a - b) <= tol
}

fn _status_code(r: SolveStatus): Int {
    match r {
        SolveStatus::Optimal(_) => 0,
        SolveStatus::Feasible(_, _) => 1,
        SolveStatus::Infeasible(_) => 2,
        SolveStatus::Unbounded(_) => 3,
        SolveStatus::Aborted(why) => match why {
            AbortReason::Deadline => 10,
            AbortReason::IterationLimit => 11,
            AbortReason::NumericalTrouble => 12,
            AbortReason::ModelTooLarge => 13,
            AbortReason::SolverMissing => 14,
        },
    }
}

fn _check_opt(label: Str, r: SolveStatus, want_obj: Float, want_scaled: Int, check_duals: Bool, d0: Float, d1: Float): Bool {
    match r {
        SolveStatus::Optimal(sol) => {
            if !_near(sol.objective, want_obj, 1.0e-6) {
                print("FAIL", label, "obj", sol.objective, "want", want_obj);
                return false;
            }
            if want_scaled >= 0 && sol.objective_scaled != want_scaled {
                print("FAIL", label, "scaled", sol.objective_scaled, "want", want_scaled);
                return false;
            }
            if check_duals {
                if !_near(sol.duals[0], d0, 1.0e-6) || !_near(sol.duals[1], d1, 1.0e-6) {
                    print("FAIL", label, "duals", sol.duals[0], sol.duals[1]);
                    return false;
                }
            }
            true
        },
        SolveStatus::Feasible(_, _) => {
            print("FAIL", label, "code", 1);
            false
        },
        SolveStatus::Infeasible(_) => {
            print("FAIL", label, "code", 2);
            false
        },
        SolveStatus::Unbounded(_) => {
            print("FAIL", label, "code", 3);
            false
        },
        SolveStatus::Aborted(why) => {
            let code = match why {
                AbortReason::Deadline => 10,
                AbortReason::IterationLimit => 11,
                AbortReason::NumericalTrouble => 12,
                AbortReason::ModelTooLarge => 13,
                AbortReason::SolverMissing => 14,
            };
            print("FAIL", label, "code", code);
            false
        },
    }
}

fn _check_all_opt(label: Str, m: borrow Bytes, want_obj: Float, want_scaled: Int, check_duals: Bool, d0: Float, d1: Float) with Suspend, Foreign[Highs], Foreign[Ortools] {
    let ok1 = _check_opt(label + "_micro", micro_solve(m, 5000), want_obj, want_scaled, check_duals, d0, d1);
    let ok2 = _check_opt(label + "_highs", highs_solve(m, 5000), want_obj, want_scaled, check_duals, d0, d1);
    let ok3 = _check_opt(label + "_highs_iso", highs_solve_isolated(m, 5000), want_obj, want_scaled, check_duals, d0, d1);
    let ok4 = _check_opt(label + "_ortools", ortools_solve(m, 5000), want_obj, want_scaled, check_duals, d0, d1);
    let ok5 = _check_opt(label + "_ortools_iso", ortools_solve_isolated(m, 5000), want_obj, want_scaled, check_duals, d0, d1);
    if ok1 && ok2 && ok3 && ok4 && ok5 {
        print("PASS", label);
    }
}

fn _check_all_code(label: Str, m: borrow Bytes, want_code: Int) with Suspend, Foreign[Highs], Foreign[Ortools] {
    let c1 = _status_code(micro_solve(m, 5000));
    let c2 = _status_code(highs_solve(m, 5000));
    let c3 = _status_code(highs_solve_isolated(m, 5000));
    let c4 = _status_code(ortools_solve(m, 5000));
    let c5 = _status_code(ortools_solve_isolated(m, 5000));
    if c1 == want_code && c2 == want_code && c3 == want_code && c4 == want_code && c5 == want_code {
        print("PASS", label);
    } else {
        print("FAIL", label, c1, c2, c3, c4, c5);
    }
}

pub fn main() with Suspend, Foreign[Highs], Foreign[Ortools] {
    // 1. Duals 1: max 3*x0 + 2*x1 s.t. x0+x1<=4, x0<=2, x>=0 => obj=10, duals=(2,1)
    var m1 = opt_new(2, 2);
    discard opt_sense(m1, Sense::Maximize);
    let x0 = opt_var_f(m1, 0.0, opt_inf(), false);
    let x1 = opt_var_f(m1, 0.0, opt_inf(), false);
    discard opt_objective_f(m1, x0, 3.0);
    discard opt_objective_f(m1, x1, 2.0);
    let c0 = opt_con_f(m1, opt_neg_inf(), 4.0);
    discard opt_coef_f(m1, c0, x0, 1.0);
    discard opt_coef_f(m1, c0, x1, 1.0);
    let c1 = opt_con_f(m1, opt_neg_inf(), 2.0);
    discard opt_coef_f(m1, c1, x0, 1.0);
    _check_all_opt("lp_max_duals1", m1, 10.0, 10, true, 2.0, 1.0);

    // 2. Duals 2: min 3*x0 + 2*x1 s.t. x0+x1>=4, x0>=1, x>=0 => obj=9, duals=(2,1)
    var m2 = opt_new(2, 2);
    let y0 = opt_var_f(m2, 0.0, opt_inf(), false);
    let y1 = opt_var_f(m2, 0.0, opt_inf(), false);
    discard opt_objective_f(m2, y0, 3.0);
    discard opt_objective_f(m2, y1, 2.0);
    let d0 = opt_con_f(m2, 4.0, opt_inf());
    discard opt_coef_f(m2, d0, y0, 1.0);
    discard opt_coef_f(m2, d0, y1, 1.0);
    let d1 = opt_con_f(m2, 1.0, opt_inf());
    discard opt_coef_f(m2, d1, y0, 1.0);
    _check_all_opt("lp_min_duals2", m2, 9.0, 9, true, 2.0, 1.0);

    // 3. Duals 3 (free + negative + ranged): min 2*x0 - 3*x1 + x2; x0+x1==3, 2<=x0-x2<=10 => obj=7, duals=(-3,5)
    var m3 = opt_new(3, 2);
    let z0 = opt_var_f(m3, opt_neg_inf(), opt_inf(), false);
    let z1 = opt_var_f(m3, -2.0, 5.0, false);
    let z2 = opt_var_f(m3, 1.0, 4.0, false);
    discard opt_objective_f(m3, z0, 2.0);
    discard opt_objective_f(m3, z1, -3.0);
    discard opt_objective_f(m3, z2, 1.0);
    let e0 = opt_con_f(m3, 3.0, 3.0);
    discard opt_coef_f(m3, e0, z0, 1.0);
    discard opt_coef_f(m3, e0, z1, 1.0);
    let e1 = opt_con_f(m3, 2.0, 10.0);
    discard opt_coef_f(m3, e1, z0, 1.0);
    discard opt_coef_f(m3, e1, z2, -1.0);
    _check_all_opt("lp_ranged_duals3", m3, 7.0, 7, true, -3.0, 5.0);

    // 4. Money scale=2: min 105*x0 + 250*x1 => obj=7.1, scaled=710
    var m4 = opt_new(2, 1);
    discard opt_scale(m4, 2);
    let s0 = opt_var(m4, 100, 500, false);
    let s1 = opt_var(m4, 200, 600, false);
    discard opt_objective(m4, s0, 105);
    discard opt_objective(m4, s1, 250);
    let sc0 = opt_con(m4, 400, opt_inf_int());
    discard opt_coef(m4, sc0, s0, 100);
    discard opt_coef(m4, sc0, s1, 100);
    _check_all_opt("money_scale", m4, 7.1, 710, false, 0.0, 0.0);

    // 5. Degenerate LP
    var m5 = opt_new(2, 4);
    discard opt_sense(m5, Sense::Maximize);
    let g0 = opt_var_f(m5, 0.0, opt_inf(), false);
    let g1 = opt_var_f(m5, 0.0, opt_inf(), false);
    discard opt_objective_f(m5, g0, 2.0);
    discard opt_objective_f(m5, g1, 1.0);
    let gc0 = opt_con_f(m5, opt_neg_inf(), 4.0);
    discard opt_coef_f(m5, gc0, g0, 1.0); discard opt_coef_f(m5, gc0, g1, 1.0);
    let gc1 = opt_con_f(m5, opt_neg_inf(), 2.0);
    discard opt_coef_f(m5, gc1, g0, 1.0);
    let gc2 = opt_con_f(m5, opt_neg_inf(), 2.0);
    discard opt_coef_f(m5, gc2, g1, 1.0);
    let gc3 = opt_con_f(m5, opt_neg_inf(), 0.0);
    discard opt_coef_f(m5, gc3, g0, 1.0); discard opt_coef_f(m5, gc3, g1, -1.0);
    _check_all_opt("degenerate_lp", m5, 6.0, 6, false, 0.0, 0.0);

    // 6. Beale cycling LP
    var m6 = opt_new(4, 3);
    let b0 = opt_var_f(m6, 0.0, opt_inf(), false);
    let b1 = opt_var_f(m6, 0.0, opt_inf(), false);
    let b2 = opt_var_f(m6, 0.0, opt_inf(), false);
    let b3 = opt_var_f(m6, 0.0, opt_inf(), false);
    discard opt_objective_f(m6, b0, -0.75);
    discard opt_objective_f(m6, b1, 20.0);
    discard opt_objective_f(m6, b2, -0.5);
    discard opt_objective_f(m6, b3, 6.0);
    let bc0 = opt_con_f(m6, opt_neg_inf(), 0.0);
    discard opt_coef_f(m6, bc0, b0, 0.25); discard opt_coef_f(m6, bc0, b1, -8.0); discard opt_coef_f(m6, bc0, b2, -1.0); discard opt_coef_f(m6, bc0, b3, 9.0);
    let bc1 = opt_con_f(m6, opt_neg_inf(), 0.0);
    discard opt_coef_f(m6, bc1, b0, 0.5); discard opt_coef_f(m6, bc1, b1, -12.0); discard opt_coef_f(m6, bc1, b2, -0.5); discard opt_coef_f(m6, bc1, b3, 3.0);
    let bc2 = opt_con_f(m6, opt_neg_inf(), 1.0);
    discard opt_coef_f(m6, bc2, b2, 1.0);
    _check_all_opt("beale_cycling", m6, -1.25, -1, false, 0.0, 0.0);

    // 7. Infeasible
    var m7 = opt_new(2, 2);
    let i0 = opt_var_f(m7, 0.0, opt_inf(), false);
    let i1 = opt_var_f(m7, 0.0, opt_inf(), false);
    discard opt_objective_f(m7, i0, 1.0); discard opt_objective_f(m7, i1, 1.0);
    let ic0 = opt_con_f(m7, opt_neg_inf(), 2.0);
    discard opt_coef_f(m7, ic0, i0, 1.0); discard opt_coef_f(m7, ic0, i1, 1.0);
    let ic1 = opt_con_f(m7, 5.0, opt_inf());
    discard opt_coef_f(m7, ic1, i0, 1.0); discard opt_coef_f(m7, ic1, i1, 1.0);
    _check_all_code("infeasible", m7, 2);

    // 8. Unbounded
    var m8 = opt_new(2, 1);
    let u0 = opt_var_f(m8, 0.0, opt_inf(), false);
    let u1 = opt_var_f(m8, 0.0, opt_inf(), false);
    discard opt_objective_f(m8, u0, -1.0); discard opt_objective_f(m8, u1, -2.0);
    let uc0 = opt_con_f(m8, opt_neg_inf(), 1.0);
    discard opt_coef_f(m8, uc0, u0, -1.0); discard opt_coef_f(m8, uc0, u1, 1.0);
    _check_all_code("unbounded", m8, 3);

    // 9. MILP pure integer knapsack => obj=40
    var m9 = opt_new(2, 2);
    discard opt_sense(m9, Sense::Maximize);
    let k0 = opt_var_f(m9, 0.0, opt_inf(), true);
    let k1 = opt_var_f(m9, 0.0, opt_inf(), true);
    discard opt_objective_f(m9, k0, 5.0); discard opt_objective_f(m9, k1, 8.0);
    let kc0 = opt_con_f(m9, opt_neg_inf(), 6.0);
    discard opt_coef_f(m9, kc0, k0, 1.0); discard opt_coef_f(m9, kc0, k1, 1.0);
    let kc1 = opt_con_f(m9, opt_neg_inf(), 45.0);
    discard opt_coef_f(m9, kc1, k0, 5.0); discard opt_coef_f(m9, kc1, k1, 9.0);
    _check_all_opt("milp_knapsack", m9, 40.0, 40, false, 0.0, 0.0);

    // 10. MILP mixed => obj=23
    var m10 = opt_new(2, 1);
    let mx0 = opt_var_f(m10, 0.0, 5.0, true);
    let mx1 = opt_var_f(m10, 0.0, 2.5, false);
    discard opt_objective_f(m10, mx0, 10.0); discard opt_objective_f(m10, mx1, 3.0);
    let mc0 = opt_con_f(m10, 5.0, opt_inf());
    discard opt_coef_f(m10, mc0, mx0, 2.0); discard opt_coef_f(m10, mc0, mx1, 1.0);
    _check_all_opt("milp_mixed", m10, 23.0, 23, false, 0.0, 0.0);

    // 11. MILP infeasible
    var m11 = opt_new(2, 1);
    let f0 = opt_var_f(m11, 0.0, 1.0, true);
    let f1 = opt_var_f(m11, 0.0, 1.0, true);
    discard opt_objective_f(m11, f0, 1.0); discard opt_objective_f(m11, f1, 1.0);
    let fc0 = opt_con_f(m11, 1.0, 1.0);
    discard opt_coef_f(m11, fc0, f0, 2.0); discard opt_coef_f(m11, fc0, f1, 2.0);
    _check_all_code("milp_infeasible", m11, 2);

    // 12. Explicit OrtoolsEngine::Pdlp and OrtoolsEngine::CpSat dispatch
    let pdlp_st = _status_code(ortools_solve_with(m1, OrtoolsEngine::Pdlp, 5000));
    let cpsat_st = _status_code(ortools_solve_with(m9, OrtoolsEngine::CpSat, 5000));
    if pdlp_st == 0 && cpsat_st == 0 {
        print("PASS", "ortools_engines");
    } else {
        print("FAIL", "ortools_engines", pdlp_st, cpsat_st);
    }

    print("CORPUS_DONE");
}
"#;

#[test]
fn tier1_and_tier2_highs_ortools_agree_on_corpus_and_duals() {
    let dir = fresh_dir("corpus");
    let so = build_mock_solver_lib(&dir);
    let cm = dir.join("corpus.cm");
    std::fs::write(&cm, CORPUS_MAIN_CM).unwrap();

    let env = [
        ("CAIMAN_HIGHS_LIB", so.to_str().unwrap()),
        ("CAIMAN_ORTOOLS_LIB", so.to_str().unwrap()),
    ];

    let want = "\
PASS lp_max_duals1
PASS lp_min_duals2
PASS lp_ranged_duals3
PASS money_scale
PASS degenerate_lp
PASS beale_cycling
PASS infeasible
PASS unbounded
PASS milp_knapsack
PASS milp_mixed
PASS milp_infeasible
PASS ortools_engines
CORPUS_DONE
";

    let bin_opt = compile_emit_c_with_opt(&cm, &dir, "corpus_opt", false);
    let (out_opt, dt_opt) = run_bin(&bin_opt, &env, false, scaled(60));
    assert_eq!(out_opt.status.code(), Some(0), "{}", report(&out_opt));
    assert_eq!(text(&out_opt.stdout), want, "{}", report(&out_opt));
    eprintln!("opt_pkg corpus (-O2): {:.1} ms", dt_opt.as_secs_f64() * 1000.0);

    let bin_san = compile_emit_c_with_opt(&cm, &dir, "corpus_san", true);
    let (out_san, dt_san) = run_bin(&bin_san, &env, true, scaled(120));
    assert_eq!(out_san.status.code(), Some(0), "{}", report(&out_san));
    assert_eq!(text(&out_san.stdout), want, "{}", report(&out_san));
    assert_clean_san(&out_san);
    eprintln!("opt_pkg corpus (ASan+UBSan+LSan): {:.1} ms", dt_san.as_secs_f64() * 1000.0);
}

#[test]
fn f3_deadline_expiry_does_not_stall_sibling_riverflow() {
    let dir = fresh_dir("f3_deadline");
    let so = build_mock_solver_lib(&dir);
    let cm = dir.join("deadline.cm");
    std::fs::write(
        &cm,
        r#"import std.opt.status;
import std.opt.model;
import std.opt.highs;
import std.opt.ortools;

fn _small(): Bytes {
    var m = opt_new(1, 1);
    let x = opt_var_f(m, 0.0, 10.0, false);
    discard opt_objective_f(m, x, 1.0);
    let c = opt_con_f(m, 2.0, opt_inf());
    discard opt_coef_f(m, c, x, 1.0);
    m
}

fn _sibling(ch: Channel[Int]): Int with Suspend {
    var acc = 0;
    var i = 0;
    while i < 5 {
        yield();
        acc = acc + i;
        i = i + 1;
    }
    discard send(ch, acc);
    acc
}

fn _run_highs_dl(): Int with Suspend, Foreign[Highs] {
    let m = _small();
    match highs_solve(m, 120) {
        SolveStatus::Aborted(why) => match why {
            AbortReason::Deadline => 1,
            _ => 0,
        },
        _ => 0,
    }
}

fn _run_ortools_dl(): Int with Suspend, Foreign[Ortools] {
    let m = _small();
    match ortools_solve(m, 120) {
        SolveStatus::Aborted(why) => match why {
            AbortReason::Deadline => 1,
            _ => 0,
        },
        _ => 0,
    }
}

pub fn main() with Spawn, Suspend, Foreign[Highs], Foreign[Ortools] {
    let ch: Channel[Int] = channel(2, Block);
    let h_sib = spawn _sibling(ch.clone());
    let h_hi = spawn _run_highs_dl();
    let h_or = spawn _run_ortools_dl();
    let sib_val = recv(ch);
    let sib_joined = h_sib.join();
    print("sibling", sib_val, sib_joined);
    let r1 = h_hi.join();
    let r2 = h_or.join();
    print("deadlines", r1, r2);
}
"#,
    )
    .unwrap();

    let env = [
        ("CAIMAN_HIGHS_LIB", so.to_str().unwrap()),
        ("CAIMAN_ORTOOLS_LIB", so.to_str().unwrap()),
        ("CAIMAN_MOCK_OPT_DELAY_MS", "1500"),
        ("CAIMAN_MOCK_OPT_IGNORE_TIME_LIMIT", "1"),
    ];

    let bin_opt = compile_emit_c_with_opt(&cm, &dir, "dl_opt", false);
    let (out_opt, dt_opt) = run_bin(&bin_opt, &env, false, scaled(30));
    assert_eq!(out_opt.status.code(), Some(0), "{}", report(&out_opt));
    assert_eq!(text(&out_opt.stdout), "sibling 10 10\ndeadlines 1 1\n", "{}", report(&out_opt));
    let ms = dt_opt.as_secs_f64() * 1000.0;
    eprintln!("opt_pkg f3 deadline (-O2): {ms:.1} ms");
    assert!(ms >= 90.0 && ms < 600.0, "F3 deadline took {ms:.1} ms (expected < 600 ms, not 1500+ ms)");

    let bin_san = compile_emit_c_with_opt(&cm, &dir, "dl_san", true);
    let (out_san, _) = run_bin(&bin_san, &env, true, scaled(60));
    assert_eq!(out_san.status.code(), Some(0), "{}", report(&out_san));
    assert_eq!(text(&out_san.stdout), "sibling 10 10\ndeadlines 1 1\n", "{}", report(&out_san));
    assert_clean_san(&out_san);
}

#[test]
fn worker_isolation_contains_abort_segv_and_timeout_zero_leaks() {
    let dir = fresh_dir("worker_iso");
    let so = build_mock_solver_lib(&dir);
    let cm = dir.join("iso.cm");
    std::fs::write(
        &cm,
        r#"import std.opt.status;
import std.opt.model;
import std.opt.highs;
import std.opt.ortools;

fn _small(): Bytes {
    var m = opt_new(1, 1);
    let x = opt_var_f(m, 0.0, 10.0, false);
    discard opt_objective_f(m, x, 2.0);
    let c = opt_con_f(m, 3.0, opt_inf());
    discard opt_coef_f(m, c, x, 1.0);
    m
}

fn _label(r: SolveStatus): Str {
    match r {
        SolveStatus::Optimal(_) => "Optimal",
        SolveStatus::Feasible(_, _) => "Feasible",
        SolveStatus::Infeasible(_) => "Infeasible",
        SolveStatus::Unbounded(_) => "Unbounded",
        SolveStatus::Aborted(why) => match why {
            AbortReason::Deadline => "Deadline",
            AbortReason::IterationLimit => "IterationLimit",
            AbortReason::NumericalTrouble => "NumericalTrouble",
            AbortReason::ModelTooLarge => "ModelTooLarge",
            AbortReason::SolverMissing => "SolverMissing",
        },
    }
}

pub fn main() with Suspend, Foreign[Highs], Foreign[Ortools] {
    let m = _small();
    print("highs", _label(highs_solve_isolated(m, 120)));
    print("ortools", _label(ortools_solve_isolated(m, 120)));
}
"#,
    )
    .unwrap();

    let bin_san = compile_emit_c_with_opt(&cm, &dir, "iso_san", true);

    for (tag, extra_env, want) in [
        (
            "abort",
            vec![("CAIMAN_MOCK_OPT_ABORT", "1")],
            "highs NumericalTrouble\nortools NumericalTrouble\n",
        ),
        (
            "segv",
            vec![("CAIMAN_MOCK_OPT_SEGV", "1")],
            "highs NumericalTrouble\nortools NumericalTrouble\n",
        ),
        (
            "timeout",
            vec![
                ("CAIMAN_MOCK_OPT_DELAY_MS", "1500"),
                ("CAIMAN_MOCK_OPT_IGNORE_TIME_LIMIT", "1"),
            ],
            "highs Deadline\nortools Deadline\n",
        ),
    ] {
        let mut env = vec![
            ("CAIMAN_HIGHS_LIB", so.to_str().unwrap()),
            ("CAIMAN_ORTOOLS_LIB", so.to_str().unwrap()),
        ];
        env.extend(extra_env);
        let (out, dt) = run_bin(&bin_san, &env, true, scaled(60));
        assert_eq!(out.status.code(), Some(0), "{tag}:\n{}", report(&out));
        assert_eq!(text(&out.stdout), want, "{tag}:\n{}", report(&out));
        assert_clean_san(&out);
        eprintln!("opt_pkg worker isolation ({tag}, ASan+UBSan+LSan): {:.1} ms", dt.as_secs_f64() * 1000.0);
    }
}

#[test]
fn solver_missing_when_env_points_to_nonexistent_library() {
    let dir = fresh_dir("missing");
    let cm = dir.join("missing.cm");
    std::fs::write(
        &cm,
        r#"import std.opt.status;
import std.opt.model;
import std.opt.highs;
import std.opt.ortools;

fn _is_missing(r: SolveStatus): Int {
    match r {
        SolveStatus::Aborted(why) => match why {
            AbortReason::SolverMissing => 1,
            _ => 0,
        },
        _ => 0,
    }
}

pub fn main() with Suspend, Foreign[Highs], Foreign[Ortools] {
    var m = opt_new(1, 1);
    let x = opt_var_f(m, 0.0, 10.0, false);
    discard opt_objective_f(m, x, 1.0);
    print(
        _is_missing(highs_solve(m, 500)),
        _is_missing(highs_solve_isolated(m, 500)),
        _is_missing(ortools_solve(m, 500)),
        _is_missing(ortools_solve_isolated(m, 500))
    );
}
"#,
    )
    .unwrap();

    let bin_san = compile_emit_c_with_opt(&cm, &dir, "missing_san", true);
    let env = [
        ("CAIMAN_HIGHS_LIB", "/nonexistent/path/libhighs.so"),
        ("CAIMAN_ORTOOLS_LIB", "/nonexistent/path/libortools.so"),
    ];
    let (out, _) = run_bin(&bin_san, &env, true, scaled(60));
    assert_eq!(out.status.code(), Some(0), "{}", report(&out));
    assert_eq!(text(&out.stdout), "1 1 1 1\n", "{}", report(&out));
    assert_clean_san(&out);
}

#[test]
fn pruned_tier1_opt_emits_no_dlfcn_and_links_only_libm() {
    let dir = fresh_dir("pruned_tier1");
    let tier1_cm = dir.join("tier1_only.cm");
    std::fs::write(
        &tier1_cm,
        r#"import std.opt.status;
import std.opt.model;
import std.opt.micro_simplex;
import std.opt.highs;
import std.opt.ortools;

@export(symbol: "cm_tier1_solve")
pub fn solve_exported(): Int {
    var m = opt_new(1, 1);
    let x = opt_var_f(m, 0.0, 10.0, false);
    discard opt_objective_f(m, x, 3.0);
    let c = opt_con_f(m, 2.0, opt_inf());
    discard opt_coef_f(m, c, x, 1.0);
    match micro_solve(m, 500) {
        SolveStatus::Optimal(sol) => sol.objective_scaled,
        _ => -1,
    }
}

pub fn main() {
    print(solve_exported());
}
"#,
    )
    .unwrap();

    let emitted_c = dir.join("tier1.c");
    let r1 = run_in(
        &dir,
        &["--emit-c", tier1_cm.to_str().unwrap(), "-o", emitted_c.to_str().unwrap()],
        &[],
        scaled(60),
    );
    assert_eq!(r1.status.code(), Some(0), "{}", report(&r1));
    let c_txt = std::fs::read_to_string(&emitted_c).unwrap();
    assert!(!c_txt.contains("<dlfcn.h>"), "Tier-1 emit leaked <dlfcn.h>");
    assert!(!c_txt.contains("rt_blocking_submit"), "Tier-1 emit leaked F3 blocking pool");
    assert!(!c_txt.contains("cm_opt_highs_solve"), "Tier-1 emit leaked unreached HiGHS symbol");

    let clib_dir = dir.join("clib");
    let r2 = run_in(
        &dir,
        &["--emit-c-lib", clib_dir.to_str().unwrap(), tier1_cm.to_str().unwrap()],
        &[],
        scaled(60),
    );
    assert_eq!(r2.status.code(), Some(0), "{}", report(&r2));
    let lib_c_txt = std::fs::read_to_string(clib_dir.join("tier1_only.c")).unwrap();
    assert!(!lib_c_txt.contains("<dlfcn.h>"), "Tier-1 --emit-c-lib leaked <dlfcn.h>");
    assert!(!lib_c_txt.contains("rt_blocking_submit"), "Tier-1 --emit-c-lib leaked F3 pool");

    // Verify --run-c builds and runs cleanly without -ldl or cm_opt_*.c even though Highs/Ortools were imported
    let r3 = run_in(&dir, &["--run-c", tier1_cm.to_str().unwrap()], &[], scaled(60));
    assert_eq!(r3.status.code(), Some(0), "{}", report(&r3));
    assert_eq!(text(&r3.stdout), "6\n", "{}", report(&r3));
}

#[test]
fn opportunistic_system_solver_probe() {
    let highs_candidates = [
        "libhighs.so",
        "libhighs.so.1",
        "/usr/lib/libhighs.so",
        "/usr/local/lib/libhighs.so",
        "/usr/lib/x86_64-linux-gnu/libhighs.so",
        "/opt/homebrew/lib/libhighs.dylib",
    ];
    let ortools_candidates = [
        "libortools.so",
        "/usr/lib/libortools.so",
        "/usr/local/lib/libortools.so",
        "/opt/homebrew/lib/libortools.dylib",
    ];
    let has_sys_highs = highs_candidates.iter().any(|p| Path::new(p).exists());
    let has_sys_ortools = ortools_candidates.iter().any(|p| Path::new(p).exists());
    eprintln!(
        "opportunistic_system_solver_probe: system libhighs={has_sys_highs}, libortools={has_sys_ortools}"
    );

    if has_sys_highs {
        let dir = fresh_dir("sys_highs");
        let cm = dir.join("sys_highs.cm");
        std::fs::write(
            &cm,
            r#"import std.opt.status;
import std.opt.model;
import std.opt.highs;

pub fn main() with Suspend, Foreign[Highs] {
    var m = opt_new(1, 1);
    let x = opt_var_f(m, 0.0, 10.0, false);
    discard opt_objective_f(m, x, 3.0);
    let c = opt_con_f(m, 2.0, opt_inf());
    discard opt_coef_f(m, c, x, 1.0);
    match highs_solve(m, 2000) {
        SolveStatus::Optimal(sol) => print("SYS_HIGHS_OK", sol.objective_scaled),
        _ => print("SYS_HIGHS_OTHER"),
    }
}
"#,
        )
        .unwrap();
        let bin = compile_emit_c_with_opt(&cm, &dir, "sys_highs", false);
        let (out, _) = run_bin(&bin, &[], false, scaled(30));
        assert_eq!(out.status.code(), Some(0), "{}", report(&out));
        assert!(text(&out.stdout).contains("SYS_HIGHS_OK 6"), "{}", report(&out));
    }
}

#[test]
fn corrupt_model_header_overflow_returns_numerical_trouble() {
    let dir = fresh_dir("corrupt_ovf");
    let cm = dir.join("corrupt_ovf.cm");
    std::fs::write(
        &cm,
        r#"import std.opt.status;
import std.opt.model;
import std.opt.micro_simplex;

pub fn main() {
    var m_ovf = bytes_new(80);
    bytes_put_be(m_ovf, 0, 8, 1129140048);
    bytes_put_be(m_ovf, 8, 8, 2000000000);
    bytes_put_be(m_ovf, 16, 8, 2000000000);
    match micro_solve(m_ovf, 1000) {
        SolveStatus::Aborted(why) => match why {
            AbortReason::NumericalTrouble => print("NUM_TROUBLE"),
            _ => print("OTHER_ABORT"),
        },
        _ => print("OTHER_STATUS"),
    }
}
"#,
    )
    .unwrap();

    let interp = run_in(&dir, &[cm.to_str().unwrap()], &[], scaled(60));
    assert_eq!(interp.status.code(), Some(0), "interp trapped on corrupt header:\n{}", report(&interp));
    assert_eq!(text(&interp.stdout), "NUM_TROUBLE\n", "{}", report(&interp));

    let run_c = run_in(
        &dir,
        &["--run-c", cm.to_str().unwrap()],
        &[("CAIMAN_CFLAGS", SAN_FLAGS), ("ASAN_OPTIONS", "detect_leaks=1")],
        scaled(120),
    );
    assert_eq!(run_c.status.code(), Some(0), "run-c trapped on corrupt header:\n{}", report(&run_c));
    assert_eq!(text(&run_c.stdout), "NUM_TROUBLE\n", "{}", report(&run_c));
    assert_clean_san(&run_c);
}
