#!/usr/bin/env python3
"""Lane 036: audits author transcripts. Usage: scan_reads.py <sandbox-root> <label=transcript.jsonl>...
Prints per author: tool-call counts, files read, breach candidates (absolute path outside the sandbox, web or agent tools, `cd ..`)
and a heuristic round count (an edit of a solution file after a compiler run, consecutive edits count once).
Heuristic over tool-call text; not a filesystem audit."""
import json, re, sys
root = sys.argv[1].rstrip("/") + "/scratch/blind2/"
def calls(p):
    for l in open(p):
        try: d = json.loads(l)
        except Exception: continue
        m = d.get("message")
        if isinstance(m, dict) and isinstance(m.get("content"), list):
            for x in m["content"]:
                if x.get("type") == "tool_use": yield x
for arg in sys.argv[2:]:
    label, path = arg.split("=", 1)
    sb = root + label
    reads, breach, rounds, ran, dirty, n = [], [], 0, False, False, 0
    for c in calls(path):
        n += 1; name, inp = c["name"], c["input"]
        text = json.dumps(inp)
        if name not in ("Read", "Write", "Edit", "Bash", "Glob", "Grep"):
            breach.append(f"{name} (tool not allowed)")
        for m in re.findall(r'(/[A-Za-z0-9_.\-/]+)', inp.get("command", "") if name == "Bash" else " ".join(str(v) for v in inp.values() if isinstance(v, str))):
            if m.startswith("/dev/") or m in ("/", "/bin/bash", "/usr/bin/env"): continue
            if not m.startswith(sb) and re.match(r'/(home|tmp|etc|usr|var|opt|proc|root)\b', m) and not m.startswith("/tmp/") :
                breach.append(f"{name}: {m}")
            elif m.startswith("/tmp/"):
                breach.append(f"{name}: {m} (tmp)")
        if name == "Bash" and re.search(r'\bcd\s+\.\.|\.\./', inp.get("command", "")): breach.append("Bash: cd .. or ../ : " + inp["command"][:120])
        if name == "Read": reads.append(inp.get("file_path", "").replace(sb + "/", ""))
        cmd = inp.get("command", "") if name == "Bash" else ""
        is_run = name == "Bash" and "caiman-proto" in cmd
        sol = re.search(r'solution\.cm|main\.cm|geom\.cm|caiman\.toml', text)
        is_edit = (name in ("Write", "Edit") and sol) or (name == "Bash" and sol and re.search(r'cat\s*>|sed -i|tee |python3? - |>\s*\S*(solution|main|geom)', cmd) and not is_run)
        if is_run: ran = True; dirty = False
        if is_edit and ran and not dirty: rounds += 1; dirty = True
        if is_edit and not ran: pass
        if is_run and is_edit:  # a write and a run in one command: count as edit then run
            pass
    print(f"== {label}: {n} tool calls, heuristic rounds={rounds}")
    print("   reads:", sorted(set(r for r in reads if not r.startswith("/")))[:12], "outside:", [r for r in reads if r.startswith("/")])
    print("   breach candidates:", breach[:10] if breach else "none")
