#!/usr/bin/env python3
"""Resolve a git merge conflict in bench/primitives/predictions.json by merging items by id.
Use inside a conflicted merge: python3 tools/merge_predictions.py   (then re-run score_predictions.py and git add).
An item changed on only one side takes that side; changed on both: the side with a decided outcome wins, reported."""
import json, subprocess, sys
P = 'bench/primitives/predictions.json'
def stage(k):
    return json.loads(subprocess.check_output(['git', 'show', f':{k}:{P}']).decode())
b, o, t = stage(1), stage(2), stage(3)
bi = {i['id']: i for i in b['items']}; oi = {i['id']: i for i in o['items']}; ti = {i['id']: i for i in t['items']}
order = []
for src in (b['items'], o['items'], t['items']):
    for i in src:
        if i['id'] not in order: order.append(i['id'])
merged, both = [], []
for id_ in order:
    base, ours, theirs = bi.get(id_), oi.get(id_), ti.get(id_)
    if ours is None: pick = theirs
    elif theirs is None: pick = ours
    elif ours == theirs: pick = ours
    elif base is not None and ours == base: pick = theirs
    elif base is not None and theirs == base: pick = ours
    else:
        both.append(id_)
        pick = theirs if theirs.get('outcome') not in (None, 'pending') else ours
    merged.append(pick)
out = dict(o); out['items'] = merged
json.dump(out, open(P, 'w'), indent=1, ensure_ascii=False)
print(f'merged {len(merged)} items; changed on both sides: {both}')
