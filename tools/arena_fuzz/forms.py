"""Form completeness (lane 110, H1/H3 c): every AST kind of prototype/src/parser.rs has a generator rule or a stated
reason why not. A test fails when a new kind appears without an entry; the gate step fails when a kind with a rule is
never produced by the seed set.

RULES maps a kind ("ExprKind::Try") to ("re", regex) (the kind is detected in the program text) or ("tag", tag) (the
generator tags the route) or ("na", reason). Detection works on the program text, not on what the generator claims.
"""
import os
import re

HERE = os.path.dirname(os.path.abspath(__file__))
PARSER = os.path.join(HERE, "..", "..", "prototype", "src", "parser.rs")
ENUMS = ("ExprKind", "Stmt", "Pat")

RULES = {
    "ExprKind::Int": ("re", r"\b\d+\b"),
    "ExprKind::Float": ("na", "no Float value holds or leaves an arena; floats carry no pointer"),
    "ExprKind::Str": ("re", r'"'),
    "ExprKind::Bool": ("re", r"\b(true|false)\b"),
    "ExprKind::Var": ("re", r"\b(let|var)\b"),
    "ExprKind::Call": ("re", r"\w\("),
    "ExprKind::Spawn": ("re", r"\bspawn\b"),
    "ExprKind::Binary": ("re", r"\w (==|<|\+) \w"),
    "ExprKind::Neg": ("na", "integer negation moves no pointer"),
    "ExprKind::Not": ("re", r"!\(|!c\b"),
    "ExprKind::BitNot": ("na", "integer complement moves no pointer"),
    "ExprKind::Try": ("re", r"\)\?|\w\?;"),
    "ExprKind::If": ("re", r"\bif\b"),
    "ExprKind::Block": ("tag", "block"),
    "ExprKind::TryBlock": ("re", r"\btry \{"),
    "ExprKind::StructLit": ("re", r"\b(Pkt|Boom) \{ b:"),
    "ExprKind::Field": ("re", r"\.(b|n|id|items)\b"),
    "ExprKind::Arena": ("re", r"\barena \w+ \{"),
    "ExprKind::NewIn": ("re", r"\.new_in\("),
    "ExprKind::Decode": ("na", "decode copies untyped input into an owned value; no arena route (open: B-680 note)"),
    "ExprKind::Method": ("re", r"\.(join|set|get)\("),
    "ExprKind::StaticCall": ("na", "T::m(args) needs a trait, an impl and a generic function, which the generator has none of; it is checked as a call of the bound trait method, covered by the arena forms special static_call_arena_reader (tools/gen_arena_forms.py, lane 283)"),
    "ExprKind::Variant": ("na", "a user enum variant holds no buffer (E0109) and the enum that wrapped the arena handle is gone (lane 111)"),
    "ExprKind::Match": ("re", r"\bmatch\b"),
    "ExprKind::Is": ("re", r"\bis (not )?Ok\("),
    "ExprKind::VecLit": ("na", "a Vec literal holds pointer-free plain elements only (E0111 otherwise), so no arena memory enters it; typed by lane 112 later (BACKLOG B-691)"),
    "ExprKind::Index": ("na", "a Vec index read copies a pointer-free plain element; no arena route (B-691)"),
    "Stmt::IndexAssign": ("na", "a Vec index write stores a pointer-free plain element; no arena route (B-691)"),
    "ExprKind::With": ("na", "a with block binds a resource, which the generator has none of; its value is its body's value, covered by the arena forms row with_tail (tools/gen_arena_forms.py, lane 156)"),
    "Stmt::Let": ("re", r"\blet \w+"),
    "Stmt::Expr": ("re", r"\w\(.*\);"),
    "Stmt::Return": ("re", r"\breturn\b"),
    "Stmt::Discard": ("re", r"\bdiscard\b"),
    "Stmt::Assign": ("re", r"\bp\.b = "),
    "Stmt::LetPair": ("re", r"let \(tx, rx\)"),
    "Stmt::LetFields": ("re", r"let (Pkt|Boom) \{"),
    "Stmt::Var": ("re", r"\bvar \w+"),
    "Stmt::SetVar": ("re", r"\bs = "),
    "Stmt::While": ("re", r"\bwhile\b"),
    "Stmt::Break": ("re", r"\bbreak;"),
    "Stmt::Continue": ("re", r"\bcontinue;"),
    "Pat::Wild": ("re", r"_ =>"),
    "Pat::Bind": ("re", r"\bm =>"),
    "Pat::Variant": ("re", r"\b(Ok|Err)\("),
    "Pat::Lit": ("re", r"\b0 =>"),
    "Pat::Or": ("na", "patlower.rs turns an or-pattern into flat arms before the checks and the arena rules; its bodies are the arms' own (lane 153)"),
    "Pat::Nest": ("na", "patlower.rs turns a nested pattern into nested flat matches before the checks and the arena rules (lane 153)"),
}

# Goal-list forms that the language on main does not have (checked in test_arena_fuzz.py against the parser).
NOT_ON_MAIN = {
    "closures and captures": "S12: closures are not in v1; a spawn passes captures as arguments (covered: Spawn)",
    "list and tuple construction, index reads": "no tuple, list literal or index expression in the AST",
    "loops with break values": "Stmt::Break carries no value; the loop store into an outer var is generated instead",
    "defer": "no defer in the AST of main (resources use on_unwind)",
    "trait, dyn, registry calls": "lane 035 is not on main; gen.py has no production for them until the compiler parses `trait`",
}


def ast_kinds(path=PARSER):
    """['ExprKind::Int', ...] read from the enums of parser.rs."""
    src = open(path).read()
    kinds = []
    for en in ENUMS:
        m = re.search(r"pub enum %s \{\n(.*?)\n\}" % en, src, re.S)
        if not m:
            raise SystemExit("forms: enum %s not found in parser.rs" % en)
        depth = 0
        for line in m.group(1).split("\n"):
            if depth == 0:
                v = re.match(r"    ([A-Z]\w*)", line)
                if v:
                    kinds.append("%s::%s" % (en, v.group(1)))
            depth += line.count("{") + line.count("(") - line.count("}") - line.count(")")
    return kinds


def forms_used(text, tags=()):
    out = set()
    body = "\n".join(ln for ln in text.splitlines() if not ln.startswith("//"))
    for k, (how, arg) in RULES.items():
        if how == "re" and re.search(arg, body):
            out.add(k)
        elif how == "tag" and arg in tags:
            out.add(k)
    return out


def missing_rules():
    return [k for k in ast_kinds() if k not in RULES]


def stale_rules():
    ks = set(ast_kinds())
    return [k for k in RULES if k not in ks]
