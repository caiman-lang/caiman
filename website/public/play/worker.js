// Web Worker of the Caiman playground.
//
// It loads the WebAssembly module from this origin and answers one request per message. It never opens a
// socket, never reads a cookie and never sends the program anywhere: everything stays in this tab.
//
// The module has no clock and no operation counter on wasm32-unknown-unknown, so it cannot stop a program
// that never ends by itself, and `max_steps` in the request is informational there. The page owns the guard
// (a wall-clock budget and Worker.terminate); this worker only validates and clamps the request before it
// reaches the module, and reports whatever the module returns, including an error.
const MAX_STEPS_CAP = 100000;

let modulePromise = null;

async function loadModule() {
  if (!modulePromise) {
    modulePromise = (async () => {
      const response = await fetch('/playground-wasm/caiman_playground.wasm');
      if (!response.ok) {
        throw new Error(`the playground module is not in this build (HTTP ${response.status})`);
      }
      const bytes = await response.arrayBuffer();
      const { instance } = await WebAssembly.instantiate(bytes, {});
      return instance.exports;
    })();
  }
  return modulePromise;
}

function encode(text) {
  return new TextEncoder().encode(text);
}

function decode(bytes) {
  return new TextDecoder().decode(bytes);
}

/** Clamp a requested step budget into [1, MAX_STEPS_CAP]; anything unusable becomes the cap. Informational. */
function clampSteps(value) {
  const steps = Number(value);
  if (!Number.isFinite(steps)) return MAX_STEPS_CAP;
  return Math.max(1, Math.min(MAX_STEPS_CAP, Math.floor(steps)));
}

/** The request the module understands: four fields, each of the documented type. */
function normaliseRequest(raw) {
  if (!raw || typeof raw.source !== 'string') {
    throw new Error('the request needs a "source" string');
  }
  const seed = Number(raw.seed);
  const emit = Array.isArray(raw.emit) ? raw.emit.filter((item) => typeof item === 'string') : [];
  return {
    source: raw.source,
    seed: Number.isFinite(seed) ? Math.floor(seed) : 1,
    max_steps: clampSteps(raw.max_steps),
    emit,
  };
}

/**
 * Put the request bytes into the module's linear memory. An exported allocator is used when the module
 * has one; otherwise the memory is grown and the bytes are written at the old end.
 */
function writeRequest(exports, bytes) {
  const needed = bytes.length;
  if (typeof exports.caiman_playground_alloc === 'function') {
    const ptr = exports.caiman_playground_alloc(needed);
    new Uint8Array(exports.memory.buffer, ptr, needed).set(bytes);
    return { ptr, owned: true };
  }
  if (exports.memory && typeof exports.memory.grow === 'function') {
    const before = exports.memory.buffer.byteLength;
    const pages = Math.ceil(needed / 65536);
    exports.memory.grow(pages);
    new Uint8Array(exports.memory.buffer, before, needed).set(bytes);
    return { ptr: before, owned: false };
  }
  throw new Error('the playground module exports neither an allocator nor a memory');
}

self.onmessage = async (event) => {
  try {
    const request = normaliseRequest(event.data);
    const exports = await loadModule();
    if (typeof exports.caiman_playground_run !== 'function') {
      throw new Error('the playground module does not export caiman_playground_run');
    }
    const bytes = encode(JSON.stringify(request));
    const slot = writeRequest(exports, bytes);
    const outPtr = exports.caiman_playground_run(slot.ptr, bytes.length);
    const outLen = exports.caiman_playground_result_len();
    const out = new Uint8Array(exports.memory.buffer, outPtr, outLen).slice();
    if (typeof exports.caiman_playground_free === 'function') {
      exports.caiman_playground_free(outPtr, outLen);
      if (slot.owned) exports.caiman_playground_free(slot.ptr, bytes.length);
    }
    self.postMessage({ ok: true, result: JSON.parse(decode(out)) });
  } catch (err) {
    self.postMessage({ ok: false, error: String(err && err.message ? err.message : err) });
  }
};
