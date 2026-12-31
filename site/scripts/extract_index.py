#!/usr/bin/env python3
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

"""Extract the deterministic Caiman self-documentation index from repository sources
and `caiman-proto doc` output, writing site/data/caiman-index.json and
site/data/caiman-index.js."""

import argparse
import glob
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover - Python < 3.11 fallback
    tomllib = None

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from diag_examples import ADVISE_RULES_META, DIAGNOSTIC_META, EXTRA_DIAGNOSTICS


EFFECTS_TAXONOMY = [
    {
        "dx_tag": "Pure",
        "compiler_keywords": [],
        "source": "default (no with clause, non-alloc)",
        "description": "No network, disk, clock, randomness, suspension, foreign FFI, or CORE_MAP heap allocation.",
    },
    {
        "dx_tag": "Alloc",
        "compiler_keywords": ["alloc=yes", "alloc=bounded"],
        "source": "CORE_MAP.json",
        "description": "Allocates heap or buffer memory according to CORE_MAP (alloc is yes or bounded).",
    },
    {
        "dx_tag": "File",
        "compiler_keywords": ["Disk"],
        "source": "checker.rs (with Disk)",
        "description": "Reads, writes, syncs, or lists host files and directories (compiler effect: Disk).",
    },
    {
        "dx_tag": "Net",
        "compiler_keywords": ["Net"],
        "source": "checker.rs (with Net)",
        "description": "Performs socket or network operations (compiler effect: Net).",
    },
    {
        "dx_tag": "Clock",
        "compiler_keywords": ["Clock"],
        "source": "checker.rs (with Clock)",
        "description": "Reads monotonic or wall-clock time (compiler effect: Clock).",
    },
    {
        "dx_tag": "Foreign",
        "compiler_keywords": ["Foreign[X]"],
        "source": "checker.rs (with Foreign[X])",
        "description": "Calls into a declared C library via @foreign(lib: X) (compiler effect: Foreign[X]).",
    },
    {
        "dx_tag": "Spawn",
        "compiler_keywords": ["Spawn"],
        "source": "checker.rs (with Spawn)",
        "description": "Starts a scoped concurrent riverflow (compiler effect: Spawn).",
    },
    {
        "dx_tag": "Suspend",
        "compiler_keywords": ["Suspend"],
        "source": "checker.rs (with Suspend)",
        "description": "May yield/suspend on channels, sockets, or timers (compiler effect: Suspend).",
    },
    {
        "dx_tag": "Rand",
        "compiler_keywords": ["Rand"],
        "source": "checker.rs (with Rand)",
        "description": "Reads randomness capability (compiler effect: Rand).",
    },
]

DX_EFFECT_ORDER = ["Pure", "Alloc", "File", "Net", "Clock", "Foreign", "Spawn", "Suspend", "Rand"]

FAMILY_BY_PREFIX = {
    "01": "Ownership",
    "02": "Regions/Arenas",
    "03": "Effects",
    "04": "Send/Isolation",
    "05": "Result/Errors",
    "06": "Traits/Registries",
    "07": "Visibility/FFI",
    "08": "Cancellation",
    "09": "Targets",
    "10": "Derivation/Wire",
    "11": "Riverflows",
    "12": "Channels",
    "13": "Scopes",
    "14": "Types/Patterns",
    "15": "Packages/Context",
    "16": "Size/Tailcall",
}


def parse_toml_file(path: Path) -> dict:
    raw = path.read_text(encoding="utf-8")
    if tomllib is not None:
        return tomllib.loads(raw)
    # Minimal TOML subset fallback for older Python
    data: dict = {}
    section = data
    for line in raw.splitlines():
        line = re.sub(r'#[^"]*$', "", line).strip()
        if not line:
            continue
        if line.startswith("[") and line.endswith("]"):
            parts = line[1:-1].strip().split(".")
            cur = data
            for p in parts:
                cur = cur.setdefault(p, {})
            section = cur
        elif "=" in line:
            k, v = line.split("=", 1)
            k = k.strip()
            v = v.strip()
            if v.startswith("[") and v.endswith("]"):
                inner = v[1:-1].strip()
                section[k] = [x.strip().strip('"') for x in inner.split(",") if x.strip()] if inner else []
            elif v.startswith('"') and v.endswith('"'):
                section[k] = v[1:-1]
            elif v in ("true", "false"):
                section[k] = v == "true"
            elif re.match(r"^-?\d+$", v):
                section[k] = int(v)
            else:
                section[k] = v
    return data


def split_top_level(text: str, sep: str = ",") -> list[str]:
    parts: list[str] = []
    cur: list[str] = []
    depth = 0
    for ch in text:
        if ch in "([":
            depth += 1
        elif ch in ")]":
            depth = max(0, depth - 1)
        if ch == sep and depth == 0:
            item = "".join(cur).strip()
            if item:
                parts.append(item)
            cur = []
        else:
            cur.append(ch)
    tail = "".join(cur).strip()
    if tail:
        parts.append(tail)
    return parts


def strip_backticks(text: str) -> str:
    return text.replace("`", "")


INDEXED_SOURCE_INPUTS = [
    "std",
    "CORE_MAP.json",
    "docs/spec/ERROR_CODES.md",
    "docs/design/ARCHITECTURE.md",
    "prototype/src",
    "tools/layers/triggers",
    "docs/recipes",
    "examples/recipes",
]


def resolve_source_commit(repo_root: Path) -> str:
    proc = subprocess.run(
        [
            "git",
            "-C",
            str(repo_root),
            "log",
            "-n",
            "1",
            "--format=%H",
            "--",
            *INDEXED_SOURCE_INPUTS,
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    sha = proc.stdout.strip() if proc.returncode == 0 else ""
    if not sha:
        head_proc = subprocess.run(
            ["git", "-C", str(repo_root), "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
            check=True,
        )
        sha = head_proc.stdout.strip()
    if not re.match(r"^[0-9a-f]{40}$", sha):
        raise RuntimeError(f"Unexpected git source commit SHA: {sha!r}")
    return sha


def extract_guarantees(repo_root: Path) -> list[dict]:
    arch_path = repo_root / "docs" / "design" / "ARCHITECTURE.md"
    lines = arch_path.read_text(encoding="utf-8").splitlines()
    guarantees: list[dict] = []
    for line in lines:
        m = re.match(r"^\|\s*(G[1-8])\s*\|\s*([^|]+)\|\s*([^|]+)\|\s*([^|]+)\|\s*$", line)
        if not m:
            continue
        gid = m.group(1).strip()
        name = strip_backticks(m.group(2).strip())
        mech_raw = strip_backticks(m.group(3).strip())
        why_core = strip_backticks(m.group(4).strip())
        mechanisms = split_top_level(mech_raw, ",")
        guarantees.append(
            {
                "id": gid,
                "name": name,
                "mechanisms": mechanisms,
                "why_core": why_core,
            }
        )
    if len(guarantees) != 8:
        raise RuntimeError(f"Expected 8 guarantees G1..G8, found {len(guarantees)}")
    return guarantees


def tokenize_cm(src: str) -> list[tuple[str, str, int, int, int]]:
    """Tokenize Caiman source into (kind, value, line, start_idx, end_idx)."""
    tokens: list[tuple[str, str, int, int, int]] = []
    i = 0
    n = len(src)
    line = 1
    while i < n:
        c = src[i]
        if c == "\n":
            line += 1
            i += 1
        elif c in " \t\r":
            i += 1
        elif src[i : i + 2] == "//":
            nl = src.find("\n", i)
            i = n if nl == -1 else nl
        elif c == '"':
            start = i
            start_line = line
            i += 1
            while i < n:
                if src[i] == "\\":
                    i += 2
                elif src[i] == '"':
                    i += 1
                    break
                else:
                    if src[i] == "\n":
                        line += 1
                    i += 1
            tokens.append(("STR", src[start:i], start_line, start, i))
        elif c.isalpha() or c == "_":
            start = i
            while i < n and (src[i].isalnum() or src[i] == "_"):
                i += 1
            tokens.append(("ID", src[start:i], line, start, i))
        elif c.isdigit():
            start = i
            while i < n and (src[i].isalnum() or src[i] in "._"):
                i += 1
            tokens.append(("NUM", src[start:i], line, start, i))
        else:
            tokens.append((c, c, line, i, i + 1))
            i += 1
    return tokens


def strip_line_comments_in_span(text: str) -> str:
    cleaned = [line.split("//", 1)[0] for line in text.splitlines()]
    return re.sub(r"\s+", " ", " ".join(cleaned)).strip()


def extract_doc_and_core(lines: list[str], decl_line: int) -> tuple[str, str, str | None]:
    """Scan upwards from decl_line (1-based) for /// docs, // docs, and // core:."""
    idx = decl_line - 2
    triple: list[str] = []
    plain: list[str] = []
    core_id: str | None = None
    while idx >= 0:
        s = lines[idx].strip()
        if not s:
            break
        if s.startswith("@"):
            idx -= 1
            continue
        if s.startswith("///"):
            triple.append(s[3:].strip())
            idx -= 1
            continue
        if s.startswith("//"):
            body = s[2:].strip()
            if body.startswith("core:"):
                m = re.search(r"\bid=(\S+)", body)
                if m:
                    core_id = m.group(1)
                idx -= 1
                continue
            if body.startswith("allow:") or body.startswith("allow-hint:"):
                idx -= 1
                continue
            if re.match(r"^[-=*#]{3,}", body) or re.search(r"[-=*#]{3,}$", body):
                break
            plain.append(body)
            idx -= 1
            continue
        break
    triple.reverse()
    plain.reverse()
    if triple:
        return " ".join(x for x in triple if x), "triple_slash", core_id
    if plain:
        return " ".join(x for x in plain if x), "leading_comment", core_id
    return "", "none", core_id


def extract_module_summary(src: str) -> str:
    block: list[str] = []
    for raw in src.splitlines():
        s = raw.strip()
        if s.startswith("//"):
            body = s[2:].strip()
            if body.startswith(("allow:", "core:", "----", "====")):
                break
            if body:
                block.append(body)
        else:
            break
    summary = " ".join(block)
    summary = re.sub(r"^std/[^:]+:\s*", "", summary)
    if len(summary) > 220:
        summary = summary[:217].rsplit(" ", 1)[0] + "..."
    return summary


def find_closing_brace(tokens: list[tuple[str, str, int, int, int]], open_idx: int) -> int:
    depth = 0
    for j in range(open_idx, len(tokens)):
        if tokens[j][0] == "{":
            depth += 1
        elif tokens[j][0] == "}":
            depth -= 1
            if depth == 0:
                return j
    return len(tokens) - 1


def parse_type_tokens(type_str: str) -> list[str]:
    return [t.lower() for t in re.findall(r"[A-Za-z_][A-Za-z0-9_]*", type_str)]


def parse_fn_signature(sig: str) -> tuple[str, list[str], list[dict], str, list[str]]:
    """Parse normalized fn signature into (name, type_params, params, return_type, raw_effects)."""
    s = sig.strip()
    if s.startswith("pub "):
        s = s[4:].strip()
    if not s.startswith("fn "):
        raise ValueError(f"Expected fn signature, got: {sig!r}")
    rest = s[3:].strip()
    m_name = re.match(r"^([A-Za-z_]\w*)", rest)
    if not m_name:
        raise ValueError(f"Cannot parse fn name in: {sig!r}")
    name = m_name.group(1)
    rest = rest[m_name.end() :].strip()

    type_params: list[str] = []
    if rest.startswith("["):
        depth = 0
        end_idx = -1
        for i, ch in enumerate(rest):
            if ch == "[":
                depth += 1
            elif ch == "]":
                depth -= 1
                if depth == 0:
                    end_idx = i
                    break
        if end_idx == -1:
            raise ValueError(f"Unterminated type params in: {sig!r}")
        tp_raw = rest[1:end_idx].strip()
        type_params = split_top_level(tp_raw, ",")
        rest = rest[end_idx + 1 :].strip()

    if not rest.startswith("("):
        raise ValueError(f"Expected '(' in: {sig!r}")
    depth = 0
    end_paren = -1
    for i, ch in enumerate(rest):
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
            if depth == 0:
                end_paren = i
                break
    if end_paren == -1:
        raise ValueError(f"Unterminated param list in: {sig!r}")
    params_raw = rest[1:end_paren].strip()
    tail = rest[end_paren + 1 :].strip()

    params: list[dict] = []
    if params_raw:
        for p in split_top_level(params_raw, ","):
            if ":" in p:
                pname, ptype_full = p.split(":", 1)
                pname = pname.strip()
                ptype_full = ptype_full.strip()
                mm = re.match(r"^(borrow|var|unique|own)\s+(.+)$", ptype_full)
                if mm:
                    raw_mode = mm.group(1)
                    mode = raw_mode
                    ptype = mm.group(2).strip()
                else:
                    raw_mode = ""
                    mode = "own"
                    ptype = ptype_full
                params.append({"name": pname, "mode": mode, "raw_mode": raw_mode, "type": ptype})
            else:
                mm = re.match(r"^(borrow|var|unique|own)\s+(self)$", p)
                if mm:
                    params.append({"name": "self", "mode": mm.group(1), "raw_mode": mm.group(1), "type": "Self"})
                else:
                    params.append({"name": p, "mode": "own", "raw_mode": "", "type": "Self"})

    raw_effects: list[str] = []
    # Split optional `: ReturnType` and optional `with Eff1, Eff2`
    m_with = re.search(r"\bwith\s+(.+)$", tail)
    if m_with:
        eff_str = m_with.group(1).strip()
        raw_effects = [e.strip() for e in split_top_level(eff_str, ",") if e.strip()]
        tail = tail[: m_with.start()].strip()

    return_type = "Unit"
    if tail.startswith(":"):
        return_type = tail[1:].strip() or "Unit"

    return name, type_params, params, return_type, raw_effects


def compute_dx_effects(raw_effects: list[str], core_entry: dict | None) -> list[str]:
    tags: set[str] = set()
    for eff in raw_effects:
        if eff == "Disk":
            tags.add("File")
        elif eff.startswith("Foreign["):
            tags.add("Foreign")
        elif eff in ("Net", "Clock", "Spawn", "Suspend", "Rand"):
            tags.add(eff)
        else:
            tags.add(eff)
    if core_entry is not None and core_entry.get("alloc") in ("yes", "bounded"):
        tags.add("Alloc")
    if not tags:
        return ["Pure"]
    ordered = [t for t in DX_EFFECT_ORDER if t in tags]
    extras = sorted(t for t in tags if t not in DX_EFFECT_ORDER)
    return ordered + extras


def parse_struct_fields(body_text: str) -> list[dict]:
    fields: list[dict] = []
    cleaned = strip_line_comments_in_span(body_text)
    if not cleaned:
        return fields
    for item in split_top_level(cleaned, ","):
        if ":" not in item:
            continue
        fname, ftype_raw = item.split(":", 1)
        fname = fname.strip()
        ftype_raw = ftype_raw.strip()
        mm = re.match(r"^(borrow|var|unique|own)\s+(.+)$", ftype_raw)
        if mm:
            fields.append({"name": fname, "type": mm.group(2).strip(), "mode": mm.group(1)})
        else:
            fields.append({"name": fname, "type": ftype_raw, "mode": None})
    return fields


def parse_enum_variants(body_text: str) -> list[dict]:
    variants: list[dict] = []
    cleaned = strip_line_comments_in_span(body_text)
    if not cleaned:
        return variants
    for item in split_top_level(cleaned, ","):
        m = re.match(r"^([A-Za-z_]\w*)(?:\((.*)\))?$", item.strip())
        if not m:
            continue
        vname = m.group(1)
        payload = split_top_level(m.group(2).strip(), ",") if m.group(2) else []
        variants.append({"name": vname, "payload": payload})
    return variants


def parse_trait_methods(src: str, tokens: list[tuple[str, str, int, int, int]], open_idx: int, close_idx: int) -> list[str]:
    methods: list[str] = []
    i = open_idx + 1
    while i < close_idx:
        kind, val, _, start, _ = tokens[i]
        if kind == "ID" and val == "fn":
            j = i + 1
            nest = 0
            while j < close_idx:
                tk = tokens[j][0]
                if tk in ("(", "["):
                    nest += 1
                elif tk in (")", "]"):
                    nest = max(0, nest - 1)
                elif tk in ("{", ";", "=") and nest == 0:
                    break
                j += 1
            if j < close_idx:
                sig = strip_line_comments_in_span(src[start : tokens[j][3]])
                methods.append(sig)
                if tokens[j][0] == "{":
                    i = find_closing_brace(tokens, j) + 1
                    continue
        i += 1
    return methods


def run_caiman_doc(repo_root: Path, caiman_proto: str, rel_cm_path: str) -> tuple[bool, set[str], dict[str, list[dict]]]:
    """Run `$CAIMAN_PROTO doc <file.cm>` and return (ok, emitted_fn_sigs, examples_by_fn)."""
    env = dict(os.environ)
    env["CAIMAN_STD_ROOT"] = str(repo_root / "std")
    proc = subprocess.run(
        [caiman_proto, "doc", rel_cm_path],
        cwd=str(repo_root),
        env=env,
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"caiman-proto doc {rel_cm_path} failed (exit {proc.returncode}): {proc.stderr.strip()}"
        )
    emitted_sigs: set[str] = set()
    examples_by_fn: dict[str, list[dict]] = {}
    current_fn: str | None = None
    in_examples = False
    current_rows: list[str] = []
    for raw in proc.stdout.splitlines():
        if raw.startswith(("fn ", "pub fn ")):
            if in_examples and current_fn and current_rows:
                examples_by_fn.setdefault(current_fn, []).append({"source": "inline", "rows": current_rows})
            in_examples = False
            current_rows = []
            sig = raw.strip()
            emitted_sigs.add(sig)
            m = re.match(r"^(?:pub\s+)?fn\s+([A-Za-z_]\w*)", sig)
            current_fn = m.group(1) if m else None
        elif raw.strip() == "examples:":
            if in_examples and current_fn and current_rows:
                examples_by_fn.setdefault(current_fn, []).append({"source": "inline", "rows": current_rows})
            in_examples = True
            current_rows = []
        elif in_examples and raw.startswith("        "):
            current_rows.append(raw.strip())
        elif raw.strip() == "":
            if in_examples and current_fn and current_rows:
                examples_by_fn.setdefault(current_fn, []).append({"source": "inline", "rows": current_rows})
            in_examples = False
            current_rows = []
    if in_examples and current_fn and current_rows:
        examples_by_fn.setdefault(current_fn, []).append({"source": "inline", "rows": current_rows})
    return True, emitted_sigs, examples_by_fn


def discover_std_manifests(repo_root: Path) -> dict[Path, tuple[Path, dict]]:
    manifests: dict[Path, tuple[Path, dict]] = {}
    for toml_path in sorted((repo_root / "std").glob("**/caiman.toml")):
        manifests[toml_path.parent.resolve()] = (toml_path, parse_toml_file(toml_path))
    return manifests


def resolve_manifest_for_file(cm_path: Path, manifests: dict[Path, tuple[Path, dict]]) -> tuple[Path, dict]:
    cur = cm_path.parent.resolve()
    while True:
        if cur in manifests:
            return manifests[cur]
        if cur.parent == cur:
            break
        cur = cur.parent
    raise RuntimeError(f"No caiman.toml found for {cm_path}")


def extract_modules_and_symbols(
    repo_root: Path,
    caiman_proto: str | None,
    core_std_by_id: dict[str, dict],
) -> tuple[list[dict], list[dict]]:
    manifests = discover_std_manifests(repo_root)
    cm_files = sorted(
        Path(p)
        for p in glob.glob(str(repo_root / "std" / "**" / "*.cm"), recursive=True)
        if not p.endswith("_test.cm")
    )
    if len(cm_files) != 35:
        raise RuntimeError(f"Expected 35 std/**/*.cm modules, found {len(cm_files)}")

    modules: list[dict] = []
    symbols: list[dict] = []
    seen_symbol_ids: set[str] = set()
    matched_core_ids: set[str] = set()

    for cm_path in cm_files:
        rel_path = cm_path.relative_to(repo_root).as_posix()
        manifest_path, manifest = resolve_manifest_for_file(cm_path, manifests)
        rel_manifest = manifest_path.relative_to(repo_root).as_posix()

        pkg_name = str(manifest.get("package", "std"))
        layer = int(manifest.get("layer", 1))
        dx_layer = "L1: Runtime-backed std" if layer == 1 else "L2: Library / FFI package"
        exposes = list(manifest.get("exposes", []))
        opaque = list(manifest.get("opaque", []))
        aggregates = list(manifest.get("aggregates", []))

        foreign_libs: list[dict] = []
        foreign_sec = manifest.get("foreign", {})
        if isinstance(foreign_sec, dict):
            for fname, fcfg in sorted(foreign_sec.items()):
                link_val = fcfg.get("link", [])
                if isinstance(link_val, str):
                    link_list = [link_val]
                else:
                    link_list = list(link_val)
                foreign_libs.append(
                    {
                        "name": fname,
                        "link": link_list,
                        "header": str(fcfg.get("header", "")),
                        "c_sources": list(fcfg.get("c_sources", [])),
                    }
                )

        stem = cm_path.stem
        if pkg_name == "std":
            module_id = f"std.{stem}"
            mod_display_name = stem
        elif stem == cm_path.parent.name:
            module_id = f"std.{cm_path.parent.name}"
            mod_display_name = cm_path.parent.name
        else:
            module_id = f"std.{cm_path.parent.name}.{stem}"
            mod_display_name = f"{cm_path.parent.name}/{stem}"

        src = cm_path.read_text(encoding="utf-8")
        lines = src.splitlines()
        tokens = tokenize_cm(src)

        if caiman_proto:
            doc_ok, doc_sigs, doc_examples = run_caiman_doc(repo_root, caiman_proto, rel_path)
        else:
            doc_ok, doc_sigs, doc_examples = False, set(), {}

        mod_symbols: list[dict] = []
        depth = 0
        i = 0
        while i < len(tokens):
            kind, val, ln, start, _ = tokens[i]
            if kind == "{":
                depth += 1
                i += 1
                continue
            if kind == "}":
                depth = max(0, depth - 1)
                i += 1
                continue

            if depth != 0 or kind != "ID":
                i += 1
                continue

            # Skip `pub` token itself; handled when inspecting the following declaration keyword
            if val == "fn":
                is_pub = i > 0 and tokens[i - 1][0] == "ID" and tokens[i - 1][1] == "pub"
                first_tok_idx = i - 1 if is_pub else i
                first_line = tokens[first_tok_idx][2]
                first_start = tokens[first_tok_idx][3]

                # Find body start: first `{`, `=`, or `;` at paren/bracket depth 0
                nest = 0
                j = i + 2
                while j < len(tokens):
                    tk = tokens[j][0]
                    if tk in ("(", "["):
                        nest += 1
                    elif tk in (")", "]"):
                        nest = max(0, nest - 1)
                    elif tk in ("{", "=", ";") and nest == 0:
                        break
                    j += 1
                if j >= len(tokens):
                    raise RuntimeError(f"Unterminated fn signature at {rel_path}:{first_line}")

                sig = strip_line_comments_in_span(src[first_start : tokens[j][3]])
                fn_name, type_params, params, return_type, raw_effects = parse_fn_signature(sig)
                doc, doc_source, core_id = extract_doc_and_core(lines, first_line)

                core_obj = None
                if core_id is not None:
                    if core_id not in core_std_by_id:
                        raise RuntimeError(
                            f"Annotation // core: id={core_id} at {rel_path}:{first_line} not found in CORE_MAP.json"
                        )
                    matched_core_ids.add(core_id)
                    c = core_std_by_id[core_id]
                    core_obj = {
                        "id": c["id"],
                        "cost": c.get("cost"),
                        "alloc": c.get("alloc"),
                        "syscalls": c.get("syscalls", 0),
                        "hot": c.get("hot", "none"),
                        "tune": None if c.get("tune") in (None, "none", "") else c.get("tune"),
                        "tests_count": len(c.get("tests", [])),
                        "test_kinds": list(c.get("test_kinds", [])),
                    }

                in_exposes = "*" in exposes or fn_name in exposes or fn_name in opaque or fn_name in aggregates
                is_internal = fn_name.startswith("_") or not in_exposes

                if caiman_proto and in_exposes:
                    if sig not in doc_sigs:
                        raise RuntimeError(
                            f"Exposed fn signature mismatch vs caiman-proto doc in {rel_path}:{first_line}: {sig!r}"
                        )

                dx_effects = compute_dx_effects(raw_effects, core_obj)
                param_types = [p["type"] for p in params]
                modes = [p["mode"] for p in params]
                sig_norm = (
                    f"Unit -> {return_type}"
                    if not param_types
                    else f"{' -> '.join(param_types)} -> {return_type}"
                )
                kw_set: list[str] = []
                for tok in (
                    [fn_name.lower()]
                    + [t for pt in param_types for t in parse_type_tokens(pt)]
                    + parse_type_tokens(return_type)
                    + [module_id.lower()]
                ):
                    if tok not in kw_set:
                        kw_set.append(tok)

                sym_id = f"{module_id}.{fn_name}"
                if sym_id in seen_symbol_ids:
                    raise RuntimeError(f"Duplicate symbol id: {sym_id}")
                seen_symbol_ids.add(sym_id)

                mod_symbols.append(
                    {
                        "id": sym_id,
                        "name": fn_name,
                        "kind": "fn",
                        "module_id": module_id,
                        "package": pkg_name,
                        "layer": layer,
                        "file": rel_path,
                        "line": first_line,
                        "is_pub": is_pub,
                        "in_manifest_exposes": in_exposes,
                        "is_opaque": False,
                        "is_internal": is_internal,
                        "signature": sig,
                        "type_params": type_params,
                        "params": params,
                        "return_type": return_type,
                        "hoogle_tokens": {
                            "param_types": param_types,
                            "return_type": return_type,
                            "arity": len(params),
                            "modes": modes,
                            "sig_normalized": sig_norm,
                            "keywords": kw_set,
                        },
                        "raw_effects": raw_effects,
                        "dx_effects": dx_effects,
                        "doc": doc,
                        "doc_source": doc_source,
                        "core": core_obj,
                        "examples": doc_examples.get(fn_name, []),
                        "fields": [],
                        "variants": [],
                        "methods": [],
                        "closes": None,
                    }
                )
                if tokens[j][0] == "{":
                    i = find_closing_brace(tokens, j) + 1
                    continue
                i = j + 1
                continue

            if val in ("struct", "enum", "trait", "unique", "resource"):
                if val in ("unique", "resource") and not (
                    i + 1 < len(tokens) and tokens[i + 1][0] == "ID" and tokens[i + 1][1] == "type"
                ):
                    i += 1
                    continue

                is_sealed = val == "trait" and i > 0 and tokens[i - 1][0] == "ID" and tokens[i - 1][1] == "sealed"
                first_tok_idx = i - 1 if is_sealed else i
                first_line = tokens[first_tok_idx][2]
                first_start = tokens[first_tok_idx][3]

                name_idx = i + 2 if val in ("unique", "resource") else i + 1
                tname = tokens[name_idx][1]
                kind_name = (
                    "unique_type"
                    if val == "unique"
                    else "resource_type"
                    if val == "resource"
                    else val
                )

                open_brace = name_idx + 1
                while open_brace < len(tokens) and tokens[open_brace][0] != "{":
                    open_brace += 1
                close_brace = find_closing_brace(tokens, open_brace)

                header_text = strip_line_comments_in_span(src[first_start : tokens[open_brace][3]])
                body_text = src[tokens[open_brace][4] : tokens[close_brace][3]]

                fields: list[dict] = []
                variants: list[dict] = []
                methods: list[str] = []
                closes: str | None = None

                if kind_name in ("struct", "unique_type"):
                    fields = parse_struct_fields(body_text)
                    signature = f"{header_text} {{ {', '.join(f['name'] + ': ' + ((f['mode'] + ' ') if f['mode'] else '') + f['type'] for f in fields)} }}" if fields else f"{header_text} {{}}"
                elif kind_name == "enum":
                    variants = parse_enum_variants(body_text)
                    v_strs = [
                        f"{v['name']}({', '.join(v['payload'])})" if v["payload"] else v["name"]
                        for v in variants
                    ]
                    signature = f"{header_text} {{ {', '.join(v_strs)} }}" if v_strs else f"{header_text} {{}}"
                elif kind_name == "trait":
                    methods = parse_trait_methods(src, tokens, open_brace, close_brace)
                    signature = f"{header_text} {{ ... }}" if methods else f"{header_text} {{}}"
                elif kind_name == "resource_type":
                    m_closes = re.search(r"\bcloses\s+([A-Za-z_]\w*)", header_text)
                    closes = m_closes.group(1) if m_closes else None
                    fields = parse_struct_fields(body_text)
                    signature = f"{header_text} {{ }}"
                else:
                    signature = header_text

                doc, doc_source, _ = extract_doc_and_core(lines, first_line)
                in_exposes = "*" in exposes or tname in exposes or tname in opaque or tname in aggregates
                is_opaque = tname in opaque or tname in aggregates
                is_internal = tname.startswith("_") or not in_exposes

                kw_set = []
                for tok in (
                    [tname.lower(), kind_name.lower(), module_id.lower()]
                    + [t for f in fields for t in parse_type_tokens(f["type"])]
                    + [t for v in variants for p in v["payload"] for t in parse_type_tokens(p)]
                    + [t for m in methods for t in parse_type_tokens(m)]
                ):
                    if tok not in kw_set:
                        kw_set.append(tok)

                sym_id = f"{module_id}.{tname}"
                if sym_id in seen_symbol_ids:
                    raise RuntimeError(f"Duplicate symbol id: {sym_id}")
                seen_symbol_ids.add(sym_id)

                mod_symbols.append(
                    {
                        "id": sym_id,
                        "name": tname,
                        "kind": kind_name,
                        "module_id": module_id,
                        "package": pkg_name,
                        "layer": layer,
                        "file": rel_path,
                        "line": first_line,
                        "is_pub": False,
                        "in_manifest_exposes": in_exposes,
                        "is_opaque": is_opaque,
                        "is_internal": is_internal,
                        "signature": signature,
                        "type_params": [],
                        "params": [],
                        "return_type": None,
                        "hoogle_tokens": {
                            "param_types": [],
                            "return_type": None,
                            "arity": 0,
                            "modes": [],
                            "sig_normalized": tname,
                            "keywords": kw_set,
                        },
                        "raw_effects": [],
                        "dx_effects": ["Pure"],
                        "doc": doc,
                        "doc_source": doc_source,
                        "core": None,
                        "examples": [],
                        "fields": fields,
                        "variants": variants,
                        "methods": methods,
                        "closes": closes,
                    }
                )
                i = close_brace + 1
                continue

            i += 1

        mod_symbols.sort(key=lambda s: (s["module_id"], s["line"], s["name"]))
        symbols.extend(mod_symbols)

        modules.append(
            {
                "id": module_id,
                "name": mod_display_name,
                "package": pkg_name,
                "layer": layer,
                "dx_layer": dx_layer,
                "path": rel_path,
                "manifest_path": rel_manifest,
                "exposes": exposes,
                "opaque": opaque,
                "aggregates": aggregates,
                "foreign_libs": foreign_libs,
                "doc_summary": extract_module_summary(src),
                "caiman_doc_ok": doc_ok,
                "symbol_count": len(mod_symbols),
                "exported_count": sum(1 for s in mod_symbols if s["in_manifest_exposes"]),
            }
        )

    if len(matched_core_ids) != len(core_std_by_id):
        missing = sorted(set(core_std_by_id.keys()) - matched_core_ids)
        raise RuntimeError(f"Unmatched CORE_MAP.json std entries ({len(missing)}): {missing[:10]}")

    modules.sort(key=lambda m: m["id"])
    symbols.sort(key=lambda s: (s["module_id"], s["line"], s["name"]))
    return modules, symbols


def load_triggers(repo_root: Path) -> dict[str, str]:
    """Read real trigger snippets from tools/layers/triggers/L0..L4/ (lowest layer first)."""
    triggers: dict[str, str] = {}
    triggers_root = repo_root / "tools" / "layers" / "triggers"
    for level in ("L0", "L1", "L2", "L3", "L4"):
        level_dir = triggers_root / level
        if not level_dir.is_dir():
            continue
        for entry in sorted(level_dir.iterdir()):
            if entry.is_file() and entry.suffix == ".cm":
                code = entry.stem
                if code not in triggers:
                    triggers[code] = entry.read_text(encoding="utf-8").strip()
            elif entry.is_dir():
                code = entry.name
                if code in triggers:
                    continue
                parts: list[str] = []
                for f in sorted(entry.rglob("*")):
                    if f.is_file():
                        rel = f.relative_to(entry).as_posix()
                        content = f.read_text(encoding="utf-8").strip()
                        prefix = "#" if f.name.endswith(".toml") else "//"
                        parts.append(f"{prefix} === {rel} ===\n{content}")
                if parts:
                    triggers[code] = "\n\n".join(parts)
    return triggers


def family_for_code(code: str) -> str:
    prefix = code[1:3]
    if prefix in FAMILY_BY_PREFIX:
        return FAMILY_BY_PREFIX[prefix]
    raise RuntimeError(f"Unknown diagnostic family prefix for code {code!r}")


def extract_diagnostics(repo_root: Path) -> list[dict]:
    triggers = load_triggers(repo_root)
    error_codes_path = repo_root / "docs" / "spec" / "ERROR_CODES.md"
    diagnostics: list[dict] = []
    seen_codes: set[str] = set()

    for line in error_codes_path.read_text(encoding="utf-8").splitlines():
        m = re.match(r"^\|\s*((?:E|W|H)\d{4})\s*\|\s*([^|]+)\|\s*(.+?)\s*\|$", line)
        if not m:
            continue
        code = m.group(1).strip()
        rules = [r.strip() for r in m.group(2).split(",") if r.strip()]
        summary = m.group(3).strip()
        kind = "error" if code.startswith("E") else "warning" if code.startswith("W") else "hint"
        reserved = "reserved:" in summary.lower()
        source_ref = "prototype/src/tailcall.rs" if code.startswith("W161") else "docs/spec/ERROR_CODES.md"

        meta = DIAGNOSTIC_META.get(code)
        if not meta:
            raise RuntimeError(f"Missing diag_examples metadata for {code}")
        failing = triggers.get(code) or meta["failing_snippet"]
        if not failing or not meta["plain_explanation"] or not meta["fixed_snippet"]:
            raise RuntimeError(f"Incomplete diagnostic metadata for {code}")

        seen_codes.add(code)
        diagnostics.append(
            {
                "code": code,
                "kind": kind,
                "severity": kind,
                "family": family_for_code(code),
                "rules": rules,
                "title": meta["title"],
                "summary": summary,
                "plain_explanation": meta["plain_explanation"],
                "failing_snippet": failing,
                "fixed_snippet": meta["fixed_snippet"],
                "diagnostic_json_example": meta["diagnostic_json_example"],
                "reserved": reserved,
                "source_ref": source_ref,
            }
        )

    for extra in EXTRA_DIAGNOSTICS:
        code = extra["code"]
        if code in seen_codes:
            raise RuntimeError(f"Duplicate diagnostic code {code}")
        meta = DIAGNOSTIC_META.get(code)
        if not meta:
            raise RuntimeError(f"Missing diag_examples metadata for {code}")
        failing = triggers.get(code) or meta["failing_snippet"]
        if not failing or not meta["plain_explanation"] or not meta["fixed_snippet"]:
            raise RuntimeError(f"Incomplete diagnostic metadata for {code}")
        seen_codes.add(code)
        diagnostics.append(
            {
                "code": code,
                "kind": extra["kind"],
                "severity": extra["severity"],
                "family": extra["family"],
                "rules": extra["rules"],
                "title": meta["title"],
                "summary": extra["summary"],
                "plain_explanation": meta["plain_explanation"],
                "failing_snippet": failing,
                "fixed_snippet": meta["fixed_snippet"],
                "diagnostic_json_example": meta["diagnostic_json_example"],
                "reserved": extra["reserved"],
                "source_ref": extra["source_ref"],
            }
        )

    diagnostics.sort(key=lambda d: d["code"])
    return diagnostics


def extract_advise_rules(repo_root: Path) -> list[dict]:
    advise_path = repo_root / "prototype" / "src" / "advise.rs"
    text = advise_path.read_text(encoding="utf-8")
    m = re.search(r'const RULES:\s*\[&str;\s*4\]\s*=\s*\[([^\]]+)\];', text)
    if not m:
        raise RuntimeError("Could not verify RULES in prototype/src/advise.rs")
    source_rules = [s.strip().strip('"') for s in m.group(1).split(",")]
    meta_ids = [r["id"] for r in ADVISE_RULES_META]
    if source_rules != meta_ids:
        raise RuntimeError(f"advise.rs RULES {source_rules} != ADVISE_RULES_META {meta_ids}")
    return list(ADVISE_RULES_META)


def extract_recipes(repo_root: Path) -> list[dict]:
    """Parse all task-indexed recipes from docs/recipes/NNN-slug.md."""
    recipes_dir = repo_root / "docs" / "recipes"
    if not recipes_dir.is_dir():
        return []

    recipe_re = re.compile(r"^(\d{3}-[a-z0-9]+(?:-[a-z0-9]+)*)\.md$")
    key_re = re.compile(r"^([A-Z][A-Za-z]*):\s*(.*)$")
    marker_re = re.compile(r"^(Source|Output|Wrong source|Message):\s*`([^`]+)`$")
    fix_re = re.compile(r"^Fix diff:\s*`wrong` to `right`$")

    entries: list[tuple[str, Path]] = []
    for p in sorted(recipes_dir.iterdir()):
        if not p.is_file():
            continue
        m = recipe_re.match(p.name)
        if m:
            entries.append((m.group(1), p))
    entries.sort(key=lambda item: item[0])

    recipes: list[dict] = []
    for rid, md_path in entries:
        lines = md_path.read_text(encoding="utf-8").splitlines()
        title = lines[0][2:].strip() if lines and lines[0].startswith("# ") else rid
        header: dict[str, str] = {}
        blocks: dict[str, tuple[str, str]] = {}
        lead_prose: dict[str, list[str]] = {}
        all_prose: dict[str, list[str]] = {}

        section: str | None = None
        seen_marker_in_sec = False
        pending: tuple[str, str] | None = None
        in_fence = False
        cur_lines: list[str] = []

        for line in lines[1:]:
            if in_fence:
                if line == "```":
                    in_fence = False
                    if pending is not None:
                        mk, mpath = pending
                        blocks[mk] = (mpath, "\n".join(cur_lines))
                    pending = None
                    cur_lines = []
                else:
                    cur_lines.append(line)
                continue

            if line == "```" and pending is not None:
                in_fence = True
                cur_lines = []
                continue

            mm = marker_re.match(line)
            if mm:
                pending = (mm.group(1), mm.group(2))
                seen_marker_in_sec = True
                continue

            if fix_re.match(line):
                pending = ("Fix diff", "wrong to right")
                seen_marker_in_sec = True
                continue

            if line.startswith("## "):
                section = line[3:].strip()
                seen_marker_in_sec = False
                lead_prose.setdefault(section, [])
                all_prose.setdefault(section, [])
                continue

            if section is None:
                if not line.strip():
                    continue
                km = key_re.match(line)
                if km:
                    header[km.group(1)] = km.group(2).strip()
            else:
                all_prose[section].append(line)
                if not seen_marker_in_sec:
                    lead_prose[section].append(line)

        def clean_prose(raw_lines: list[str]) -> str:
            return " ".join(l.strip() for l in raw_lines if l.strip())

        def clean_bullets(raw_lines: list[str]) -> list[str]:
            out: list[str] = []
            for l in raw_lines:
                s = l.strip()
                if not s:
                    continue
                if s.startswith("- "):
                    s = s[2:].strip()
                s = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", s)
                out.append(s)
            return out

        mode = header.get("Mode", "run") or "run"
        args = header.get("Args", "")
        default_src = f"examples/recipes/{rid}.cm"
        default_wrong = f"examples/recipes/{rid}.wrong.cm"

        source_path, program = blocks.get("Source", (header.get("Run", default_src), ""))
        _, output = blocks.get("Output", ("", ""))
        wrong_path, wrong_program = blocks.get("Wrong source", (header.get("Wrong", default_wrong), ""))
        _, error_message = blocks.get("Message", ("", ""))
        _, fix_diff = blocks.get("Fix diff", ("", ""))

        tags = [t.strip() for t in header.get("Tags", "").split(",") if t.strip()]
        guide_sections = [
            int(g.strip()) for g in header.get("Guide", "").split(",") if g.strip().isdigit()
        ]
        error_codes = list(dict.fromkeys(re.findall(r"\b([EWH]\d{4})\b", error_message)))

        recipes.append(
            {
                "id": rid,
                "num": rid[:3],
                "title": title,
                "goal": header.get("Goal", ""),
                "tags": tags,
                "guide_sections": guide_sections,
                "mode": mode,
                "args": args,
                "doc_path": f"docs/recipes/{rid}.md",
                "source_path": source_path,
                "wrong_path": wrong_path,
                "program": program,
                "output": output,
                "why_safe": clean_bullets(all_prose.get("Why it is safe", [])),
                "wrong_program": wrong_program,
                "error_message": error_message,
                "error_codes": error_codes,
                "fix_diff": fix_diff,
                "program_explanation": clean_prose(lead_prose.get("Program", [])),
                "wrong_explanation": clean_prose(lead_prose.get("Wrong attempt", [])),
                "fix_explanation": clean_prose(lead_prose.get("Fix", [])),
                "see_also": clean_bullets(all_prose.get("See also", [])),
            }
        )

    return recipes


def build_index(repo_root: Path, caiman_proto: str | None) -> dict:
    core_map = json.loads((repo_root / "CORE_MAP.json").read_text(encoding="utf-8"))
    core_std_by_id = {
        p["id"]: p for p in core_map.get("pieces", []) if p.get("layer") == "std"
    }

    guarantees = extract_guarantees(repo_root)
    modules, symbols = extract_modules_and_symbols(repo_root, caiman_proto, core_std_by_id)
    diagnostics = extract_diagnostics(repo_root)
    advise_rules = extract_advise_rules(repo_root)
    recipes = extract_recipes(repo_root)

    recipes_by_code: dict[str, list[str]] = {}
    for recipe in recipes:
        for code in recipe["error_codes"]:
            recipes_by_code.setdefault(code, []).append(recipe["id"])
    for diag in diagnostics:
        diag["recipe_ids"] = sorted(recipes_by_code.get(diag["code"], []))

    fn_count = sum(1 for s in symbols if s["kind"] == "fn")
    type_count = len(symbols) - fn_count
    exported_count = sum(1 for s in symbols if s["in_manifest_exposes"])
    err_count = sum(1 for d in diagnostics if d["kind"] == "error")
    warn_count = sum(1 for d in diagnostics if d["kind"] == "warning")
    hint_count = sum(1 for d in diagnostics if d["kind"] == "hint")

    return {
        "schema_version": 1,
        "format": "caiman-index/1",
        "source_commit": resolve_source_commit(repo_root),
        "compiler_tool": "caiman-proto",
        "stats": {
            "module_count": len(modules),
            "symbol_count": len(symbols),
            "function_count": fn_count,
            "type_count": type_count,
            "exported_symbol_count": exported_count,
            "diagnostic_count": len(diagnostics),
            "error_count": err_count,
            "warning_count": warn_count,
            "hint_count": hint_count,
            "advise_rule_count": len(advise_rules),
            "recipe_count": len(recipes),
        },
        "guarantees": guarantees,
        "effects_taxonomy": EFFECTS_TAXONOMY,
        "modules": modules,
        "symbols": symbols,
        "diagnostics": diagnostics,
        "advise_rules": advise_rules,
        "recipes": recipes,
    }


def resolve_caiman_proto(explicit: str | None) -> str | None:
    if explicit:
        return explicit
    env_bin = os.environ.get("CAIMAN_PROTO")
    if env_bin:
        return env_bin
    for rel in (
        Path(".cache") / "caiman" / "target" / "tw1" / "debug" / "caiman-proto",
        Path(".cache") / "caiman" / "target" / "tw2" / "release" / "caiman-proto",
    ):
        cache_bin = Path.home() / rel
        if cache_bin.is_file() and os.access(cache_bin, os.X_OK):
            return str(cache_bin)
    return shutil.which("caiman-proto")


def write_outputs(index: dict, out_json: Path, out_js: Path) -> None:
    payload = json.dumps(index, indent=2, ensure_ascii=False)
    if "/Users/" in payload:
        raise RuntimeError("Refusing to emit output containing absolute /Users/ path")
    out_json.parent.mkdir(parents=True, exist_ok=True)
    out_js.parent.mkdir(parents=True, exist_ok=True)
    out_json.write_text(payload + "\n", encoding="utf-8")
    out_js.write_text(
        "/* Generated by site/scripts/extract_index.py — do not edit by hand. */\n"
        f"window.CAIMAN_INDEX = {payload};\n",
        encoding="utf-8",
    )


def main(argv: list[str] | None = None) -> int:
    default_root = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description="Extract Caiman self-documentation index.")
    parser.add_argument("--repo-root", type=Path, default=default_root, help="Repository root path")
    parser.add_argument("--caiman-proto", default=None, help="Path to precompiled caiman-proto binary")
    parser.add_argument("--out-json", type=Path, default=None, help="Output JSON path")
    parser.add_argument("--out-js", type=Path, default=None, help="Output JS wrapper path")
    parser.add_argument(
        "--skip-caiman-doc",
        action="store_true",
        help="Skip running caiman-proto doc (for offline parser-only unit tests)",
    )
    args = parser.parse_args(argv)

    repo_root = args.repo_root.resolve()
    out_json = (args.out_json or (repo_root / "site" / "data" / "caiman-index.json")).resolve()
    out_js = (args.out_js or (repo_root / "site" / "data" / "caiman-index.js")).resolve()

    caiman_proto = None if args.skip_caiman_doc else resolve_caiman_proto(args.caiman_proto)
    if not args.skip_caiman_doc and not caiman_proto:
        raise RuntimeError("caiman-proto binary not found; set --caiman-proto or CAIMAN_PROTO")

    index = build_index(repo_root, caiman_proto)
    write_outputs(index, out_json, out_js)
    print(
        f"Wrote {out_json.relative_to(repo_root) if out_json.is_relative_to(repo_root) else out_json} "
        f"and {out_js.relative_to(repo_root) if out_js.is_relative_to(repo_root) else out_js}: "
        f"{json.dumps(index['stats'])}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
