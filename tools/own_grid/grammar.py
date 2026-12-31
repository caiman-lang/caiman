"""The ownership-shape grammar G1 as data (lane 575; design study 2026-11-20, sections 5.1 and 5.5).

No I/O and no program text is written here: gen.py reads these tables and writes the programs. A cell is
(owner, delivery, payload, bind, wrapper, consumer, context); its id is `O.deliv.pay.bind-wrap-cons-ctx`.

A released grammar never changes: a new atom, tier or seed is G2, and every G1 row must stay a G2 row.
"""
import sys
sys.dont_write_bytecode = True

GRAMMAR = "G1"
ORACLE = "O1"

# ------------------------------------------------------------------ declarations (name -> (text, deps))
DECLS = {}


def _decl(name, text, deps=()):
    DECLS[name] = (text, tuple(deps))


_decl("sz", "fn sz(b: borrow Bytes): Int { bytes_len(b) }")
_decl("peek", "fn peek(b: borrow Bytes): Int { if bytes_len(b) > 1 { bytes_len(b) + widen(bytes_get(b, 1)) } else { bytes_len(b) } }")
_decl("W", "unique type W { b: Bytes, c: Int }")
_decl("wsz", "fn wsz(w: borrow W): Int { sz(w.b) + w.c }", ["W", "sz"])
_decl("AppError", 'unique enum AppError { Bad }\nimpl Error for AppError { code: "E_APP", retryable: false, personal: false }')
_decl("chk", "fn chk(i: Int): Result[AppError, Int] { if i % 3 == 0 { Err(AppError::Bad) } else { Ok(1) } }", ["AppError"])
_decl("Doc", "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\nfn mk(n: Int): Result[AppError, Doc] { Ok(Doc { fd: n }) }", ["AppError"])
_decl("hb", "fn hb(b: borrow Bytes): borrow[b] Bytes { b }")
_decl("eat", "fn eat(b: Bytes): Int { bytes_len(b) }")
_decl("eatw", "fn eatw(w: W): Int { let W { b, c } = w; bytes_len(b) + c }", ["W"])
# owners: node N, plain record R, holder H (a record that holds a node), single-buffer record S (lane 542's R), node with a Vec V
_decl("Nn", "unique type Nn { buf: Bytes, r: Result[ConvertError, Bytes], o: Option[Bytes], w: W, k: Int, next: Option[Nn] }", ["W"])
_decl("mkN", "fn mkN(i: Int): Nn { Nn { buf: bytes_new(3), r: Ok(bytes_new(4)), o: Some(bytes_new(6)), w: W { b: bytes_new(7), c: 1 }, k: i, next: None } }", ["Nn"])
_decl("Rc", "unique type Rc { buf: Bytes, r: Result[ConvertError, Bytes], o: Option[Bytes], w: W, k: Int }", ["W"])
_decl("mkR", "fn mkR(i: Int): Rc { Rc { buf: bytes_new(3), r: Ok(bytes_new(4)), o: Some(bytes_new(6)), w: W { b: bytes_new(7), c: 1 }, k: i } }", ["Rc"])
_decl("Nd", "unique type Nd { buf: Bytes, r: Result[ConvertError, Bytes], next: Result[ConvertError, Nd] }")
_decl("Hd", "unique type Hd { k: Int, r: Result[ConvertError, Bytes], o: Option[Bytes], q: Result[ConvertError, W], a: Bytes, w: W, n: Nd }", ["W", "Nd"])
_decl("mkH", "fn mkd(i: Int): Nd { Nd { buf: bytes_new(2), r: Ok(bytes_new(3)), next: Err(ConvertError::Short) } }\nfn mkH(i: Int): Hd { Hd { k: i, r: Ok(bytes_new(4)), o: Some(bytes_new(6)), q: Ok(W { b: bytes_new(8), c: 2 }), a: bytes_new(5), w: W { b: bytes_new(7), c: 1 }, n: mkd(i) } }", ["Hd"])
_decl("Sr", "unique type Sr { buf: Bytes }")
_decl("mkS", "fn mkS(i: Int): Sr { Sr { buf: bytes_new(i % 50 + 2) } }", ["Sr"])
_decl("Nv", "unique type Nv { v: Vec[Int], k: Int, next: Option[Nv] }")
_decl("mkV", "fn mkV(i: Int): Nv { Nv { v: vec_fill(3, i), k: i, next: None } }", ["Nv"])
TYPE = {"N": "Nn", "R": "Rc", "H": "Hd", "S": "Sr", "V": "Nv"}
for _o in "NRHSV":
    # mk?E fails on even turns (the Err exit runs with temporaries live); mk?Z never fails (lane 542's mkq)
    _decl("mk%sE" % _o, "fn mk%sE(i: Int): Result[AppError, %s] { if i %% 2 == 0 { Err(AppError::Bad) } else { Ok(mk%s(i)) } }" % (_o, TYPE[_o], _o), ["mk" + _o, "AppError"])
    _decl("mk%sZ" % _o, "fn mk%sZ(i: Int): Result[AppError, %s] { if i > 100000 { Err(AppError::Bad) } else { Ok(mk%s(i)) } }" % (_o, TYPE[_o], _o), ["mk" + _o, "AppError"])

# ------------------------------------------------------------------ axes
OWNERS = ["N", "R", "H", "S", "V"]
# payload class -> field path, per owner
PATH = {
    "N": {"bytes": "buf", "rec": "w", "recb": "w.b", "opt": "o", "res": "r", "int": "k", "niche": "next", "node": ""},
    "R": {"bytes": "buf", "rec": "w", "recb": "w.b", "opt": "o", "res": "r", "int": "k"},
    "H": {"bytes": "a", "rec": "w", "recb": "w.b", "opt": "o", "res": "r", "int": "k", "nodeb": "n.buf", "resrec": "q"},
    "S": {"bytes": "buf"},
    "V": {"vec": "v", "int": "k"},
}
PTYPE = {"bytes": "Bytes", "recb": "Bytes", "nodeb": "Bytes", "rec": "W", "opt": "Option[Bytes]", "res": "Result[ConvertError, Bytes]",
         "resrec": "Result[ConvertError, W]", "int": "Int", "niche": "NodeOpt", "vec": "Vec[Int]", "node": "Nn"}
DELIVS = ["call", "tryE", "try", "blk", "if", "match", "name", "tryname", "trynameE"]
BINDS = ["d", "let1", "let2"]
# The 20 wrappers of tiers S to F (the prototype's). Never add one here: the tiers iterate over this dict.
WRAPS = {  # name -> ops (see gen.build_value)
    "none": [],
    "blk": ["BA"],
    "if": ["I:same"],
    "match": ["M:same"],
    "arena": ["A"],
    "with": ["W"],
    "blk_blk": ["BA", "BA"],
    "ilet": ["L", "BA"],
    "if_two": ["I:two", "BA"],
    "if_outer": ["I:outer", "BA"],
    "if_owned": ["I:owned", "BA"],
    "ilet_if_two": ["I:two", "L", "BA"],
    "ilet_if_outer": ["I:outer", "L", "BA"],
    "ilet_if_owned": ["I:owned", "L", "BA"],
    "ilet_match_two": ["M:two", "L", "BA"],
    "ilet_blk": ["BA", "L", "BA"],
    "ilet_cblk_if_outer": ["F", "L", "I:outer", "B", "L", "BA"],          # 542x f7b: let z = { let w = t; if c { w } else { u } }; z
    "ilet_blk_cblk_if_outer": ["F", "B", "L", "F", "L", "I:outer", "B", "L", "BA"],  # 542x f7a: let y = { t }; let z = { let w = y; if .. }; z
    "hb": ["H"],
    "blk_hb": ["H", "BA"],
}
# The four wrappers of tier T that put the `borrow[p]` call hb over the wrapped value (lane 571 D2's shape, B-1855).
WRAPS_T = {
    "hb_blk": ["BA", "H"],
    "hb_if": ["I:same", "H"],
    "hb_match": ["M:same", "H"],
    "hb_arena": ["A", "H"],
}
ALL_WRAPS = dict(WRAPS)
ALL_WRAPS.update(WRAPS_T)
HB_WRAPS = ("hb", "blk_hb") + tuple(WRAPS_T)   # the composition rule `hb` takes Bytes only

# consumer -> (payload types it takes, needs, kind); the statements are in gen.consume()
CONS = {
    "discard": ("*", [], "drop"), "stmt": ("*", [], "drop"), "print": ("Bytes", [], "len"),
    "eq_ne": ("Bytes", [], "len"), "ne_let": ("Bytes", [], "len"), "while_ne": ("Bytes", [], "len"), "eq_eq": ("Bytes", [], "read"),
    "sz": ("Bytes", ["sz"], "len"), "peek": ("Bytes", ["peek"], "read"),
    "let_sz": ("Bytes", ["sz"], "own"), "let_peek": ("Bytes", ["peek"], "own"), "let_copy2": ("Bytes", ["peek"], "own"),
    "sz_ret": ("Bytes", ["sz"], "exit"), "sz_brk": ("Bytes", ["sz"], "exit"), "sz_cont": ("Bytes", ["sz"], "exit"), "sz_try": ("Bytes", ["sz", "chk"], "exit"),
    "fld_c": ("W", [], "len"), "fld_b_sz": ("W", ["sz"], "len"), "let_fld_b": ("W", ["sz"], "own"), "wsz": ("W", ["wsz"], "read"),
    "if_fld_c": ("W", [], "len"), "let_w": ("W", ["sz"], "own"), "let_n": ("Nn", ["sz"], "own"),
    "tag": ("Option[Bytes]|Result[ConvertError, Bytes]|Result[ConvertError, W]|NodeOpt", [], "tag"),
    "eq_none": ("Option[Bytes]", [], "tag"), "let_tag": ("Option[Bytes]|Result[ConvertError, Bytes]", [], "own"),
    "vlen": ("Vec[Int]", [], "len"), "let_vlen": ("Vec[Int]", [], "own"),
    "add": ("Int", [], "scalar"),
    # moves (the checker refuses most of them for a field of a temporary)
    "mv_param": ("Bytes", ["eat"], "move"), "mv_struct": ("Bytes", ["sz"], "move"), "mv_some": ("Bytes", [], "move"), "mv_var": ("Bytes", ["sz"], "move"),
    "mv_ret": ("Bytes|W", ["sz"], "move"), "mv_match": ("Option[Bytes]|Result[ConvertError, Bytes]", ["sz"], "move"),
    "mv_destr": ("W", ["sz"], "move"), "mv_paramw": ("W", ["eatw"], "move"),
}
CTXS = ["loop", "fn", "tryfn", "flow"]

# ------------------------------------------------------------------ seeds: review program -> twin cell id (tier S)
T60 = {
    "t01": "N.call.bytes.d-blk-discard-loop", "t02": "N.call.bytes.d-blk-stmt-loop", "t03": "N.call.bytes.d-if-discard-loop",
    "t04": "N.call.bytes.d-match-discard-loop", "t05": "N.call.bytes.d-arena-discard-loop", "t06": "N.call.recb.d-blk-discard-loop",
    "t07": "N.blk.bytes.d-blk-discard-loop", "t08": "N.call.bytes.d-blk-eq_ne-loop", "t09": "N.call.bytes.d-blk-ne_let-loop",
    "t12": "N.tryE.bytes.d-blk-discard-tryfn", "t13": "V.call.vec.d-blk-discard-loop", "t14": "N.call.bytes.d-blk-while_ne-loop",
    "t15": "N.call.bytes.d-if-stmt-loop", "t16": "N.call.bytes.d-blk-discard-fn", "t18": "N.call.bytes.d-blk-discard-flow",
    "t61": "N.call.bytes.d-blk-print-loop", "t62": "N.call.rec.d-blk-fld_c-loop", "t63": "N.call.rec.d-blk-fld_b_sz-loop",
    "t66": "N.call.rec.d-if-if_fld_c-loop", "t68": "N.call.bytes.d-if-print-loop", "t69": "N.tryE.bytes.d-blk-print-tryfn",
    "t75": "N.call.rec.d-blk-wsz-loop", "t76": "N.call.opt.d-blk-eq_none-loop", "w01": "N.call.bytes.d-with-discard-tryfn",
    "w04": "N.call.bytes.d-with-eq_ne-tryfn",
}
F7 = {
    "f7a": "S.tryname.bytes.let1-ilet_blk_cblk_if_outer-let_peek-tryfn", "f7b": "S.tryname.bytes.let1-ilet_cblk_if_outer-let_peek-tryfn",
    "f7c": "S.tryname.bytes.let2-ilet_if_outer-let_peek-tryfn", "f7d": "S.tryname.bytes.let1-ilet_if_two-let_peek-tryfn",
    "f7e": "S.tryname.bytes.let1-ilet_if_outer-let_peek-tryfn", "f7f": "S.tryname.bytes.let1-ilet_if_owned-let_peek-tryfn",
}
SEED_IDS = dict(T60)
SEED_IDS.update(F7)

# ------------------------------------------------------------------ tiers S to F (blocks of a product; the order of the keys is the order of the loops)
# cons: a tuple of consumer names, a dict payload class -> tuple, "NONMOVE" (every consumer that is not a move or an exit and
# takes the payload) or "MOVE" (every move consumer that takes the payload). Tier S is the seed ids, in the order T60 then F7.
_B_BYTES = ("discard", "sz", "peek", "let_peek", "eq_eq")
_B_REC = ("discard", "fld_c", "let_fld_b", "wsz")
_B_CONS = {"bytes": _B_BYTES, "rec": _B_REC}
_DEL_NOT_CALL = tuple(DELIVS[1:])
_OTHER_PAYS = {o: tuple(p for p in PATH[o] if p not in ("bytes", "rec", "opt", "node")) for o in "NRHV"}

TIER_BLOCKS = {
    "S": [],   # the seed ids
    "A": [dict(owners="NRH", delivs=("call",), pays=("bytes", "rec", "opt"), binds=("d",),
               wraps=("none", "blk", "if", "match", "arena", "with"), ctxs=(None,), cons="NONMOVE")],
    "B": [dict(owners="NRHS", delivs=_DEL_NOT_CALL, pays=("bytes", "rec"), binds=tuple(BINDS), wraps=("none", "blk", "if"), ctxs=(None,), cons=_B_CONS),
          dict(owners="NRHS", delivs=("call",), pays=("bytes", "rec"), binds=("let1", "let2"), wraps=("none", "blk", "if"), ctxs=(None,), cons=_B_CONS)],
    "C": [dict(owners="SRN", delivs=("call", "tryname"), pays=("bytes",), binds=tuple(BINDS), wraps=tuple(WRAPS), ctxs=(None,),
               cons=("discard", "sz", "peek", "let_peek", "let_copy2")),
          dict(owners="R", delivs=("call", "tryname"), pays=("rec",), binds=tuple(BINDS), wraps=tuple(WRAPS), ctxs=(None,),
               cons=("discard", "fld_c", "let_fld_b", "wsz"))],
    "D": [dict(owners="NH", delivs=("call",), pays=("bytes", "rec"), binds=("d",), wraps=("none", "blk", "if"), ctxs=tuple(CTXS),
               cons={"bytes": ("discard", "sz", "let_sz", "sz_ret", "sz_brk", "sz_cont", "sz_try"), "rec": ("discard", "fld_c", "let_fld_b")})],
    "E": [dict(owners=o, delivs=("call",), pays=_OTHER_PAYS[o], binds=("d",), wraps=("none", "blk", "if"), ctxs=(None,), cons="NONMOVE") for o in "NRHV"],
    "F": [dict(owners="NRH", delivs=("call",), pays=("bytes", "rec", "opt", "res"), binds=("d",), wraps=("none", "blk"), ctxs=(None,), cons="MOVE")],
}
TIERS_SF = ("S", "A", "B", "C", "D", "E", "F")
TIERS_ORDER = TIERS_SF + ("T",)
# the study's counts, W55 re-ran them (tier T is not fixed by a number: it is every tuple D6 allows that S to F lack)
EXPECT_SF = {"S": 31, "A": 432, "B": 2494, "C": 1902, "D": 142, "E": 238, "F": 60}

# ------------------------------------------------------------------ tier T: the checker grid of the temporary-lifetime study (D6)
T_OWNERS = ("R", "N")
T_DELIVS = ("call", "name", "tryname")
T_BINDPAY = (("let1", "bytes"), ("let2", "bytes"), ("d", "recb"), ("d", "opt"), ("d", "res"), ("d", "bytes"), ("d", "node"))
T_WRAPS = ("blk", "if", "match", "arena", "with", "blk_blk", "ilet_blk") + tuple(WRAPS_T)
# reader -> consumer, per payload type (in this order); a `let` takes the value, a borrow argument reads it, `==` compares it,
# a tag test reads its tag, `discard V;` drops it. The context is the plain loop, or tryfn where a `?` or a `with` needs it.
T_READERS = ("let", "borrow", "eq", "tag", "discard")
T_CONS = {
    "Bytes": (("let", "let_sz"), ("borrow", "sz"), ("eq", "eq_ne"), ("discard", "discard")),
    "Option[Bytes]": (("let", "let_tag"), ("eq", "eq_none"), ("tag", "tag"), ("discard", "discard")),
    "Result[ConvertError, Bytes]": (("let", "let_tag"), ("tag", "tag"), ("discard", "discard")),
    "Nn": (("let", "let_n"), ("discard", "discard")),
}
T_CTXS = ("loop", "tryfn")
# atoms the study plans for the temporary grid that G1 does not write (forms.py lists them as gaps)
T_GAPS = {
    "owner: a `match` binder": "G2, named by the temporary grid (D6): the owner is bound by a pattern of a `match`, which changes the shape of the cell's statement",
    "wrapper: `try { }`": "G2, named by the temporary grid (D6): a `try` block is a Result, so the cell's statement and the type of its value change",
}

# ------------------------------------------------------------------ class keys (rule A3, study 5.5)
DELIV_FAMILY = {"call": "call", "tryE": "try", "try": "try", "blk": "root", "if": "root", "match": "root", "name": "name",
                "tryname": "tryname", "trynameE": "tryname"}
WRAP_FAMILY = {"none": "none", "blk": "simple", "if": "simple", "match": "simple", "arena": "simple", "with": "simple",
               "blk_blk": "nested", "ilet": "nested", "ilet_blk": "nested",
               "if_two": "mixed", "if_outer": "mixed", "if_owned": "mixed", "ilet_if_two": "mixed", "ilet_if_outer": "mixed",
               "ilet_if_owned": "mixed", "ilet_match_two": "mixed", "ilet_cblk_if_outer": "mixed", "ilet_blk_cblk_if_outer": "mixed",
               "hb": "lend", "blk_hb": "lend", "hb_blk": "lend", "hb_if": "lend", "hb_match": "lend", "hb_arena": "lend"}
