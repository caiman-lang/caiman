# std/apm: nanosecond CLOCK_MONOTONIC & CPU-time spans, runtime_stat deltas, W3C traceparent, OTLP-JSON & Prometheus export

Status: current
Area: stdlib
Covers: std/apm/caiman.toml, std/apm/cm_apm_clock.c, std/apm/apm.cm, prototype/tests/apm_pkg.rs

`std/apm/` is a nested layer-2 package (`package = "apm"`, `depends = ["std"]`, `shared = ["std"]`) that provides nanosecond monotonic and process CPU-time spans backed by `CLOCK_MONOTONIC` and `getrusage(RUSAGE_SELF)`, per-span `runtime_stat(0..6)` allocation and leak deltas, W3C `traceparent` parsing and formatting, deterministic `OTLP-JSON` line export, compact binary span summary encode/decode, and sub-microsecond histogram updates into `std/obs.cm`.

## 1. Package & Foreign Clock Shim

- `std/apm/caiman.toml` declares `[foreign.ApmClock]` with `header = "time.h"` and `c_sources = ["cm_apm_clock.c"]`, and omits `link` because POSIX `clock_gettime` and `getrusage` live in the standard C library.
- `std/apm/cm_apm_clock.c` defines three stable-ABI functions:
  - `cm_apm_now_ns()` reading `clock_gettime(CLOCK_MONOTONIC, &ts)` in nanoseconds.
  - `cm_apm_cpu_user_ns()` reading `ru_utime` from `getrusage(RUSAGE_SELF, &ru)` in nanoseconds.
  - `cm_apm_cpu_sys_ns()` reading `ru_stime` from `getrusage(RUSAGE_SELF, &ru)` in nanoseconds.
- `apm_now_ns()`, `apm_cpu_user_ns()`, and `apm_cpu_sys_ns()` in `std/apm/apm.cm` carry `@foreign(lib: ApmClock, ...)` with `with Foreign[ApmClock]` and deterministic pure-Caiman stand-in bodies (`1000`, `0`, `0`) so the interpreter (`interp`) runs without stopping.
- Applications import `std.apm.apm` with `depends = ["std", "apm"]` and `shared = ["std"]` in their manifest and declare `with Foreign[ApmClock], Clock` on span-recording paths (`Clock` is required by `runtime_stat(0..6)`).

## 2. Pre-Allocated Ring Buffer & Span Lifecycle

`apm_recorder_new(cap_spans: Int): Bytes` allocates a single `Bytes` buffer (`64 + cap * 512` bytes, `cap` clamped to `1..4096`). Each 512-byte slot stores fixed 8-byte fields, up to 64 bytes of UTF-8 span name, and up to 192 bytes of packed `key`/`val` tags (`key` 1..64 bytes, `val` 0..128 bytes).

- **Hot path (0 heap allocations)**: `apm_span_begin(rec, parent_handle, name: borrow Bytes)`, `apm_span_tag_b(rec, span_handle, key: borrow Bytes, val: borrow Bytes)`, and `apm_span_end(rec, span_handle)` perform zero heap allocations on the C engine (`steady_allocs_delta == 0`, `steady_bytes_new_delta == 0`).
- **Convenience `Str` wrappers**: `apm_span_begin_str` copies its temporary `Bytes` into the slot and frees it before reading `runtime_stat(0..6)`, so the span's start/end `live_delta` is unaffected. `apm_span_tag_str` delegates to `apm_span_tag_b`.
- **Span summary (`ApmSpanSummary`)**: `apm_span_summary(rec, span_handle)` and `apm_span_at(rec, idx)` return `Option[ApmSpanSummary]` with `duration_ns`, `cpu_user_ns_delta`, `cpu_sys_ns_delta`, and deltas for `runtime_stat(0..6)`:
  - `0`: `allocs_delta`
  - `1`: `frees_delta`
  - `2`: `live_delta` (positive when allocations made inside the span remain live at `apm_span_end`)
  - `3`: `bytes_new_delta`
  - `4`: `peak_live_bytes` and `peak_live_bytes_delta`
  - `5`: `bytes_copied_delta`
  - `6`: `bytes_zeroed_delta`
- **Ring wrap-around**: handles are monotonic sequence numbers (`0, 1, 2, ...`). When `total_started > cap_spans`, overwritten handles return `None` from `apm_span_summary` and `false` from `apm_span_end`.

## 3. `Classified[Str]` Boundary Guarantee

Span names (`apm_span_begin_str`) and tags (`apm_span_tag_str`, `apm_span_tag_b`) accept only `Str` or `borrow Bytes`. Passing `Classified[Str]` directly to `apm_span_begin_str` or `apm_span_tag_str` is rejected at compile time with `E1401`, and passing a span record holding `Classified[Str]` to `log` or `print` is rejected with `E0406`.

## 4. W3C `traceparent`

`apm_parse_traceparent(raw: borrow Bytes): Option[ApmTraceparent]` and `apm_parse_traceparent_str(s: Str): Option[ApmTraceparent]` enforce the 55-byte W3C format `00-<32hex>-<16hex>-<2hex>`:

- Version must be `00` (`ff` and all other versions rejected).
- Delimiters at indices 2, 35, 52 must be `-`.
- All hex digits must be lowercase (`0-9`, `a-f`).
- All-zero `trace_id` or all-zero `span_id` is rejected.

`apm_format_traceparent(out: var Bytes, tp: ApmTraceparent): Bool` and `apm_format_traceparent_str(tp: ApmTraceparent): Str` emit the canonical 55-byte header. `apm_span_begin_trace(rec, tp, name)` starts a span inheriting `trace_hi`, `trace_lo`, `flags`, and `parent_span_id = tp.span_id`.

## 5. OTLP-JSON, Binary Export/Import, and `std/obs.cm` Histograms

- **`apm_export_otlp_json(out: var Bytes, rec: borrow Bytes): Bool`**: clears `out` and writes one deterministic OTLP `ExportTraceServiceRequest` JSON line (`{"resourceSpans":[...]}`) with zero steady-state heap allocations when `bytes_cap(out) >= apm_otlp_json_room(rec)`.
- **`apm_export_binary` / `apm_import_binary` / `apm_import_binary_summary`**: encodes finished spans in a versioned big-endian binary format (`"APMB"`, version `1`), validates lengths and packed tags on import (returning `-1` on truncation or corruption), and preserves all span fields, names, and tags identically across OTLP-JSON re-export.
- **`apm_obs_bounds_ns()` / `apm_record_obs_ns` / `apm_record_all_obs_ns`**: provides 16 nanosecond bounds (`100`, `250`, `500`, `1000`, ..., `100000000` ns) for `obs_histogram` and observes finished span durations into `std/obs.cm` with zero allocations for Prometheus `0.0.4` exposition.

## 6. Verification

- `std/apm/apm.cm` unit tests pass on `--engine c --json`, `--engine c --sanitize` (`ASAN_OPTIONS=detect_leaks=1`), and `--engine interp`.
- `prototype/tests/apm_pkg.rs` verifies `compile_fail` (`E0406`, `E1401`, `E0301`), live allocation detection (`live_delta > 0`, `bytes_new_delta > 0`), nested parent/child spans and W3C `traceparent` round-trips, OTLP-JSON & binary round-trips + `std/obs.cm` Prometheus output, and zero steady-state heap allocations (`steady_allocs_delta == 0`, `steady_bytes_new_delta == 0`), all clean under ASan, UBSan, and LeakSanitizer (`detect_leaks=1`) with zero compiler warnings.
