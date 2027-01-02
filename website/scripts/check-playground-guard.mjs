// Checks the page-side run guard of /play without a browser and without the WebAssembly module.
//
// public/play/playground.js is evaluated against stub `document`, `window` and `Worker` objects, so the guard
// is exercised for real: the wall-clock budget, Worker.terminate, the clamp on max_steps, the rendering of the
// response contract and the recreation of the worker for the next run.
//
// Usage: node scripts/check-playground-guard.mjs      (exit 0 when every case holds, 1 otherwise)
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const websiteRoot = fileURLToPath(new URL('../', import.meta.url));
const code = readFileSync(path.join(websiteRoot, 'public', 'play', 'playground.js'), 'utf8');

const failures = [];
function expect(label, condition, detail = '') {
  if (!condition) failures.push(`${label} ${detail}`);
}

function load({
  budget = '60',
  steps = '100000',
  seed = '1',
  source = 'pub fn main() {}',
  presets = [],
  onPost = null,
  workerClass = null,
  buttons = [],
} = {}) {
  const elements = {
    'play-source': { value: source },
    'play-run': { handler: null, addEventListener: (_type, fn) => { elements['play-run'].handler = fn; } },
    'play-seed': { value: seed },
    'play-steps': { value: steps },
    'play-budget': { value: budget },
    'play-out': { textContent: '' },
    'play-presets': { textContent: JSON.stringify(presets) },
  };
  const workers = [];
  class FakeWorker {
    constructor(url) {
      this.url = url;
      this.terminated = false;
      this.messages = [];
      this.onmessage = null;
      this.onerror = null;
      workers.push(this);
    }

    postMessage(message) {
      this.messages.push(message);
      if (onPost) onPost(this, message);
    }

    terminate() {
      this.terminated = true;
    }
  }
  const WorkerImpl = workerClass || FakeWorker;
  const document = {
    getElementById: (id) => elements[id] || null,
    querySelectorAll: () => buttons,
    readyState: 'complete',
  };
  const window = { location: { search: '' } };
  // eslint-disable-next-line no-new-func
  const factory = new Function(
    'document', 'window', 'Worker', 'setTimeout', 'clearTimeout', 'URLSearchParams', 'TextDecoder', 'atob',
    code,
  );
  factory(document, window, WorkerImpl, setTimeout, clearTimeout, URLSearchParams, TextDecoder, atob);
  return { elements, workers, run: () => elements['play-run'].handler(), out: () => elements['play-out'].textContent };
}

const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// 1. a worker that never answers is terminated after the budget and the pane says why
{
  const page = load({ budget: '60' });
  page.run();
  expect('the run posts one request', page.workers.length === 1 && page.workers[0].messages.length === 1);
  await wait(250);
  const text = page.out();
  expect('a silent worker ends in a timeout message', text.startsWith('timeout — the playground stopped your program'), text.slice(0, 80));
  expect('the timeout message names the budget', text.includes('wall_clock_budget_ms: 60'), text);
  expect(
    'the timeout message names the requested step budget',
    text.includes('requested_step_budget: 100000'),
    text,
  );
  expect(
    'the timeout message says the step budget is informational',
    text.includes('informational: the interpreter has no step counter'),
    text,
  );
  expect(
    'the timeout message says the page enforced the budget',
    text.includes('the page enforced the wall-clock budget and terminated the worker'),
    text,
  );
  expect('the timeout message says the worker was terminated', text.includes('the worker was terminated'), text);
  expect('the timeout message claims no module cap', !text.includes('step cap'), text);
  expect('the hung worker was terminated', page.workers[0].terminated === true);
  // a late answer from the dead worker must not overwrite the timeout
  page.workers[0].onmessage({ data: { ok: true, result: { ok: true } } });
  expect('a late answer is ignored', page.out() === text);
}

// 2. the step budget is clamped before the request leaves the page
{
  const page = load({ budget: '5000', steps: '999999999', onPost: (worker) => {
    setTimeout(() => worker.onmessage({ data: { ok: true, result: { ok: true, steps: 12, timed_out: false } } }), 0);
  } });
  page.run();
  expect('max_steps is clamped to 100000', page.workers[0].messages[0].max_steps === 100000, String(page.workers[0].messages[0].max_steps));
  await wait(20);
  expect('the answered run is rendered', page.out().includes('ok: true'), page.out());
  expect('the answered worker is terminated', page.workers[0].terminated === true);
  expect('steps from the response are rendered', page.out().includes('steps: 12'), page.out());
  expect('timed_out from the response is rendered', page.out().includes('timed_out: false'), page.out());
}

// 3. an unusable step budget falls back to the cap, and the module's own timeout is rendered as such
{
  const page = load({ budget: '5000', steps: 'not a number', onPost: (worker) => {
    setTimeout(() => worker.onmessage({
      data: {
        ok: true,
        result: {
          ok: false,
          error: 'boom',
          timed_out: true,
          steps: 100000,
          diagnostics: [{ code: 'E0406', message: 'classified value', line: 3 }],
        },
      },
    }), 0);
  } });
  page.run();
  expect('an unusable max_steps becomes the cap', page.workers[0].messages[0].max_steps === 100000);
  await wait(20);
  const text = page.out();
  expect('timed_out from the response is rendered', text.includes('timed_out: true (as the module reports it)'), text);
  expect(
    'the result says the page stops a run',
    text.includes('a run is stopped by the page wall-clock budget, which terminates the worker'),
    text,
  );
  expect('the result claims no module cap', !text.includes('step cap'), text);
  expect('the error field is rendered', text.includes('error: boom'), text);
  expect('steps are rendered', text.includes('steps: 100000'), text);
  expect('a diagnostic is rendered', text.includes('E0406'), text);
}

// 4. a worker that reports a failure is never swallowed
{
  const page = load({ budget: '5000', onPost: (worker) => {
    setTimeout(() => worker.onmessage({ data: { ok: false, error: 'the playground module is not in this build' } }), 0);
  } });
  page.run();
  await wait(20);
  expect('a worker failure is shown', page.out().startsWith('error: the playground module is not in this build'), page.out());
}

// 5. the next run starts a new worker
{
  const page = load({ budget: '5000', onPost: (worker) => {
    setTimeout(() => worker.onmessage({ data: { ok: true, result: { ok: true } } }), 0);
  } });
  page.run();
  await wait(20);
  page.run();
  await wait(20);
  expect('two runs made two workers', page.workers.length === 2, String(page.workers.length));
  expect('both workers were terminated', page.workers.every((worker) => worker.terminated));
}

// 6. a browser without Web Workers reports instead of throwing
{
  class ThrowingWorker {
    constructor() {
      throw new Error('no worker support');
    }
  }
  const page = load({ budget: '5000', workerClass: ThrowingWorker });
  page.run();
  expect(
    'a browser without workers says so',
    page.out().startsWith('error: this browser refused to start a Web Worker'),
    page.out(),
  );
}

// 7. a preset that names a wall-clock budget sets it
{
  const button = {
    handler: null,
    getAttribute: () => 'p1',
    addEventListener: (_type, fn) => { button.handler = fn; },
  };
  const page = load({
    budget: '2000',
    presets: [{ id: 'p1', title: 'preset one', source: 'pub fn main() {}', max_ms: 750 }],
    buttons: [button],
  });
  button.handler();
  expect('a preset budget reaches the input', page.elements['play-budget'].value === '750', page.elements['play-budget'].value);
  expect('loading a preset says so', page.out().startsWith('Preset loaded: preset one'), page.out());
}

if (failures.length) {
  for (const failure of failures) console.log('FAIL:', failure);
  console.log(`PLAYGROUND GUARD: FAIL (${failures.length} case(s))`);
  process.exit(1);
}
console.log('PLAYGROUND GUARD: PASS (budget, terminate, clamp, response fields, new worker per run)');
