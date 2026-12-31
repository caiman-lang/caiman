#!/usr/bin/env python3
"""Lane 003: group the callgrind rows of bench/callgrind_run.py into the PROFILE_B3 phases. Standard library only.
  phase_table.py cg_b3.json cg_b4.json [perf_total_b3 perf_total_b4]   -> markdown table (instructions per request)."""
import json, re, sys
PH = [
 ("CRC", r"^rt_crc"),
 ("Allocation and free", r"^(rt_bytes_new|rt_bytes_with_cap|rt_bytes_free|rt_bytes_grow|rt_blk_|rt_alloc|rt_free_block|rt_frame_free|rt_link_blk|rt_unlink|malloc|calloc|free|realloc|_int_|__libc_calloc|__libc_malloc|unlink_chunk|malloc_consolidate|cfree|_mid_memalign|sysmalloc|brk|\w+_new$)"),
 ("Scheduler, dispatch, channel, setjmp", r"^(rt_dispatch|rt_run_task|rt_chan_|rt_enqueue|rt_step_dispatch|rt_forced|rt_push_child|rt_push_frame|rt_wl_|rt_slot_|_setjmp|setjmp|__sigsetjmp|rt_suspend_on|rt_tick|rt_finish|rt_wake|rt_runnable|rt_has_room)"),
 ("Byte builders (push, frame header)", r"^(rt_bytes_push|rt_bytes_put|rt_bytes_clear|rt_bytes_copy|frame_open|frame_close|push_|put_|be$|cat$|frame$|sub$|dec$|topic_meta|metadata_into)"),
 ("Parsing, handling, owner, call", r"^(produce_body|fetch_body|handle|owner|call|batch_at|batches_ok|scan|do_plan|read_plans|ix_|want_entry|last_delta|is_events|parse_int|write_rebased|versions_body|metadata_body|take_data|ge$)"),
 ("Connection I/O (serve, write_all, tcp)", r"^(serve|write_all|session|rt_tcp_|rt_file_|rt_suspend_fd|rt_poll_fds)"),
 ("Syscall stubs", r"^(read|write|send|recv|pread|pread64|pwrite|poll|__poll|__libc_read|__libc_write|__libc_send|__libc_recv|__libc_pread|fdatasync|fsync|accept|accept4)"),
 ("memcpy/memset (rep iterations counted by callgrind; excluded in the profile)", r"^(__mem(cpy|set|move)|memcpy|memset|memmove)"),
]
def classify(name):
    for lab, rx in PH:
        if re.match(rx, name):
            return lab
    return "Other, unclassified"
def table(path):
    d = json.load(open(path)); out = {}; det = {}
    for k, v in d["rows"].items():
        l = classify(k); out[l] = out.get(l, 0) + v; det.setdefault(l, []).append((v, k))
    return out, det
a, ad = table(sys.argv[1]); b, bd = table(sys.argv[2])
tot = [float(x) for x in sys.argv[3:5]] if len(sys.argv) >= 5 else [None, None]
labs = [l for l, _ in PH] + ["Other, unclassified"]
print("| Phase | " + sys.argv[1].split("/")[-1][:-5] + " | " + sys.argv[2].split("/")[-1][:-5] + " | change |\n|---|---|---|---|")
sa = sb = 0
for l in labs:
    x, y = a.get(l, 0), b.get(l, 0)
    if l.startswith("memcpy"):
        memx, memy = x, y
        continue
    sa += x; sb += y
    print("| %s | %.0f | %.0f | %+.0f |" % (l, x, y, y - x))
if tot[0]:
    print("| Remainder to the perf total (perf total minus rows above) | %.0f | %.0f | %+.0f |" % (tot[0] - sa, tot[1] - sb, (tot[1] - sb) - (tot[0] - sa)))
    print("| **Total (perf)** | **%.0f** | **%.0f** | **%+.0f** |" % (tot[0], tot[1], tot[1] - tot[0]))
print("\nmemcpy/memset rep iterations counted by callgrind, not instructions in perf: %.0f vs %.0f" % (memx, memy))
for lab, dd in (("first", ad), ("second", bd)):
    print("\ntop rows (%s file):" % lab)
    for l in labs:
        for v, k in sorted(dd.get(l, []), reverse=True)[:4]:
            if l.startswith("memcpy") or abs(v) < 20: continue
            print("  %-34s %-34s %.0f" % (l[:34], k[:34], v))
