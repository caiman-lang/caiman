#!/usr/bin/env python3
"""Generates the lane 016 JSON corpus programs (std16_json_*.cm) in prototype/tests/std.
Run from this directory: python3 corpus/gen_json_tests.py. The corpus is data; the generated programs are checked in.
A valid doc starting with '=' is already canonical (js_canon must reproduce it byte for byte)."""
import os

VALID = [
 "=null", "=true", "=false", "=0", "=-0", "=7", "=-12345", "=9223372036854775807", "=-9223372036854775808",
 "=123456789012345678901234567890", "=1.5", "=-0.25", "=1e10", "=1E-5", "=2.5e+3", "=0.0",
 '=""', '="a"', '="hello world"', '="quote\\"inside"', '="back\\\\slash"', '="tab\\tnl\\n"', '"\\u0041"',
 "=[]", "=[1]", "=[1,2,3]", "=[[]]", "=[[1,[2,[3]]]]", "=[null,true,false]", '=["a","b"]', "={}",
 '={"a":1}', '={"a":1,"b":2}', '={"a":{"b":{"c":[1,2,{"d":null}]}}}', '={"":""}',
 '=[{"k":[]},{"k":[1]}]',
 "  null  ", " [ 1 , 2 ] ", "{ \"a\" : 1 }", "\t[\n1,\n2\n]\n", "[1,\n  2]", "{\"a\":\n[true]}",
 '"\\/"', '"\\b\\f"', '"\\u00e9\\u4e2d"', '"\\ud83d\\ude00"', '{"a\\nb":1}', "[0,-1,10,100]", "[1.0e0,0e0]", '{"a":"b","a":"c"}',
]
BAD = [
 "", " ", "nul", "nulll", "True", "tru", "falsey", "[1,]", "[,1]", "[1 2]", "{\"a\":1,}", "{,}", "{\"a\"}", "{\"a\":}",
 "{a:1}", "{'a':1}", "'a'", "01", "-", "+1", "1.", ".5", "1e", "1e+", "--1", "0x10", "[", "]", "{", "}",
 "[1", "{\"a\":1", "\"abc", "\"a\\qb\"", "\"\\u12G4\"", "\"\\u12\"", "\"tab\there\"", "[1]]", "{}{}", "1 2", "[1]x",
 "\"a\"\"b\"", "[\"a\" \"b\"]", "{\"a\" 1}", "{1:2}", "[nul]", "NaN", "Infinity", "[1,,2]", "\"line\nbreak\"",
]

def lit(s):
    out = []
    for ch in s:
        if ch == '\\': out.append('\\\\')
        elif ch == '"': out.append('\\"')
        elif ch == '\t': out.append('\\t')
        elif ch == '\n': out.append('\\n')
        elif ord(ch) < 32: raise SystemExit("control char in corpus: %r" % ch)
        else: out.append(ch)
    return '"' + ''.join(out) + '"'

HEAD = '''// expect: ok
import std.json;
fn t(c: Bool, id: Int) { if !c { print("FAIL", id); } }
'''

def valid_prog():
    docs = VALID
    assert len(docs) >= 50, len(docs)
    body = []
    for i, d in enumerate(docs):
        canonical = d.startswith('=')
        d = d[1:] if canonical else d
        body.append('    let d%d = bytes_from_str(%s);' % (i, lit(d)))
        body.append('    t(js_valid(d%d), %d);' % (i, i * 10 + 1))
        body.append('    var o%d = bytes_with_cap(8);' % i)
        body.append('    t(js_canon(d%d, js_skip_ws(d%d, 0), o%d), %d);' % (i, i, i, i * 10 + 2))
        body.append('    t(js_valid(o%d), %d);' % (i, i * 10 + 3))
        body.append('    var p%d = bytes_with_cap(8);' % i)
        body.append('    t(js_canon(o%d, 0, p%d) && p%d == o%d, %d);' % (i, i, i, i, i * 10 + 4))
        if canonical:
            body.append('    t(o%d == d%d, %d);' % (i, i, i * 10 + 5))
        body.append('    raw_line(o%d);' % i)
    return HEAD + 'pub fn main() {\n' + '\n'.join(body) + '\n    print("done");\n}\n'

def bad_prog():
    assert len(BAD) >= 30
    body = []
    for i, d in enumerate(BAD):
        body.append('    let d%d = bytes_from_str(%s);' % (i, lit(d)))
        body.append('    t(!js_valid(d%d), %d);' % (i, i * 10 + 1))
    return HEAD + 'pub fn main() {\n' + '\n'.join(body) + '\n    print("done");\n}\n'

MUT_DOCS = [
 '{"a":[1,2,{"b":null}],"s":"x\\ny","n":-12.5e3,"t":true}',
 '[[],{},[{"k":[1,[2]]}],"\\u00e9\\ud83d\\ude00"]',
]
def mut_prog():
    body = []
    for i, d in enumerate(MUT_DOCS):
        body.append('    let m%d = bytes_from_str(%s);' % (i, lit(d)))
        body.append('    t(js_valid(m%d), %d);' % (i, 1000 * (i + 1)))
        body.append('    ok = ok + sweep(m%d);' % i)
    # the table also calls std.data (bd_sub): imports are not transitive (lane 158)
    return HEAD.replace('import std.json;\n', 'import std.json;\nimport std.data;\n') + '''// Mutation table: every proper prefix of a container is malformed; every single-byte deletion and every
// single-byte replacement by one of a fixed set must not crash, and whatever the reader accepts must copy to a
// valid canonical form (never an interpreter/C difference: the totals are printed and compared by the harness).
fn sweep(m: borrow Bytes): Int {
    let n = bytes_len(m);
    var accepted = 0;
    var cut = 1;
    while cut < n {
        let pre = bd_sub(m, 0, cut);
        if js_valid(pre) { print("FAIL prefix", cut); }
        cut = cut + 1;
    }
    var i = 0;
    while i < n {
        var del = bytes_with_cap(n);
        bytes_push_copy(del, m, 0, i);
        bytes_push_copy(del, m, i + 1, n - i - 1);
        accepted = accepted + probe(del);
        let reps = bytes_from_str("{}[]\\",:\\\\0-e.tf u");
        var r = 0;
        while r < bytes_len(reps) {
            var rep = bytes_new(n);
            bytes_copy(rep, 0, m, 0, n);
            bytes_put_be(rep, i, 1, widen(bytes_get(reps, r)));
            accepted = accepted + probe(rep);
            r = r + 1;
        }
        i = i + 1;
    }
    print("accepted", accepted);
    accepted
}

fn probe(x: borrow Bytes): Int {
    if !js_valid(x) {
        return 0;
    }
    var o = bytes_with_cap(8);
    if js_canon(x, js_skip_ws(x, 0), o) {
        if !js_valid(o) { print("FAIL canon invalid"); }
    }
    1
}

pub fn main() {
    var ok = 0;
''' + '\n'.join(body) + '\n    print("total", ok);\n    print("done");\n}\n'

def depth_prog():
    return HEAD + '''fn nest(k: Int, open: Int, close: Int): Bytes {
    var b = bytes_with_cap(2 * k + 8);
    var i = 0;
    while i < k { bytes_push_be(b, 1, open); i = i + 1; }
    bytes_push_be(b, 1, 48);
    i = 0;
    while i < k { bytes_push_be(b, 1, close); i = i + 1; }
    b
}
pub fn main() {
    t(js_valid(nest(1, 91, 93)), 1);
    t(js_valid(nest(64, 91, 93)), 2);
    t(!js_valid(nest(65, 91, 93)), 3);
    t(!js_valid(nest(200, 91, 93)), 4);
    t(js_valid(nest(60, 91, 93)), 5);
    var o = bytes_with_cap(8);
    t(js_canon(nest(64, 91, 93), 0, o) && js_valid(o), 6);
    t(!js_canon(nest(65, 91, 93), 0, o), 7);
    print("done");
}
'''

def write(name, text):
    open(os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', name), 'w').write(text)

write('std16_json_01_ok_corpus_valid_50.cm', valid_prog())
write('std16_json_02_ok_corpus_malformed_30.cm', bad_prog())
write('std16_json_03_ok_mutation_table.cm', mut_prog())
write('std16_json_04_ok_depth_limit.cm', depth_prog())
print(len(VALID), len(BAD))
