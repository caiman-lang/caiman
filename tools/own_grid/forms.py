#!/usr/bin/env python3
"""AST completeness of grammar G1 (lane 575; the pattern of tools/arena_fuzz/forms.py).

Every kind of the `ExprKind`, `Stmt` and `Pat` enums of the base's prototype/src/parser.rs has an entry here: written by
atoms of the grammar, a gap planned for G2, or a reason why it has no ownership route. `check()` fails when a kind has no
entry (a new kind on main), or an entry names a kind the parser no longer has, or an atom names something grammar.py lacks.

  forms.py --check [--parser PATH]
"""
import sys
sys.dont_write_bytecode = True
import os
import re

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)
import grammar as G

ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
PARSER = os.path.join(ROOT, "prototype", "src", "parser.rs")
ENUMS = ("ExprKind", "Stmt", "Pat")

# status, atoms or reason, detection regex (a program of the grid must match it for a written kind)
# an atom is "axis:name": decl, deliv, bind, wrap, cons, ctx
W, GAP, NA = "written", "gap", "none"
FORMS = {
    "ExprKind::Int": (W, ["decl:mkR", "ctx:loop"], r"\bbytes_new\(3\)"),
    "ExprKind::Float": (NA, "scalars: no Float value holds or leaves a buffer", None),
    "ExprKind::Str": (GAP, "G2: an owned `Str` payload (the class of lanes 545 and 564)", None),
    "ExprKind::Bool": (W, ["decl:AppError"], r"\bfalse\b"),
    "ExprKind::Var": (W, ["bind:let1", "bind:let2", "cons:let_sz"], r"\bs = s \+ sz\(\w+\)"),
    "ExprKind::Call": (W, ["deliv:call", "cons:sz"], r"\bmkN\(i\)"),
    "ExprKind::Spawn": (W, ["ctx:flow"], r"\bspawn\b"),
    "ExprKind::Binary": (W, ["cons:eq_ne", "cons:eq_eq", "cons:ne_let"], r" == bytes_new\(9\)"),
    "ExprKind::Neg": (NA, "scalars: integer negation moves no pointer", None),
    "ExprKind::Not": (NA, "scalars: boolean negation moves no pointer", None),
    "ExprKind::BitNot": (NA, "scalars: integer complement moves no pointer", None),
    "ExprKind::Try": (W, ["deliv:try", "deliv:tryE", "deliv:tryname", "deliv:trynameE", "cons:sz_try"], r"\)\?"),
    "ExprKind::If": (W, ["deliv:if", "wrap:if", "wrap:hb_if"], r"\bif i % 2 == 0 \{"),
    "ExprKind::Block": (W, ["deliv:blk", "wrap:blk", "wrap:blk_blk", "wrap:hb_blk"], r"\{ mkN\(i\) \}"),
    "ExprKind::TryBlock": (GAP, "G2: the `try { }` wrapper of the temporary grid (its value is a Result, so the cell's statement changes; D6, T_GAPS)", None),
    "ExprKind::With": (W, ["wrap:with"], r"\{ with x = mk\(i\)\? "),
    "ExprKind::StructLit": (W, ["decl:mkR", "cons:mv_struct"], r"\bRc \{ buf:"),
    "ExprKind::Field": (W, ["decl:Rc"], r"\.buf\b"),
    "ExprKind::Arena": (W, ["wrap:arena", "wrap:hb_arena"], r"\barena ar \{"),
    "ExprKind::NewIn": (NA, "arena allocation by a handle: the class of tools/arena_fuzz, not an ownership shape", None),
    "ExprKind::Decode": (NA, "decode copies untyped input into an owned value; no ownership route", None),
    "ExprKind::Method": (W, ["ctx:flow"], r"\.join\("),
    "ExprKind::Variant": (W, ["decl:AppError", "cons:mv_some", "cons:tag"], r"\bSome\(|\bOk\(|AppError::Bad"),
    "ExprKind::StaticCall": (GAP, "G2: `T::m(args)` needs a trait, an impl and a generic function (with the method and dyn owners)", None),
    "ExprKind::Match": (W, ["deliv:match", "wrap:match", "wrap:hb_match", "cons:mv_match"], r"\bmatch i % 2 \{"),
    "ExprKind::Is": (W, ["cons:tag", "cons:let_tag"], r"\bis (Some|Ok|None)\(?"),
    "ExprKind::VecLit": (NA, "a Vec literal holds plain elements only (E0111 otherwise), so no owned buffer enters it (B-691)", None),
    "ExprKind::Index": (NA, "a Vec index read copies a plain element (B-691)", None),
    "Stmt::Let": (W, ["bind:let1", "bind:let2", "deliv:name"], r"\blet t = "),
    "Stmt::Expr": (W, ["cons:stmt", "cons:sz"], r"^\s+s = s \+ sz\(", ),
    "Stmt::Return": (W, ["cons:sz_ret", "ctx:fn"], r"\breturn\b"),
    "Stmt::Discard": (W, ["cons:discard"], r"\bdiscard\b"),
    "Stmt::Assign": (GAP, "G2: an assignment to a field of an owner", None),
    "Stmt::IndexAssign": (NA, "a Vec index write stores a plain element (B-691)", None),
    "Stmt::LetPair": (NA, "channel ends: a separate class (matrix row M05), not an ownership shape of a temporary", None),
    "Stmt::LetFields": (W, ["cons:mv_destr", "decl:eatw"], r"\blet W \{ b, c \} ="),
    "Stmt::Var": (W, ["ctx:loop", "cons:mv_var"], r"\bvar s = 0;"),
    "Stmt::SetVar": (W, ["ctx:loop"], r"\bs = s \+ "),
    "Stmt::While": (W, ["ctx:loop", "cons:while_ne"], r"\bwhile i < n\b"),
    "Stmt::Break": (W, ["cons:sz_brk"], r"\bbreak;"),
    "Stmt::Continue": (W, ["cons:sz_cont"], r"\bcontinue;"),
    "Pat::Wild": (W, ["deliv:match", "cons:mv_match"], r"_ =>"),
    "Pat::Bind": (W, ["cons:mv_match"], r"\b(Ok|Some)\(b\) =>"),
    "Pat::Variant": (W, ["cons:mv_match"], r"\b(Ok|Some)\(b\) =>"),
    "Pat::Lit": (W, ["deliv:match"], r"\b0 =>"),
    "Pat::Or": (NA, "patlower.rs turns an or-pattern into flat arms before any ownership decision", None),
    "Pat::Nest": (NA, "patlower.rs turns a nested pattern into nested flat matches before any ownership decision", None),
}

# atoms of the temporary grid (D6) that G1 does not write, named in the study (not AST kinds)
EXTRA_GAPS = dict(G.T_GAPS)
EXTRA_GAPS["owner: method call, dyn dispatch, generic function, parameter"] = "G2 atoms of the study's section 5.1 (outside the AST table)"

_ATOM_TABLES = {"decl": G.DECLS, "deliv": G.DELIVS, "bind": G.BINDS, "wrap": G.ALL_WRAPS, "cons": G.CONS, "ctx": G.CTXS}


def ast_kinds(path=PARSER):
    """['ExprKind::Int', ...] read from the enums of parser.rs."""
    src = open(path).read()
    kinds = []
    for en in ENUMS:
        m = re.search(r"pub enum %s \{\n(.*?)\n\}" % en, src, re.S)
        if not m:
            raise SystemExit("forms: enum %s not found in %s" % (en, path))
        depth = 0
        for line in m.group(1).split("\n"):
            if depth == 0:
                v = re.match(r"    ([A-Z]\w*)", line)
                if v:
                    kinds.append("%s::%s" % (en, v.group(1)))
            depth += line.count("{") + line.count("(") - line.count("}") - line.count(")")
    return kinds


def check(parser_path=None, detect=False):
    """-> (ok, lines). ok is False when a kind has no entry, an entry has no kind, an atom is unknown or (detect) a written kind
    is in no program of the grid."""
    kinds = ast_kinds(parser_path or PARSER)
    lines, ok = [], True
    count = {W: 0, GAP: 0, NA: 0}
    missing = [k for k in kinds if k not in FORMS]
    stale = [k for k in FORMS if k not in kinds]
    text = None
    if detect:
        import gen
        text = "\n".join(r[3] for r in gen.grid()[0])
    for k in kinds:
        if k not in FORMS:
            lines.append("%-22s MISSING" % k)
            continue
        status, what, rx = FORMS[k]
        count[status] += 1
        if status == W:
            for a in what:
                axis, name = a.split(":", 1)
                if name not in _ATOM_TABLES[axis]:
                    ok = False
                    lines.append("%-22s unknown atom %s" % (k, a))
            note = ", ".join(what)
            if detect and not re.search(rx, text, re.M):
                ok = False
                note += "  [NOT FOUND in any program of the grid]"
        else:
            note = what
        lines.append("%-22s %-8s %s" % (k, status, note))
    if missing:
        ok = False
    for k in stale:
        ok = False
        lines.append("%-22s STALE (the parser has no such kind)" % k)
    lines.append("outside the AST table, gaps for G2 (the temporary grid of D6 and the study):")
    for k, why in EXTRA_GAPS.items():
        lines.append("  %-60s %s" % (k, why))
    split = ", ".join("%d %s" % (sum(1 for k in kinds if k.startswith(en + "::")), en) for en in ENUMS)
    lines.append("%d kinds (%s): %d written, %d gap (G2), %d no ownership route" % (len(kinds), split, count[W], count[GAP], count[NA]))
    lines.append("%d without an entry" % len(missing))
    return ok, lines


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    path = None
    if "--parser" in argv:
        path = argv[argv.index("--parser") + 1]
    if "--check" not in argv:
        print(__doc__)
        return 2
    ok, lines = check(path, detect=True)
    print("\n".join(lines))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
