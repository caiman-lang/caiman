#!/usr/bin/env python3
"""Count programs per missing feature from needs.tsv (the lane-064 gap matrix). Usage: python3 count_needs.py"""
import collections, os
here = os.path.dirname(os.path.abspath(__file__))
c, status = collections.Counter(), collections.Counter()
for line in open(os.path.join(here, "needs.tsv")):
    if line.startswith("#") or not line.strip(): continue
    prog, tier, st, feats = line.rstrip("\n").split("\t")
    status[st.split(" ")[0].split("+")[0]] += 1
    for f in feats.split(" ")[0].split(","):
        if f != "-": c[f] += 1
print("programs by status:", dict(status))
for f, n in c.most_common(): print("%-10s %d" % (f, n))
