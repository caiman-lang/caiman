#!/usr/bin/env python3
"""Deterministic SHA-256-sealed JSON model fixture and golden-output generator for std/mljson.

Stdlib-only Python 3. Generates < 16 KB sealed JSON envelopes (linear, trees, crf, fm, conformal),
sidecar .sha256 digests, golden input/output vectors, and negative test fixtures.

Usage:
  python3 tools/ml_golden_export.py --out-dir DIR [--seed 2382]
"""
import argparse
import hashlib
import json
import math
import os
import random
import struct
import sys

MAX_ENVELOPE_BYTES = 16384
T32 = 3.4028235677973366e38


def r32(x):
    if x != x:
        return x
    if abs(x) >= T32:
        return math.copysign(math.inf, x)
    return struct.unpack("f", struct.pack("f", x))[0]


def sigmoid(x):
    if x >= 37.0:
        return 1.0
    if x <= -745.0:
        return 0.0
    if x >= 0.0:
        return 1.0 / (1.0 + math.exp(-x))
    e = math.exp(x)
    return e / (1.0 + e)


def softmax(vals):
    m = max(vals)
    exps = [math.exp(v - m) for v in vals]
    total = sum(exps)
    return [v / total for v in exps]


def apply_link(link, margins):
    if link == "identity":
        return list(margins)
    if link == "sigmoid":
        return [sigmoid(margins[0])]
    if link == "softmax":
        return softmax(margins)
    raise ValueError(f"unknown link {link}")


def score_linear(model, x):
    nf = model["features"]
    k = model["outputs"]
    center = model.get("center")
    scale = model.get("scale")
    margins = []
    for o in range(k):
        s = model["bias"][o]
        for f in range(nf):
            xv = x[f]
            if center is not None:
                xv = xv - center[f]
            if scale is not None:
                xv = xv / scale[f]
            s = s + model["weights"][o * nf + f] * xv
        margins.append(s)
    return margins, apply_link(model["link"], margins)


def walk_tree(nodes, x, is_f32):
    idx = 0
    while True:
        nd = nodes[idx]
        if nd["leaf"]:
            return nd["val"]
        xv = x[nd["feature"]]
        if is_f32:
            xv = r32(xv)
        thresh = r32(nd["val"]) if is_f32 else nd["val"]
        if xv != xv:
            idx = nd["left"] if nd["miss"] == "l" else nd["right"]
        elif nd["op"] == "lt":
            idx = nd["left"] if xv < thresh else nd["right"]
        else:
            idx = nd["left"] if xv <= thresh else nd["right"]


def score_trees(model, x):
    is_f32 = model.get("compare", "f64") == "f32"
    margins = list(model["base"])
    offset = 0
    for tr in model["trees"]:
        cnt = tr["nodes"]
        tnodes = model["nodes"][offset : offset + cnt]
        margins[tr["output"]] = margins[tr["output"]] + walk_tree(tnodes, x, is_f32)
        offset += cnt
    return margins, apply_link(model["link"], margins)


def score_crf(model, obs, steps):
    kl = model["num_labels"]
    nf = model["num_features"]
    bias = model.get("bias")
    trans = model["transitions"]
    emit_w = model["emissions"]

    def emit(t, y):
        s = bias[y] if bias is not None else 0.0
        for f in range(nf):
            s = s + emit_w[y * nf + f] * obs[t * nf + f]
        return s

    dp = [model["start"][y] + emit(0, y) for y in range(kl)]
    back = []
    for t in range(1, steps):
        dp_next = []
        for y in range(kl):
            best_p = 0
            best_v = dp[0] + trans[0 * kl + y]
            for p in range(1, kl):
                cand = dp[p] + trans[p * kl + y]
                if cand > best_v:
                    best_v = cand
                    best_p = p
            back.append(best_p)
            dp_next.append(best_v + emit(t, y))
        dp = dp_next
    best_y = 0
    best_total = dp[0] + model["end"][0]
    for y in range(1, kl):
        cand = dp[y] + model["end"][y]
        if cand > best_total:
            best_total = cand
            best_y = y
    path = [best_y]
    cur = best_y
    for t in range(steps - 2, -1, -1):
        cur = back[t * kl + cur]
        path.append(cur)
    path.reverse()
    return path, best_total


def score_fm(model, x):
    nf = model["features"]
    rk = model["rank"]
    s = model["bias"]
    for i in range(nf):
        s = s + model["weights"][i] * x[i]
    inter = 0.0
    for f in range(rk):
        s1 = 0.0
        s2 = 0.0
        for i in range(nf):
            vx = model["factors"][i * rk + f] * x[i]
            s1 = s1 + vx
            s2 = s2 + vx * vx
        inter = inter + (s1 * s1 - s2)
    margin = s + 0.5 * inter
    link = model.get("link", "identity")
    out = sigmoid(margin) if link == "sigmoid" else margin
    return margin, out


def score_conformal_reg(model, y_hat):
    q = model["qhat"]
    return y_hat - q, y_hat + q


def score_conformal_cls(model, probs):
    nc = model["num_classes"]
    qt = model.get("class_thresholds")
    q = model["qhat"]
    mask = []
    for c in range(nc):
        thresh = qt[c] if qt is not None else q
        mask.append(1 if (1.0 - probs[c]) <= thresh else 0)
    return mask


def seal_envelope(obj):
    placeholder = "0" * 64
    obj_with_zero = dict(obj)
    obj_with_zero["sha256"] = placeholder
    zero_text = json.dumps(obj_with_zero, separators=(",", ":"), ensure_ascii=True)
    assert zero_text.count(placeholder) == 1
    embedded_hex = hashlib.sha256(zero_text.encode("utf-8")).hexdigest()
    sealed_text = zero_text.replace(placeholder, embedded_hex, 1)
    raw = sealed_text.encode("utf-8")
    if len(raw) >= MAX_ENVELOPE_BYTES:
        raise ValueError(f"sealed envelope {len(raw)} >= {MAX_ENVELOPE_BYTES}")
    sidecar_hex = hashlib.sha256(raw).hexdigest()
    return raw, embedded_hex, sidecar_hex


def fmt_float_list(vals):
    lines = []
    for v in vals:
        if v != v:
            lines.append("nan")
        elif v == math.inf:
            lines.append("inf")
        elif v == -math.inf:
            lines.append("-inf")
        else:
            lines.append(repr(float(v)))
    return lines


def build_valid_fixtures(rng):
    fixtures = []

    # 1. Exact integer/dyadic linear identity (center+scale with power-of-2 scales)
    m_lin_id = {
        "schema": "caiman-mljson/1",
        "kind": "linear",
        "features": 3,
        "outputs": 2,
        "link": "identity",
        "weights": [2.0, -3.0, 0.5, -1.0, 4.0, 1.5],
        "bias": [1.25, -0.5],
        "center": [0.5, -0.25, 1.0],
        "scale": [2.0, 0.5, 4.0],
    }
    rows_lin_id = [
        [2.5, 0.25, 5.0],
        [0.5, -0.25, 1.0],
        [-3.5, 1.75, -7.0],
    ]
    fixtures.append(("linear_identity", m_lin_id, rows_lin_id))

    # 2. Linear sigmoid (logistic regression)
    m_lin_sig = {
        "schema": "caiman-mljson/1",
        "kind": "linear",
        "features": 4,
        "outputs": 1,
        "link": "sigmoid",
        "weights": [round(rng.uniform(-2.0, 2.0), 6) for _ in range(4)],
        "bias": [0.125],
    }
    rows_lin_sig = [
        [0.5, -1.25, 0.75, 2.0],
        [-2.0, 0.0, 1.5, -0.5],
        [0.0, 0.0, 0.0, 0.0],
    ]
    fixtures.append(("linear_sigmoid", m_lin_sig, rows_lin_sig))

    # 3. Linear softmax (3 classes, center + scale)
    m_lin_sm = {
        "schema": "caiman-mljson/1",
        "kind": "linear",
        "features": 4,
        "outputs": 3,
        "link": "softmax",
        "weights": [round(rng.uniform(-1.5, 1.5), 6) for _ in range(12)],
        "bias": [0.1, -0.2, 0.3],
        "center": [0.25, -0.5, 0.0, 1.0],
        "scale": [1.5, 2.0, 0.5, 4.0],
    }
    rows_lin_sm = [
        [1.0, 0.5, -0.5, 2.0],
        [-0.75, -1.5, 0.25, 0.0],
        [3.0, 2.0, 1.0, -1.0],
    ]
    fixtures.append(("linear_softmax", m_lin_sm, rows_lin_sm))

    # 4. GBDT trees (f64, 2 outputs, softmax)
    m_trees_f64 = {
        "schema": "caiman-mljson/1",
        "kind": "trees",
        "features": 4,
        "outputs": 2,
        "link": "softmax",
        "compare": "f64",
        "base": [0.25, -0.25],
        "trees": [
            {"output": 0, "nodes": 5},
            {"output": 1, "nodes": 3},
            {"output": 0, "nodes": 3},
        ],
        "nodes": [
            {"leaf": False, "feature": 0, "op": "lt", "val": 0.5, "left": 1, "right": 2, "miss": "l"},
            {"leaf": True, "val": 0.75},
            {"leaf": False, "feature": 1, "op": "le", "val": -0.25, "left": 3, "right": 4, "miss": "r"},
            {"leaf": True, "val": -0.5},
            {"leaf": True, "val": 1.25},
            {"leaf": False, "feature": 2, "op": "lt", "val": 1.0, "left": 1, "right": 2, "miss": "l"},
            {"leaf": True, "val": -0.375},
            {"leaf": True, "val": 0.625},
            {"leaf": False, "feature": 3, "op": "le", "val": 0.0, "left": 1, "right": 2, "miss": "r"},
            {"leaf": True, "val": 0.125},
            {"leaf": True, "val": -0.125},
        ],
    }
    rows_trees_f64 = [
        [0.1, 0.0, 0.5, -1.0],
        [0.5, -0.25, 1.0, 0.0],
        [1.2, 0.5, 2.5, 1.0],
    ]
    fixtures.append(("trees_f64", m_trees_f64, rows_trees_f64))

    # 5. GBDT trees (f32 compare + NaN routing + sigmoid)
    m_trees_f32 = {
        "schema": "caiman-mljson/1",
        "kind": "trees",
        "features": 3,
        "outputs": 1,
        "link": "sigmoid",
        "compare": "f32",
        "base": [-0.25],
        "trees": [
            {"output": 0, "nodes": 3},
            {"output": 0, "nodes": 5},
            {"output": 0, "nodes": 1},
        ],
        "nodes": [
            {"leaf": False, "feature": 1, "op": "lt", "val": 0.5, "left": 1, "right": 2, "miss": "l"},
            {"leaf": True, "val": -0.75},
            {"leaf": True, "val": 1.25},
            {"leaf": False, "feature": 0, "op": "le", "val": 0.65, "left": 1, "right": 2, "miss": "r"},
            {"leaf": True, "val": 0.5},
            {"leaf": False, "feature": 2, "op": "lt", "val": 0.75, "left": 3, "right": 4, "miss": "l"},
            {"leaf": True, "val": -0.5},
            {"leaf": True, "val": 0.875},
            {"leaf": True, "val": 0.125},
        ],
    }
    rows_trees_f32 = [
        [0.9, 0.1, 0.8],
        [0.65000001, 0.5, 0.74999999],
        [float("nan"), float("nan"), float("nan")],
    ]
    fixtures.append(("trees_f32", m_trees_f32, rows_trees_f32))

    # 6. CRF + Viterbi (4 labels, 3 features, 5 time steps)
    m_crf = {
        "schema": "caiman-mljson/1",
        "kind": "crf",
        "num_labels": 4,
        "num_features": 3,
        "start": [0.5, -0.25, 0.125, -0.5],
        "end": [0.25, 0.5, -0.125, 0.0],
        "transitions": [
            1.0, 0.5, -0.5, -1.0,
            -0.25, 1.25, 0.5, -0.5,
            -0.5, -0.25, 1.5, 0.25,
            0.25, -0.5, 0.0, 1.0,
        ],
        "emissions": [
            1.5, -0.5, 0.25,
            -0.5, 1.5, 0.5,
            0.25, -0.25, 1.75,
            -1.0, -0.5, -0.25,
        ],
        "bias": [0.125, -0.125, 0.25, -0.25],
    }
    obs_crf = [
        # 5 steps * 3 features
        [
            2.0, 0.0, 0.0,
            0.0, 2.0, 0.0,
            0.0, 0.0, 2.0,
            0.0, 0.0, 2.0,
            1.0, 0.0, 0.0,
        ],
        [
            0.5, 1.0, -0.5,
            -1.0, 0.5, 1.5,
            1.5, -0.5, 0.25,
            0.25, 1.25, -0.25,
            -0.5, -0.5, 1.0,
        ],
    ]
    fixtures.append(("crf_viterbi", m_crf, obs_crf))

    # 7. Factorization Machine (identity + sigmoid)
    m_fm_id = {
        "schema": "caiman-mljson/1",
        "kind": "fm",
        "features": 4,
        "rank": 3,
        "link": "identity",
        "bias": 0.5,
        "weights": [0.25, -0.5, 1.0, -0.25],
        "factors": [
            0.5, -0.25, 0.125,
            -0.5, 0.75, 0.25,
            1.0, 0.25, -0.5,
            -0.25, 0.5, 0.5,
        ],
    }
    rows_fm = [
        [1.0, 2.0, -1.0, 0.5],
        [0.0, 0.0, 0.0, 0.0],
        [-1.5, 0.5, 2.0, -0.75],
    ]
    fixtures.append(("fm_identity", m_fm_id, rows_fm))

    m_fm_sig = dict(m_fm_id)
    m_fm_sig["link"] = "sigmoid"
    fixtures.append(("fm_sigmoid", m_fm_sig, rows_fm))

    # 8. Split Conformal (regression + classification)
    m_conf_reg = {
        "schema": "caiman-mljson/1",
        "kind": "conformal",
        "mode": "regression",
        "alpha": 0.1,
        "qhat": 0.375,
        "num_classes": 1,
    }
    fixtures.append(("conformal_reg", m_conf_reg, [[1.25], [-0.5], [10.0]]))

    m_conf_cls = {
        "schema": "caiman-mljson/1",
        "kind": "conformal",
        "mode": "classification",
        "alpha": 0.05,
        "qhat": 0.25,
        "num_classes": 4,
        "class_thresholds": [0.3, 0.25, 0.4, 0.2],
    }
    rows_conf_cls = [
        [0.75, 0.15, 0.05, 0.05],
        [0.10, 0.80, 0.65, 0.85],
        [0.0, 0.0, 0.0, 1.0],
    ]
    fixtures.append(("conformal_cls", m_conf_cls, rows_conf_cls))
    return fixtures


def flip_one_hex_char(h):
    last = h[-1]
    repl = "1" if last == "0" else ("0" if last in "123456789abcdef" else "0")
    if last == "a":
        repl = "b"
    elif last == "0":
        repl = "1"
    else:
        repl = chr(ord(last) ^ 1)
    return h[:-1] + repl


def write_negative_fixtures(neg_dir, sample_raw, sample_emb_hex, sample_sidecar_hex):
    os.makedirs(neg_dir, exist_ok=True)
    specs = []

    # 1. 1-bit tampered embedded hash
    emb_tampered = sample_raw.replace(sample_emb_hex.encode("ascii"), flip_one_hex_char(sample_emb_hex).encode("ascii"), 1)
    specs.append(("neg_tamper_embedded.json", emb_tampered, sample_sidecar_hex, "BadHash", "embedded"))

    # 2. 1-bit tampered payload (flip '1' -> '0' or '2' inside weights)
    idx = sample_raw.find(b'"bias":[')
    assert idx > 0
    tamper_pos = idx + len(b'"bias":[')
    b_arr = bytearray(sample_raw)
    b_arr[tamper_pos] = b_arr[tamper_pos] ^ 1
    specs.append(("neg_tamper_payload.json", bytes(b_arr), sample_sidecar_hex, "BadHash", "both"))

    # 3. 1-bit tampered sidecar hash
    specs.append(("neg_tamper_sidecar.json", sample_raw, flip_one_hex_char(sample_sidecar_hex), "BadHash", "sidecar"))

    # 4. >= 16 KB (16384 bytes exactly)
    pad_len = MAX_ENVELOPE_BYTES - len(sample_raw) + 10
    big_obj = json.loads(sample_raw.decode("utf-8"))
    big_obj["pad"] = "a" * pad_len
    big_raw = json.dumps(big_obj, separators=(",", ":")).encode("utf-8")
    assert len(big_raw) >= MAX_ENVELOPE_BYTES
    specs.append(("neg_oversize_16k.json", big_raw, hashlib.sha256(big_raw).hexdigest(), "SizeLimit", "both"))

    def seal_raw_neg(raw_template):
        placeholder = b"0" * 64
        assert raw_template.count(placeholder) == 1
        h = hashlib.sha256(raw_template).hexdigest().encode("ascii")
        final = raw_template.replace(placeholder, h, 1)
        return final, hashlib.sha256(final).hexdigest()

    # 5. Unquoted NaN literal (invalid JSON syntax, sidecar mode)
    nan_lit = b'{"schema":"caiman-mljson/1","kind":"conformal","mode":"regression","alpha":0.1,"qhat":NaN,"num_classes":1}'
    specs.append(("neg_nan_literal.json", nan_lit, hashlib.sha256(nan_lit).hexdigest(), "JsonSyntax", "sidecar"))

    # 6. 1e999 Inf overflow
    inf_raw, inf_sc = seal_raw_neg(
        b'{"schema":"caiman-mljson/1","kind":"conformal","mode":"regression","alpha":0.1,"qhat":1e999,"num_classes":1,"sha256":"' + b"0" * 64 + b'"}'
    )
    specs.append(("neg_inf_overflow.json", inf_raw, inf_sc, "InvalidNumber", "both"))

    # 7. "NaN" string in numeric field
    nan_str, nan_str_sc = seal_raw_neg(
        b'{"schema":"caiman-mljson/1","kind":"conformal","mode":"regression","alpha":0.1,"qhat":"NaN","num_classes":1,"sha256":"' + b"0" * 64 + b'"}'
    )
    specs.append(("neg_nan_string.json", nan_str, nan_str_sc, "JsonSchema", "both"))

    # 8. Bad dimensions (weights length mismatch)
    bad_dim, bad_dim_sc = seal_raw_neg(
        b'{"schema":"caiman-mljson/1","kind":"linear","features":2,"outputs":1,"link":"identity","weights":[1.0],"bias":[0.0],"sha256":"' + b"0" * 64 + b'"}'
    )
    specs.append(("neg_bad_dim.json", bad_dim, bad_dim_sc, "BadDimension", "both"))

    # 9. Zero scale
    zero_scale, zero_scale_sc = seal_raw_neg(
        b'{"schema":"caiman-mljson/1","kind":"linear","features":1,"outputs":1,"link":"identity","weights":[1.0],"bias":[0.0],"scale":[0.0],"sha256":"' + b"0" * 64 + b'"}'
    )
    specs.append(("neg_zero_scale.json", zero_scale, zero_scale_sc, "InvalidNumber", "both"))

    # 10. Unsupported kind
    bad_kind, bad_kind_sc = seal_raw_neg(
        b'{"schema":"caiman-mljson/1","kind":"neural_net","features":1,"sha256":"' + b"0" * 64 + b'"}'
    )
    specs.append(("neg_unknown_kind.json", bad_kind, bad_kind_sc, "UnsupportedKind", "both"))

    # 11. Unknown extra key (strict flags=1)
    unk_key, unk_key_sc = seal_raw_neg(
        b'{"schema":"caiman-mljson/1","kind":"conformal","mode":"regression","alpha":0.1,"qhat":0.5,"num_classes":1,"extra":1,"sha256":"' + b"0" * 64 + b'"}'
    )
    specs.append(("neg_unknown_key.json", unk_key, unk_key_sc, "JsonSchema", "both"))

    # 12. Syntax error
    bad_syn = b'{"schema":"caiman-mljson/1","kind":"conformal"'
    specs.append(("neg_bad_syntax.json", bad_syn, hashlib.sha256(bad_syn).hexdigest(), "JsonSyntax", "both"))

    # 13. Tree cycle (left <= self)
    bad_tree, bad_tree_sc = seal_raw_neg(
        b'{"schema":"caiman-mljson/1","kind":"trees","features":1,"outputs":1,"link":"identity","base":[0.0],'
        b'"trees":[{"output":0,"nodes":2}],"nodes":['
        b'{"leaf":false,"feature":0,"op":"lt","val":0.5,"left":0,"right":1,"miss":"l"},{"leaf":true,"val":1.0}],"sha256":"' + b"0" * 64 + b'"}'
    )
    specs.append(("neg_bad_tree_cycle.json", bad_tree, bad_tree_sc, "BadDimension", "both"))

    manifest_neg = []
    for fname, raw, sc_hex, exp_err, mode in specs:
        fpath = os.path.join(neg_dir, fname)
        with open(fpath, "wb") as f:
            f.write(raw)
        with open(fpath + ".sha256", "w", encoding="utf-8") as f:
            f.write(sc_hex + "\n")
        manifest_neg.append({
            "file": fname,
            "sha256": sc_hex,
            "expected_error": exp_err,
            "mode": mode,
            "size": len(raw),
        })
    return manifest_neg


def export_all(out_dir, seed):
    rng = random.Random(seed)
    os.makedirs(out_dir, exist_ok=True)
    neg_dir = os.path.join(out_dir, "neg")
    fixtures = build_valid_fixtures(rng)
    manifest = {"seed": seed, "models": [], "negative": []}

    sample_pair = None
    for name, model, rows in fixtures:
        raw, emb_hex, sidecar_hex = seal_envelope(model)
        jpath = os.path.join(out_dir, f"{name}.json")
        with open(jpath, "wb") as f:
            f.write(raw)
        with open(jpath + ".sha256", "w", encoding="utf-8") as f:
            f.write(sidecar_hex + "\n")
        if name == "linear_sigmoid":
            sample_pair = (raw, emb_hex, sidecar_hex)

        golden_rows = []
        kind = model["kind"]
        for r in rows:
            if kind == "linear":
                mg, out = score_linear(model, r)
                golden_rows.append({"input": r, "margins": mg, "outputs": out})
            elif kind == "trees":
                mg, out = score_trees(model, r)
                golden_rows.append({"input": r, "margins": mg, "outputs": out})
            elif kind == "crf":
                steps = len(r) // model["num_features"]
                path, total = score_crf(model, r, steps)
                golden_rows.append({"input": r, "steps": steps, "path": path, "score": total})
            elif kind == "fm":
                mg, out = score_fm(model, r)
                golden_rows.append({"input": r, "margin": mg, "output": out})
            elif kind == "conformal":
                if model["mode"] == "regression":
                    lo, hi = score_conformal_reg(model, r[0])
                    golden_rows.append({"input": r, "lo": lo, "hi": hi})
                else:
                    mask = score_conformal_cls(model, r)
                    golden_rows.append({"input": r, "mask": mask, "card": sum(mask)})

        manifest["models"].append({
            "name": name,
            "kind": kind,
            "mode": model.get("mode", ""),
            "link": model.get("link", ""),
            "compare": model.get("compare", ""),
            "size": len(raw),
            "embedded_sha256": emb_hex,
            "sidecar_sha256": sidecar_hex,
            "rows": golden_rows,
        })

    assert sample_pair is not None
    manifest["negative"] = write_negative_fixtures(neg_dir, *sample_pair)
    with open(os.path.join(out_dir, "manifest.json"), "w", encoding="utf-8") as f:
        json.dump(manifest, f, indent=2)
    write_tsv_indexes(out_dir, manifest)
    return manifest


def write_tsv_indexes(out_dir, manifest):
    g_lines = []
    for m in manifest["models"]:
        g_lines.append(
            f"MODEL\t{m['name']}\t{m['kind']}\t{m['mode']}\t{m['link']}\t{m['compare']}\t{m['size']}\t{m['embedded_sha256']}\t{m['sidecar_sha256']}"
        )
        kind = m["kind"]
        for idx, r in enumerate(m["rows"]):
            inp = " ".join(fmt_float_list(r["input"]))
            if kind in ("linear", "trees"):
                mg = " ".join(fmt_float_list(r["margins"]))
                out = " ".join(fmt_float_list(r["outputs"]))
                g_lines.append(f"ROW\t{m['name']}\t{idx}\t{inp}\t{mg}\t{out}")
            elif kind == "crf":
                path_s = " ".join(str(x) for x in r["path"])
                sc_s = fmt_float_list([r["score"]])[0]
                g_lines.append(f"ROW\t{m['name']}\t{idx}\t{r['steps']}\t{inp}\t{path_s}\t{sc_s}")
            elif kind == "fm":
                mg_s = fmt_float_list([r["margin"]])[0]
                out_s = fmt_float_list([r["output"]])[0]
                g_lines.append(f"ROW\t{m['name']}\t{idx}\t{inp}\t{mg_s}\t{out_s}")
            elif kind == "conformal":
                if m["mode"] == "regression":
                    lo_s, hi_s = fmt_float_list([r["lo"], r["hi"]])
                    g_lines.append(f"ROW\t{m['name']}\t{idx}\t{inp}\t{lo_s}\t{hi_s}")
                else:
                    mask_s = " ".join(str(x) for x in r["mask"])
                    g_lines.append(f"ROW\t{m['name']}\t{idx}\t{inp}\t{mask_s}\t{r['card']}")
    with open(os.path.join(out_dir, "golden.tsv"), "w", encoding="utf-8") as f:
        f.write("\n".join(g_lines) + "\n")

    n_lines = []
    for n in manifest["negative"]:
        n_lines.append(f"{n['file']}\t{n['sha256']}\t{n['expected_error']}\t{n['mode']}\t{n['size']}")
    with open(os.path.join(out_dir, "neg.tsv"), "w", encoding="utf-8") as f:
        f.write("\n".join(n_lines) + "\n")


def main():
    ap = argparse.ArgumentParser(description="Export SHA-256-sealed ML JSON fixtures and golden parity vectors.")
    ap.add_argument("--out-dir", required=True, help="Output directory for generated fixtures and manifest.json")
    ap.add_argument("--seed", type=int, default=2382, help="PRNG seed (default: 2382)")
    args = ap.parse_args()
    manifest = export_all(args.out_dir, args.seed)
    print(f"exported {len(manifest['models'])} valid models and {len(manifest['negative'])} negative cases to {args.out_dir}")


if __name__ == "__main__":
    main()
