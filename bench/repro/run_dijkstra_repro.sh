#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/run_clib_footprint.sh"
run_benchmark dijkstra "$@" <<'END_PYTHON'
GRAPH = """
static N: Int = @VERTICES@;
static QUERIES: Int = @QUERIES@;

// Each vertex has a ring edge and one to four shortcuts. A packed edge
// is weight * N + target, and row[u]..row[u+1] is its adjacency range.
fn make_graph(row: var Vec[Int], edges: var Vec[Int]) {
    var u = 0;
    var e = 0;
    while u < N {
        row[u] = e;
        edges[e] = (17 + u % 13) * N + (u + 1) % N;
        e = e + 1;
        var j = 1;
        while j <= 1 + u % 4 {
            let v = (u * 73 + j * 1069 + 17) % N;
            let w = 1 + (u * 31 + j * 13) % 97;
            edges[e] = w * N + v;
            e = e + 1;
            j = j + 1;
        }
        u = u + 1;
    }
    row[N] = e;
}

fn push(heap: var Vec[Int], size: Int, key: Int) {
    var i = size;
    while i > 0 {
        let parent = (i - 1) / 2;
        if heap[parent] <= key { break; }
        heap[i] = heap[parent];
        i = parent;
    }
    heap[i] = key;
}

fn pop(heap: var Vec[Int], remaining: Int): Int {
    let top = heap[0];
    let last = heap[remaining];
    var i = 0;
    while 2 * i + 1 < remaining {
        var child = 2 * i + 1;
        if child + 1 < remaining && heap[child + 1] < heap[child] {
            child = child + 1;
        }
        if heap[child] >= last { break; }
        heap[i] = heap[child];
        i = child;
    }
    heap[i] = last;
    top
}

fn shortest_paths(row: borrow Vec[Int], edges: borrow Vec[Int], source: Int,
                  dist: var Vec[Int], heap: var Vec[Int]): Int {
    var i = 0;
    while i < N {
        dist[i] = 1000000000;
        i = i + 1;
    }
    dist[source] = 0;
    heap[0] = source;
    var size = 1;
    while size > 0 {
        size = size - 1;
        let key = pop(heap, size);
        let u = key % N;
        let d = key / N;
        if d == dist[u] {
            var e = row[u];
            while e < row[u + 1] {
                let v = edges[e] % N;
                let candidate = d + edges[e] / N;
                if candidate < dist[v] {
                    dist[v] = candidate;
                    push(heap, size, candidate * N + v);
                    size = size + 1;
                }
                e = e + 1;
            }
        }
    }
    var total = 0;
    i = 0;
    while i < N {
        total = total + (i + 1) * dist[i];
        i = i + 1;
    }
    total
}

pub fn main() with Clock {
    var row = vec_fill(N + 1, 0);
    var edges = vec_fill(5 * N, 0);
    make_graph(row, edges);
    var dist = vec_fill(N, 0);
    // One initial entry and at most one successful relaxation per edge.
    // The two RSS probes reserve the same extra space outside timed runs.
    let mode = arg(0);
    let capacity = if mode == "" { 5 * N + 1 } else { 8388608 };
    var heap = vec_fill(capacity, 0);
    if mode == "dense" {
        var page = 0;
        while page < capacity {
            heap[page] = 1;
            page = page + 512;
        }
    }
    // The C runtime reports all heap allocations in counter 0.
    let before = runtime_stat(0);
    var checksum = 0;
    var q = 0;
    while q < QUERIES {
        let total = shortest_paths(row, edges, q * 37 % N, dist, heap);
        checksum = checksum + (q + 1) * total;
        q = q + 1;
    }
    if runtime_stat(0) != before {
        print("unexpected allocation in shortest path loop");
        return {};
    }
    print(checksum);
}
"""


def workload(h):
    # Independent reference digests from a heapq traversal with a settled set.
    n, queries, expected = (512, 4, "188947725") if h.quick else (8192, 64, "14759449565181")
    exe = h.build(GRAPH.replace("@VERTICES@", str(n)).replace("@QUERIES@", str(queries)))
    emitted = (h.tmp / "main.c").read_text()
    if emitted.count("? rt_calloc_zeroed(") != 4:
        raise RuntimeError("expected demand-zeroed allocation for all four vectors")
    if h.quick:
        actual = h.interpret()
        if actual != expected:
            raise RuntimeError(f"interpreter checksum {actual!r}, expected {expected}")
        h.extra["interpreter_checksum"] = actual

    h.measure(exe, expected=expected)
    h.extra.update(vertices=n, queries=queries)
    for mode in ("sparse", "dense"):
        checksum, rss, _, grow = h.once(exe, [mode])
        if checksum != expected or grow != 0 or rss <= 0:
            raise RuntimeError(f"{mode} probe failed: checksum={checksum}, alloc_grow={grow}, RSS={rss}")
        h.extra[mode + "_rss_kb"] = rss
    saved = h.extra["dense_rss_kb"] - h.extra["sparse_rss_kb"]
    if saved < 32 * 1024:
        raise RuntimeError(f"expected at least 32 MiB RSS savings from a sparse 64 MiB heap, got {saved} KiB")
    h.extra["rss_saved_kb"] = saved
END_PYTHON
