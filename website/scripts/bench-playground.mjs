// Latency of the browser playground module in headless Node: the front-end check plus the C11 preview of one
// deterministic ~200-line Caiman program, 200 iterations after a warm-up.
//
// The module is the artifact the /play page loads in its Web Worker, called through the same three exports and
// the same request frame the worker uses (`caiman_playground_run`, `caiman_playground_result_len`,
// `caiman_playground_free`), so the number is the module's own work: parse, check, simulate and emit C11.
// What the page pays on top (worker start, fetch and WebAssembly.instantiate) is not in this number, and the
// module reports `elapsed_ms: 0` because it has no clock on this target: the wall clock here is Node's.
//
// Report mode (the default) always exits 0: it prints the numbers and never fails a build. A shared CI runner's
// load, not the module's latency, would fail a hard bound, so the CI step runs this mode with
// continue-on-error. `--assert` exits 1 when p95 is over the 25 ms design bound (P-PLAY-2); it is not wired to
// CI and the bound is never loosened.
//
// Usage:
//   node scripts/bench-playground.mjs [--assert] [--module PATH] [--iterations N] [--warmup N]
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const websiteRoot = fileURLToPath(new URL('../', import.meta.url));
const repoRoot = path.join(websiteRoot, '..');
const TARGET_DIR = path.join(websiteRoot, 'playground-wasm', 'target');
const CANONICAL_MODULE = path.join(
  TARGET_DIR, 'wasm32-unknown-unknown', 'release', 'caiman_playground_wasm.wasm',
);
const DEFAULT_ITERATIONS = 200;
const DEFAULT_WARMUP = 20;
const P95_BOUND_MS = 25;
const FUNCTIONS = 13; // 15 * FUNCTIONS + 6 lines: 201 lines of program

const args = process.argv.slice(2);
const assertMode = args.includes('--assert');
function option(name, fallback) {
  const at = args.indexOf(name);
  if (at < 0 || at + 1 >= args.length) return fallback;
  return args[at + 1];
}
const iterations = Number(option('--iterations', DEFAULT_ITERATIONS));
const warmup = Number(option('--warmup', DEFAULT_WARMUP));
const moduleOverride = option('--module', '');

function fail(message) {
  console.log(`BENCH-PLAYGROUND: ${assertMode ? 'FAILED' : 'SKIPPED'}: ${message}`);
  process.exit(assertMode ? 1 : 0);
}

/** The built module: the documented release path, else any `*.wasm` under a `release` directory of the target. */
function locateModule() {
  if (moduleOverride) return path.resolve(moduleOverride);
  if (statSync(CANONICAL_MODULE, { throwIfNoEntry: false })) return CANONICAL_MODULE;
  const found = [];
  const walk = (dir) => {
    let entries;
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        if (entry.name === 'release') {
          for (const candidate of readdirSync(full).filter((name) => name.endsWith('.wasm')).sort()) {
            found.push(path.join(full, candidate));
          }
        } else {
          walk(full);
        }
      }
    }
  };
  walk(TARGET_DIR);
  return found.sort()[0] || '';
}

/**
 * One deterministic program: the body of the `result-error-handling` preset (a typed error enum, a fallible
 * function and an exhaustive match) repeated as distinct named functions, with a `main` that matches every one.
 */
function buildProgram(count) {
  const lines = [
    `// Caiman playground latency program: ${count} distinct functions over one typed error enum (deterministic).`,
    'enum BenchError { Empty, NotANumber }',
    'impl Error for BenchError { code: "E_BENCH", retryable: false, personal: false }',
    '',
  ];
  for (let i = 0; i < count; i += 1) {
    lines.push(
      `fn bench_parse_${i}(n: Int): Result[BenchError, Int] {`,
      '    if n < 0 {',
      '        return Err(BenchError::NotANumber);',
      '    }',
      '    if n == 0 {',
      '        return Err(BenchError::Empty);',
      '    }',
      '    Ok(n * 2)',
      '}',
      '',
    );
  }
  lines.push('pub fn main() {');
  for (let i = 0; i < count; i += 1) {
    lines.push(
      `    match bench_parse_${i}(${i + 1}) {`,
      '        Ok(v) => print("value", v),',
      '        Err(BenchError::Empty) => print("empty"),',
      '        Err(BenchError::NotANumber) => print("not a number"),',
      '    }',
    );
  }
  lines.push('}');
  return `${lines.join('\n')}\n`;
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/**
 * One module instance and the request path of public/play/worker.js: uses `caiman_playground_alloc` +
 * `caiman_playground_free` when exported so linear memory does not grow on every call, falling back to
 * `memory.grow` only for older artifacts without an exported allocator.
 */
async function createRunner(bytes) {
  const { instance } = await WebAssembly.instantiate(bytes, {});
  const exports = instance.exports;
  if (typeof exports.caiman_playground_run !== 'function' ||
      typeof exports.caiman_playground_result_len !== 'function') {
    throw new Error('the module does not export caiman_playground_run and caiman_playground_result_len');
  }
  return function run(frame) {
    const request = encoder.encode(frame);
    let inPtr = 0;
    let owned = false;
    if (typeof exports.caiman_playground_alloc === 'function') {
      inPtr = exports.caiman_playground_alloc(request.length);
      new Uint8Array(exports.memory.buffer, inPtr, request.length).set(request);
      owned = true;
    } else {
      inPtr = exports.memory.buffer.byteLength;
      exports.memory.grow(Math.ceil(request.length / 65536));
      new Uint8Array(exports.memory.buffer, inPtr, request.length).set(request);
    }
    const outPtr = exports.caiman_playground_run(inPtr, request.length);
    const outLen = exports.caiman_playground_result_len();
    const result = JSON.parse(decoder.decode(new Uint8Array(exports.memory.buffer, outPtr, outLen).slice()));
    if (typeof exports.caiman_playground_free === 'function') {
      exports.caiman_playground_free(outPtr, outLen);
      if (owned) exports.caiman_playground_free(inPtr, request.length);
    }
    return result;
  };
}

/** Nearest-rank percentile of an ascending sample. */
function percentile(sorted, fraction) {
  const rank = Math.max(1, Math.ceil(fraction * sorted.length));
  return sorted[Math.min(sorted.length, rank) - 1];
}

const modulePath = locateModule();
if (!modulePath || !statSync(modulePath, { throwIfNoEntry: false })) {
  fail(`no built module under ${path.relative(repoRoot, TARGET_DIR)}; build it with cargo --target wasm32-unknown-unknown`);
}
if (!Number.isInteger(iterations) || iterations < 1 || !Number.isInteger(warmup) || warmup < 0) {
  fail('--iterations must be a positive integer and --warmup a non-negative one');
}

const moduleBytes = readFileSync(modulePath);
const source = buildProgram(FUNCTIONS);
const lineCount = source.split('\n').length - 1;
const frame = JSON.stringify({ source, seed: 1, max_steps: 100000, emit: ['c'] });

let run = await createRunner(moduleBytes);
let reinstallations = 0;

/** Run once; if the linear memory cannot grow any further, start a fresh instance (untimed) and run again. */
async function runFrame() {
  try {
    return run(frame);
  } catch (err) {
    if (reinstallations > 4) throw err;
    reinstallations += 1;
    run = await createRunner(moduleBytes);
    return run(frame);
  }
}

const check = await runFrame();
const codes = (check.diagnostics || []).map((diagnostic) => diagnostic.code).filter(Boolean);
if (check.ok !== true || codes.length > 0) {
  fail(`the generated ${lineCount}-line program is not accepted: ok=${check.ok} codes=${JSON.stringify(codes)} ` +
       `error=${JSON.stringify(check.error || null)}`);
}

for (let i = 0; i < warmup; i += 1) await runFrame();
const samples = [];
for (let i = 0; i < iterations; i += 1) {
  const started = performance.now();
  await runFrame();
  samples.push(performance.now() - started);
}
samples.sort((a, b) => a - b);

const p50 = percentile(samples, 0.5);
const p95 = percentile(samples, 0.95);
const max = samples[samples.length - 1];
const cpu = os.cpus()[0] ? os.cpus()[0].model : 'unknown';
const moduleStat = statSync(modulePath);
const wasmSha256 = createHash('sha256').update(moduleBytes).digest('hex');
const gitRev = spawnSync('git', ['rev-parse', 'HEAD'], { cwd: repoRoot, encoding: 'utf8' });
const commit = gitRev.status === 0 ? gitRev.stdout.trim() : 'unknown';
const buildFlags = '--release --target wasm32-unknown-unknown -C link-arg=--max-memory=33554432 -C link-arg=-zstack-size=8388608';

console.log(`BENCH-PLAYGROUND: module ${path.relative(repoRoot, modulePath)} (${moduleBytes.length} bytes)`);
console.log(
  `BENCH-PLAYGROUND: provenance commit=${commit} wasm_sha256=${wasmSha256} ` +
  `built_at=${moduleStat.mtime.toISOString()} flags="${buildFlags}"`,
);
console.log(`BENCH-PLAYGROUND: program lines=${lineCount} bytes=${source.length} functions=${FUNCTIONS} emit=["c"]`);
console.log(
  `BENCH-PLAYGROUND: accepted ok=${check.ok} diagnostics=${(check.diagnostics || []).length} ` +
  `steps=${check.steps} emitted_c_bytes=${(check.emitted_c || '').length}`,
);
console.log(`BENCH-PLAYGROUND: iterations=${iterations} warmup=${warmup} reinstallations=${reinstallations}`);
console.log(
  `BENCH-PLAYGROUND: p50=${p50.toFixed(2)} ms p95=${p95.toFixed(2)} ms max=${max.toFixed(2)} ms ` +
  `(min=${samples[0].toFixed(2)} ms)`,
);
console.log(`BENCH-PLAYGROUND: host cpu="${cpu}" node=${process.version} arch=${process.arch}`);
console.log(
  `BENCH-PLAYGROUND: p95 ${p95.toFixed(2)} ms against the ${P95_BOUND_MS} ms design bound (P-PLAY-2); ` +
  `informational, a shared runner's load would fail a hard bound`,
);

if (assertMode && p95 > P95_BOUND_MS) {
  console.log(`BENCH-PLAYGROUND: FAILED: p95 ${p95.toFixed(2)} ms is over the ${P95_BOUND_MS} ms bound`);
  process.exit(1);
}
process.exit(0);
