// Playground page behaviour: presets, the "Open in Playground" address-bar payload, and one guarded run per
// click.
//
// Guard: the WebAssembly module has no clock and no operation counter on wasm32-unknown-unknown, so a program
// that never ends cannot be stopped inside it. Every run therefore carries a wall-clock budget owned by this
// page; when the budget expires the worker is terminated and the result pane says so. A run never hangs and
// never ends silently: every path writes a reason. No network beyond the same-origin worker and module, no
// cookies, no storage.
(function () {
  var DEFAULT_BUDGET_MS = 2000;
  var MIN_BUDGET_MS = 50;
  var MAX_BUDGET_MS = 60000;
  var MAX_STEPS_CAP = 100000;
  var WORKER_URL = '/play/worker.js';

  var dataNode = document.getElementById('play-presets');
  var presets = [];
  if (dataNode && dataNode.textContent) {
    try {
      presets = JSON.parse(dataNode.textContent);
    } catch (err) {
      presets = [];
    }
  }

  var source = document.getElementById('play-source');
  var runButton = document.getElementById('play-run');
  var seedInput = document.getElementById('play-seed');
  var stepsInput = document.getElementById('play-steps');
  var budgetInput = document.getElementById('play-budget');
  var out = document.getElementById('play-out');
  if (!source || !out) return;

  /**
   * The step budget written into the request: an integer in [1, MAX_STEPS_CAP]. It is informational on this
   * target, because the interpreter has no step counter there; the wall-clock budget is what stops a run.
   */
  function clampSteps(value) {
    var steps = Number(value);
    if (!Number.isFinite(steps)) return MAX_STEPS_CAP;
    return Math.max(1, Math.min(MAX_STEPS_CAP, Math.floor(steps)));
  }

  /** The wall-clock budget of one run: an integer in [MIN_BUDGET_MS, MAX_BUDGET_MS]. */
  function clampBudget(value) {
    var budget = Number(value);
    if (!Number.isFinite(budget) || budget <= 0) return DEFAULT_BUDGET_MS;
    return Math.max(MIN_BUDGET_MS, Math.min(MAX_BUDGET_MS, Math.floor(budget)));
  }

  function decodeBase64Url(value) {
    var normalized = value.replace(/-/g, '+').replace(/_/g, '/');
    var padded = normalized + '==='.slice((normalized.length + 3) % 4);
    var binary = atob(padded);
    var bytes = new Uint8Array(binary.length);
    for (var i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
    return new TextDecoder().decode(bytes);
  }

  function show(text) {
    out.textContent = text;
  }

  function renderResult(result) {
    var lines = [];
    lines.push('ok: ' + (result.ok === true ? 'true' : 'false'));
    if (typeof result.elapsed_ms === 'number') lines.push('elapsed_ms: ' + result.elapsed_ms);
    lines.push('timed_out: ' + (result.timed_out === true ? 'true' : 'false') + ' (as the module reports it)');
    lines.push(
      'note: the module has no clock and no operation counter on this target, so a run is stopped by the ' +
        'page wall-clock budget, which terminates the worker',
    );
    if (typeof result.steps === 'number') lines.push('steps: ' + result.steps);
    if (result.error) lines.push('error: ' + result.error);
    if (result.diagnostics && result.diagnostics.length) {
      lines.push('diagnostics:');
      result.diagnostics.forEach(function (diagnostic) {
        lines.push(
          '  ' +
            (diagnostic.code || '') +
            ' ' +
            (diagnostic.message || '') +
            (diagnostic.line ? ' (line ' + diagnostic.line + ')' : ''),
        );
      });
    }
    if (result.stdout) lines.push('stdout:\n' + result.stdout);
    if (result.emitted_c) lines.push('emitted C11 preview:\n' + result.emitted_c);
    if (result.allocs_summary) lines.push('allocations:\n' + result.allocs_summary);
    if (result.audit_summary) lines.push('audit:\n' + JSON.stringify(result.audit_summary, null, 2));
    return lines.join('\n');
  }

  function renderFailure(message) {
    return 'error: ' + message;
  }

  function renderTimeout(budgetMs, request) {
    return [
      'timeout — the playground stopped your program',
      'wall_clock_budget_ms: ' + budgetMs,
      'requested_step_budget: ' + request.max_steps + ' (informational: the interpreter has no step counter)',
      'reason: the module has no clock and no operation counter on this target, so the page enforced the wall-clock budget and terminated the worker',
      'state: the worker was terminated; nothing of the stopped program survives and the next run starts a new worker',
    ].join('\n');
  }

  function presetById(id) {
    for (var i = 0; i < presets.length; i += 1) {
      if (presets[i].id === id) return presets[i];
    }
    return null;
  }

  Array.prototype.forEach.call(document.querySelectorAll('[data-preset-id]'), function (button) {
    button.addEventListener('click', function () {
      var preset = presetById(button.getAttribute('data-preset-id'));
      if (!preset) return;
      source.value = preset.source;
      if (seedInput && typeof preset.seed === 'number') seedInput.value = String(preset.seed);
      if (budgetInput && Number.isFinite(preset.max_ms)) budgetInput.value = String(preset.max_ms);
      show('Preset loaded: ' + preset.title + '. Press Run.');
    });
  });

  try {
    var params = new URLSearchParams(window.location.search);
    var payload = params.get('src');
    if (payload) {
      source.value = decodeBase64Url(payload);
      show('Program loaded from the link. Press Run.');
    }
  } catch (err) {
    show('The link payload could not be decoded; paste the program instead.');
  }

  var runId = 0;
  var activeWorker = null;
  var activeTimer = null;

  function stopActive() {
    if (activeTimer !== null) {
      clearTimeout(activeTimer);
      activeTimer = null;
    }
    if (activeWorker) {
      try {
        activeWorker.terminate();
      } catch (err) {
        /* a worker that is already gone is not an error */
      }
      activeWorker = null;
    }
  }

  function startRun() {
    runId += 1;
    var myRun = runId;
    stopActive();

    var request = {
      source: source.value,
      seed: Number(seedInput && seedInput.value ? seedInput.value : 1),
      max_steps: clampSteps(stepsInput && stepsInput.value ? stepsInput.value : MAX_STEPS_CAP),
      emit: ['c', 'allocs', 'audit'],
    };
    var budget = clampBudget(budgetInput && budgetInput.value ? budgetInput.value : DEFAULT_BUDGET_MS);

    show(
      'Running... wall-clock budget ' +
        budget +
        ' ms; requested step budget ' +
        request.max_steps +
        ' (informational).',
    );

    var worker;
    try {
      worker = new Worker(WORKER_URL);
    } catch (err) {
      show(renderFailure('this browser refused to start a Web Worker: ' + err.message));
      return;
    }
    activeWorker = worker;

    var finished = false;
    function finish(text) {
      if (finished || myRun !== runId) return;
      finished = true;
      if (activeTimer !== null) {
        clearTimeout(activeTimer);
        activeTimer = null;
      }
      try {
        worker.terminate();
      } catch (err) {
        /* already terminated */
      }
      if (activeWorker === worker) activeWorker = null;
      show(text);
    }

    activeTimer = setTimeout(function () {
      if (finished || myRun !== runId) return;
      try {
        worker.terminate();
      } catch (err) {
        /* already terminated */
      }
      finish(renderTimeout(budget, request));
    }, budget);

    worker.onmessage = function (event) {
      var message = event.data || {};
      if (message.ok && message.result) finish(renderResult(message.result));
      else finish(renderFailure(message.error || 'the worker returned no result'));
    };
    worker.onerror = function (event) {
      finish(renderFailure(event && event.message ? event.message : 'the worker failed'));
    };
    worker.postMessage(request);
  }

  if (!runButton) return;
  runButton.addEventListener('click', startRun);
})();
