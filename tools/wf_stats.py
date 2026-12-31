import json, sys, os, collections, datetime
d = sys.argv[1]
# journal: result sizes
sizes = {}
labels = {}
for l in open(os.path.join(d, 'journal.jsonl')):
    try: r = json.loads(l)
    except Exception: continue
    if r.get('type') == 'started': labels[r['agentId']] = (r.get('label'), r.get('phase'))
    if r.get('type') == 'result':
        s = json.dumps(r.get('result'))
        sizes[r['agentId']] = len(s)
def ts(x):
    try: return datetime.datetime.fromisoformat(x.replace('Z','+00:00'))
    except Exception: return None
for fn in sorted(os.listdir(d)):
    if not (fn.startswith('agent-') and fn.endswith('.jsonl')): continue
    aid = fn[len('agent-'):-len('.jsonl')]
    meta = {}
    mp = os.path.join(d, f'agent-{aid}.meta.json')
    if os.path.exists(mp):
        try: meta = json.load(open(mp))
        except Exception: pass
    models = collections.Counter(); tools = collections.Counter(); reads = []
    inp = cr = cc = out = 0; turns = 0; t0 = t1 = None; seen_ids=set()
    first_user_len = None; usage_by_id = {}; user_lens=[]
    for l in open(os.path.join(d, fn)):
        try: m = json.loads(l)
        except Exception: continue
        t = ts(m.get('timestamp','')) if m.get('timestamp') else None
        if t: t0 = t0 or t; t1 = t
        msg = m.get('message') or {}
        if m.get('type') == 'user' and len(user_lens) < 2:
            c = msg.get('content')
            user_lens.append(len(c) if isinstance(c,str) else len(json.dumps(c)))
        if m.get('type') == 'assistant':
            mid = msg.get('id')
            u = msg.get('usage') or {}
            if mid not in seen_ids:
                seen_ids.add(mid); turns += 1; models[msg.get('model')] += 1
            prev = usage_by_id.get(mid, {})
            usage_by_id[mid] = {k: max(prev.get(k,0) or 0, u.get(k,0) or 0) for k in ('input_tokens','cache_read_input_tokens','cache_creation_input_tokens','output_tokens')}
            for c in msg.get('content') or []:
                if isinstance(c, dict) and c.get('type') == 'tool_use':
                    tools[c.get('name')] += 1
                    if c.get('name') == 'Read':
                        reads.append(c.get('input',{}).get('file_path',''))
    for v in usage_by_id.values():
        inp += v['input_tokens']; cr += v['cache_read_input_tokens']; cc += v['cache_creation_input_tokens']; out += v['output_tokens']
    first_user_len = user_lens
    lab = labels.get(aid, ('?','?'))
    dur = (t1 - t0).total_seconds()/60 if t0 and t1 else None
    print(f"== {lab[1]} / {lab[0]} ({aid}) meta={meta}")
    print(f"   models={dict(models)} turns={turns} dur_min={dur and round(dur,1)} first_prompt_chars={first_user_len} result_chars={sizes.get(aid)}")
    print(f"   tokens: input={inp} cache_read={cr} cache_create={cc} output={out}")
    print(f"   tools={dict(tools.most_common(12))}")
    boot = [r for r in reads if any(k in r for k in ('AGENTS.md','START_HERE','BACKLOG','DECISIONS','BOARD','SKILL.md','PRIORITIES','HANDOFF','COMMON.md'))]
    print(f"   first 8 reads={[os.path.basename(r) for r in reads[:8]]}")
    print(f"   boot-doc reads={[os.path.basename(r) for r in boot]}")
