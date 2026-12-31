//! Frame liveness for state machines (lane 138, DECISIONS 103.80): which frame fields of a state machine must survive a
//! suspend, and which can be C locals of the step function.
//!
//! The analysis runs on the emitted body of one step function, the only place where the temporaries cgen makes exist.
//! A field `f->vN` or `f->tN` is *crossing* when a resume label `R<k>:` lies between its first and its last occurrence
//! in the text, with the range widened over every loop that holds an occurrence while the first one lies before the
//! loop (a loop-carried value is live over the back edge). Control flow in the emitted C is structured: every jump goes
//! forward in the text except the back edges (`goto` to a label defined earlier), and the resume entries (the switch
//! that jumps to `R<k>`). So the linear range with loop widening covers every path that reaches a use from a resume.
//!
//! Invariant of the emitter (lane 430, B-727, DECISIONS 117.430): a loop-carried temporary is written before the loop. The rule is a
//! text rule, so a temporary that the text reads before it writes it, inside a loop whose resume label lies before that first read,
//! has `first` after the label and is called a local although a suspension between its write and the next iteration's read would lose
//! it. Lane 285's direct calls (`R<k>: ; { int rt_r = X_step(f->h.child); ... }`, one label entered again and again) do not make such
//! text: the argument temporaries are written before the label and read before it, and the result is read from `f->h.child`. A generated
//! sweep of fifteen shapes (`tests/frame_live430.rs`: loop body and condition, nested arguments, the result carried to the next iteration,
//! `?`, `break`, `continue`, `match` arms, `if`, a chain of three, a callee deeper than 256, `recv` in the callee), run with every demoted
//! local poisoned at each resume under ASan and UBSan, found no case. `a_temporary_read_before_its_write_in_a_loop_is_the_limit_of_the_text_rule`
//! pins the pattern; an emitter change that produces it must make the rule conservative first.
//!
//! The address check is also a text check (B-728): an occurrence is an address when a unary `&` stands before it with only spaces and
//! opening parentheses between (`&f->t1`, `&(f->t1)`, `& f->t1`, `&((f->t1))`, `(&f->t1)`). It does not see an array member that decays
//! to a pointer (`f->t1.items` passed to a call, no ampersand). No frame temporary has an array member today (the C types of the temporaries
//! of the corpus are scalars, `rt_str`, `rt_bytes`, `rt_unit` and structs of those, checked in lane 430), and the compiler has no fixed-size
//! array type; a type with an array member must be kept in the frame by the caller of `analyze` before it is introduced.
//!
//! A call is a transient runtime helper only when its name starts with a runtime prefix and holds no `__` (`is_transient`): the C name of
//! every user function is `<module>__<name>` (`mangle_names` in `cgen.rs`), so it holds `__` and is never taken for a helper (lane 430, D1 of 430a).
//! A change to `mangle_names` that can produce a user name without `__` must change `is_transient` first.
//!
//! Fields that stay in the frame regardless: the places `fN_drop` frees, resource places the unwinder reads through a
//! slot (`rt_slot_push`), and any field whose address leaves the statement (it could be kept by the callee).

use std::collections::{BTreeMap, BTreeSet};

/// Why a field stays in the frame (the C3 report prints these).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// A resume label lies inside its live range.
    Crossing,
    /// `fN_drop` frees it, or the unwinder reads it through a registered slot.
    Drop,
    /// Its address reaches a call that is not a known transient runtime helper (kept conservatively, the C3 test fails on it).
    Escape,
}

pub struct Verdict {
    /// Fields that stay in the frame, with the reason.
    pub frame: BTreeMap<String, Why>,
    /// Fields that become C locals of the step function.
    pub locals: BTreeSet<String>,
}

/// Marks the bytes inside C string and character literals: the emitted text holds Caiman string literals inline, and a rewrite must not
/// touch their bytes (the stored length would no longer match).
fn literal_mask(body: &str) -> Vec<bool> {
    let b = body.as_bytes();
    let mut m = vec![false; b.len()];
    let mut i = 0;
    while i < b.len() {
        let q = b[i];
        if q == b'"' || q == b'\'' {
            let s = i;
            i += 1;
            while i < b.len() && b[i] != q && b[i] != b'\n' {
                if b[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            for x in m.iter_mut().take((i + 1).min(b.len())).skip(s) {
                *x = true;
            }
        }
        i += 1;
    }
    m
}

/// Byte offsets of `pat` in `body` outside literals.
fn find_all(body: &str, mask: &[bool], pat: &str) -> Vec<usize> {
    body.match_indices(pat).map(|(i, _)| i).filter(|&i| !mask[i]).collect()
}

fn is_id(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Runtime helpers that use a pointer argument only for the duration of the call (name prefixes; see `is_transient`).
const TRANSIENT: &[&str] = &[
    "memset", "memcpy", "rt_bytes_", "rt_chan_", "rt_file_", "rt_tcp_", "rt_result_copy", "rt_str_", "rt_text_", "ddrop", "rt_vec_",
];

/// Whether the call `name` is a transient runtime helper (lane 430 fix round, D1 of 430a). A prefix alone is not enough: the C name of
/// a user function starts with its module path (`rt_str_x__bump_new` for `bump` in `rt_str_x.cm`), and `mangle_names` in `cgen.rs` writes
/// every user name, long-name cut and collision hash included, as `<module>__<name>` (the `__` is a literal in all three of its
/// `format!` calls), so it always holds `__`. No name of the runtime holds `__` (checked over `runtime/*.h` and `runtime/os/*/*.h`), and
/// the generated helpers (`ddrop<N>`) hold none either. A name with `__` is therefore never a helper, whatever it starts with.
fn is_transient(name: &str) -> bool {
    !name.contains("__") && TRANSIENT.iter().any(|p| name.starts_with(p))
}

/// The name of a frame field at `i` (`f->` already matched), or None when it is not a `v`/`t` temporary.
fn field_at(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let s = i + 3;
    if s >= b.len() || !(b[s] == b'v' || b[s] == b't') {
        return None;
    }
    let mut e = s + 1;
    while e < b.len() && b[e].is_ascii_digit() {
        e += 1;
    }
    if e == s + 1 || (e < b.len() && is_id(b[e])) {
        return None;
    }
    Some((s, e))
}

/// The position of the unary `&` that takes the address of the `f->` at `at`, if there is one (B-728, lane 430). Spaces and opening
/// parentheses between the `&` and `f->` do not hide it: `&(f->t1)`, `& f->t1`, `&((f->t1))` and `(&f->t1)` all take the address. The
/// `&` is binary, and so no address, when what stands before it (spaces skipped) ends an operand: an identifier character, `]`, another
/// `&` (a logical and) or a `)` that is not the end of a cast to a pointer type. The directly adjacent `&f->` always counts (the rule
/// before lane 430), so nothing that was seen is lost. Text cannot show the array decay of `f->tN.items` (no ampersand); see the module comment.
fn address_of(b: &[u8], at: usize) -> Option<usize> {
    let mut p = at;
    while p > 0 && (b[p - 1] == b' ' || b[p - 1] == b'(') {
        p -= 1;
    }
    if p == 0 || b[p - 1] != b'&' {
        return None;
    }
    let amp = p - 1;
    if amp + 1 == at {
        return Some(amp);
    }
    let mut q = amp;
    while q > 0 && b[q - 1] == b' ' {
        q -= 1;
    }
    if q == 0 {
        return Some(amp);
    }
    match b[q - 1] {
        b'&' | b']' => None,
        c if is_id(c) => None,
        b')' => {
            // A cast `(T*) & f->t1` is an address; a parenthesised operand `(a) & f->t1` is a bitwise and.
            let mut e = q - 1;
            while e > 0 && b[e - 1] == b' ' {
                e -= 1;
            }
            if e > 0 && b[e - 1] == b'*' {
                Some(amp)
            } else {
                None
            }
        }
        _ => Some(amp),
    }
}

/// The identifier of the call whose argument list holds the byte at `pos`, if any.
fn enclosing_call<'a>(b: &'a [u8], mask: &[bool], pos: usize) -> Option<&'a str> {
    let mut depth = 0i32;
    let mut i = pos;
    while i > 0 {
        i -= 1;
        if mask[i] {
            // A parenthesis, `;` or brace inside a string or character literal is text, not structure (N4 of 430a).
            continue;
        }
        match b[i] {
            b')' => depth += 1,
            b'(' => {
                if depth == 0 {
                    let mut e = i;
                    while e > 0 && b[e - 1] == b' ' {
                        e -= 1;
                    }
                    let mut s = e;
                    while s > 0 && is_id(b[s - 1]) {
                        s -= 1;
                    }
                    if s == e {
                        // A grouping parenthesis, `&(f->t1)` or `((&f->t1))`: the call is the one that holds it.
                        continue;
                    }
                    return std::str::from_utf8(&b[s..e]).ok();
                }
                depth -= 1;
            }
            b';' | b'{' | b'}' => return None,
            _ => {}
        }
    }
    None
}

/// Splits the declared temporaries of a state machine (`decls`, names like `v12`/`t7`) into frame fields and C locals.
/// `drops` are the places `fN_drop` frees (`f->v3`, possibly with a member path).
pub fn analyze(body: &str, decls: &[String], drops: &[String]) -> Verdict {
    let b = body.as_bytes();
    let mask = literal_mask(body);
    let mut occ: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let mut why: BTreeMap<String, Why> = BTreeMap::new();
    for at in find_all(body, &mask, "f->") {
        if at > 0 && is_id(b[at - 1]) {
            continue;
        }
        let Some((s, e)) = field_at(b, at) else { continue };
        let name = &body[s..e];
        occ.entry(name).or_default().push(at);
        if let Some(amp) = address_of(b, at) {
            // `&f->tN` (any spelling): fine only as an argument of a transient runtime helper.
            let call = enclosing_call(b, &mask, amp);
            let ok = call.map_or(false, is_transient);
            let slot = call.map_or(false, |c| c == "rt_slot_push");
            if slot {
                why.insert(name.to_string(), Why::Drop);
            } else if !ok {
                why.entry(name.to_string()).or_insert(Why::Escape);
            }
        }
    }
    // Labels (a line `NAME: ;`) and gotos; a goto after its label is a back edge.
    let mut labels: BTreeMap<&str, usize> = BTreeMap::new();
    let mut resumes: Vec<usize> = Vec::new();
    let mut pos = 0;
    for line in body.split_inclusive('\n') {
        let t = line.trim_start();
        if let Some(n) = t.strip_suffix(": ;\n").or_else(|| t.strip_suffix(": ;")) {
            if !n.is_empty() && n.bytes().all(is_id) {
                labels.insert(n, pos);
                if n.len() > 1 && n.starts_with('R') && n[1..].bytes().all(|c| c.is_ascii_digit()) {
                    resumes.push(pos);
                }
            }
        }
        pos += line.len();
    }
    let mut loops: Vec<(usize, usize)> = Vec::new();
    for at in find_all(body, &mask, "goto ") {
        if at > 0 && is_id(b[at - 1]) {
            continue;
        }
        let i = at + 5;
        let mut e = i;
        while e < b.len() && is_id(b[e]) {
            e += 1;
        }
        if let Some(&l) = labels.get(&body[i..e]) {
            if l < at {
                loops.push((l, at));
            }
        }
    }
    for d in drops {
        let p = d.strip_prefix("f->").unwrap_or(d);
        let e = p.bytes().position(|c| !c.is_ascii_alphanumeric()).unwrap_or(p.len());
        if e > 1 {
            why.insert(p[..e].to_string(), Why::Drop);
        }
    }
    let mut locals = BTreeSet::new();
    let mut frame: BTreeMap<String, Why> = BTreeMap::new();
    for n in decls {
        if let Some(w) = why.get(n) {
            frame.insert(n.clone(), *w);
            continue;
        }
        let Some(o) = occ.get(n.as_str()) else {
            locals.insert(n.clone());
            continue;
        };
        let first = *o.first().unwrap();
        let mut last = *o.last().unwrap();
        loop {
            let mut grew = false;
            for &(a, z) in &loops {
                // An occurrence inside the loop while the value came from before it: live over the back edge.
                if first < a && o.iter().any(|&p| p > a && p < z) && z > last {
                    last = z;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        // A use inside a loop also keeps a value that is first set before the loop live across a resume that sits before the use.
        if resumes.iter().any(|&r| first < r && r < last) {
            frame.insert(n.clone(), Why::Crossing);
        } else {
            locals.insert(n.clone());
        }
    }
    Verdict { frame, locals }
}

/// Rewrites `f->NAME` to `NAME` for every name in `locals`.
pub fn demote(body: &str, locals: &BTreeSet<String>) -> String {
    let b = body.as_bytes();
    let mask = literal_mask(body);
    let mut out = String::with_capacity(body.len());
    let mut at_prev = 0;
    for at in find_all(body, &mask, "f->") {
        if at < at_prev || (at > 0 && is_id(b[at - 1])) {
            continue;
        }
        if let Some((s, e)) = field_at(b, at) {
            if locals.contains(&body[s..e]) {
                out.push_str(&body[at_prev..at]);
                out.push_str(&body[s..e]);
                at_prev = e;
            }
        }
    }
    out.push_str(&body[at_prev..]);
    out
}

/// L5 (lane 138): removes the `X = rt_slot_mark();` line and every `rt_slot_pop(X);` of a block that pushes no resource slot. A slot is
/// pushed only by `rt_slot_push(` in this function's text (a callee state machine pops what it pushes before it returns, and a cancelled
/// riverflow unwinds from the slot array as a whole), so a mark and a pop with no push between the mark and its last pop leave `nslots`
/// as it was. The function-level mark `f->smark` is removed the same way when the function pushes no slot at all.
pub fn drop_slot_marks(body: &str) -> String {
    let mask = literal_mask(body);
    let pushes: Vec<usize> = find_all(body, &mask, "rt_slot_push(");
    // (place, start of the line, end of the line incl. newline)
    let mut marks: Vec<(String, usize, usize)> = Vec::new();
    let mut pos = 0;
    for line in body.split_inclusive('\n') {
        if let Some(place) = line.strip_suffix(" = rt_slot_mark();\n") {
            if !place.contains(' ') && !place.is_empty() {
                marks.push((place.to_string(), pos, pos + line.len()));
            }
        }
        pos += line.len();
    }
    let mut cut: Vec<(usize, usize)> = Vec::new();
    for (place, s, e) in &marks {
        let pat = format!("rt_slot_pop({});", place);
        let pops: Vec<usize> = find_all(body, &mask, &pat);
        let last = pops.iter().copied().max().unwrap_or(*e);
        let pushed = if place == "f->smark" { !pushes.is_empty() } else { pushes.iter().any(|&p| p > *s && p < last) };
        // A pop before its mark (a loop back edge) is not a shape the emitter makes; keep the pair if it happens.
        if pushed || pops.iter().any(|&p| p < *s) {
            continue;
        }
        cut.push((*s, *e));
        for p in pops {
            let mut end = p + pat.len();
            if body.as_bytes().get(end) == Some(&b' ') {
                end += 1;
            } else if (p == 0 || body.as_bytes()[p - 1] == b'\n') && body.as_bytes().get(end) == Some(&b'\n') {
                end += 1;
            }
            cut.push((p, end));
        }
    }
    if cut.is_empty() {
        return body.to_string();
    }
    cut.sort();
    let mut out = String::with_capacity(body.len());
    let mut at = 0;
    for (s, e) in cut {
        if s >= at {
            out.push_str(&body[at..s]);
            at = e;
        }
    }
    out.push_str(&body[at..]);
    out
}

/// A name in `locals` that `body` still reads as `f->NAME` (a demotion that missed an occurrence).
pub fn leftover(body: &str, locals: &BTreeSet<String>) -> Option<String> {
    let b = body.as_bytes();
    let mask = literal_mask(body);
    for at in find_all(body, &mask, "f->") {
        if at > 0 && is_id(b[at - 1]) {
            continue;
        }
        if let Some((s, e)) = field_at(b, at) {
            if locals.contains(&body[s..e]) {
                return Some(body[s..e].to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn straight_line_temp_is_local() {
        let body = "f->t1 = f->v2 + 1;\nf->t3 = f->t1 * 2;\nf->h.state = 1; return RT_SUSP;\nR1: ;\nf->t4 = f->t3;\n";
        let v = analyze(body, &names(&["v2", "t1", "t3", "t4"]), &[]);
        assert!(v.locals.contains("t1"));
        assert_eq!(v.frame.get("t3"), Some(&Why::Crossing));
        assert!(v.locals.contains("t4"));
        // v2 has one occurrence only: the single use sits before the label.
        assert!(v.locals.contains("v2"));
    }

    #[test]
    fn loop_carried_value_crosses() {
        // x is set before the loop, read at the top of the loop, and the label sits later in the body.
        let body = "f->v1 = 0;\nW1: ;\nf->t2 = f->v1 + 1;\nf->h.state = 1; return RT_SUSP;\nR1: ;\nf->v1 = f->t2;\ngoto W1;\nE1: ;\n";
        let v = analyze(body, &names(&["v1", "t2"]), &[]);
        assert_eq!(v.frame.get("v1"), Some(&Why::Crossing));
        assert_eq!(v.frame.get("t2"), Some(&Why::Crossing));
    }

    #[test]
    fn loop_without_resume_is_local() {
        let body = "f->v1 = 0;\nW1: ;\nf->v1 = f->v1 + 1;\nif (f->v1 < 9) goto W1;\nf->h.state = 1; return RT_SUSP;\nR1: ;\nf->t2 = 1;\n";
        let v = analyze(body, &names(&["v1", "t2"]), &[]);
        assert!(v.locals.contains("v1"));
    }

    #[test]
    fn drop_and_slot_and_escape_stay() {
        let body = "rt_slot_push(&f->v1, 0);\nmy_fn(&f->t2);\nrt_bytes_clear(&f->t3);\nf->t4 = 1;\n";
        let v = analyze(body, &names(&["v1", "t2", "t3", "t4", "v5"]), &names(&["f->v5"]));
        assert_eq!(v.frame.get("v1"), Some(&Why::Drop));
        assert_eq!(v.frame.get("t2"), Some(&Why::Escape));
        assert_eq!(v.frame.get("v5"), Some(&Why::Drop));
        assert!(v.locals.contains("t3") && v.locals.contains("t4"));
    }

    #[test]
    fn slot_marks_go_when_no_slot_is_pushed_between() {
        let body = "f->smark = rt_slot_mark();\nf->v1 = rt_slot_mark();\nf->t2 = 1;\nrt_slot_pop(f->v1);\nf->ret = 2; rt_slot_pop(f->smark); return RT_RET;\n";
        assert_eq!(drop_slot_marks(body), "f->t2 = 1;\nf->ret = 2; return RT_RET;\n");
    }

    #[test]
    fn slot_marks_stay_when_a_slot_is_pushed() {
        let body = "f->smark = rt_slot_mark();\nf->v1 = rt_slot_mark();\nrt_slot_push(&f->v3, 0);\nrt_slot_pop(f->v1);\nrt_slot_pop(f->smark);\n";
        assert_eq!(drop_slot_marks(body), body);
        // The block mark is removable while the function mark is not.
        let body = "f->smark = rt_slot_mark();\nf->v1 = rt_slot_mark();\nf->t2 = 1;\nrt_slot_pop(f->v1);\nrt_slot_push(&f->v3, 0);\nrt_slot_pop(f->smark);\n";
        assert_eq!(drop_slot_marks(body), "f->smark = rt_slot_mark();\nf->t2 = 1;\nrt_slot_push(&f->v3, 0);\nrt_slot_pop(f->smark);\n");
    }

    #[test]
    fn string_literals_are_left_alone() {
        let mut l = BTreeSet::new();
        l.insert("t1".to_string());
        let body = "puts(\"f->t1 rt_slot_pop(f->smark); \\\" f->t1\"); f->t1 = 1; c = 'f'; f->t1 = 2;\n";
        assert_eq!(demote(body, &l), "puts(\"f->t1 rt_slot_pop(f->smark); \\\" f->t1\"); t1 = 1; c = 'f'; t1 = 2;\n");
        assert_eq!(leftover("x = \"f->t1\";", &l), None);
        let v = analyze("rt_print(\"&f->t4\"); f->t4 = 1;\n", &names(&["t4"]), &[]);
        assert!(v.locals.contains("t4"));
        let body = "f->smark = rt_slot_mark();\nputs(\"rt_slot_pop(f->smark); rt_slot_push(\");\nrt_slot_pop(f->smark);\n";
        assert_eq!(drop_slot_marks(body), "puts(\"rt_slot_pop(f->smark); rt_slot_push(\");\n");
    }

    #[test]
    fn leftover_finds_a_missed_occurrence() {
        let mut l = BTreeSet::new();
        l.insert("t1".to_string());
        assert_eq!(leftover("t1 = 2; f->t1 = 3;", &l), Some("t1".to_string()));
        assert_eq!(leftover("t1 = 2; f->t10 = 3;", &l), None);
    }

    #[test]
    fn demote_respects_word_boundaries() {
        let mut l = BTreeSet::new();
        l.insert("t1".to_string());
        let out = demote("f->t1 = f->t10 + xf->t1 + &f->t1; f->t1.x", &l);
        assert_eq!(out, "t1 = f->t10 + xf->t1 + &t1; t1.x");
    }

    /// B-728 (lane 430): the class of `t1` for a one-line body that holds `f->t1` in `text`.
    fn class_of(text: &str, name: &str) -> Option<Why> {
        let v = analyze(&format!("{text}\n"), &names(&[name]), &[]);
        v.frame.get(name).copied()
    }

    #[test]
    fn every_spelling_of_an_address_is_an_escape_for_an_unknown_callee() {
        for t in [
            "my_fn(&f->t1);",
            "my_fn(&(f->t1));",
            "my_fn(& f->t1);",
            "my_fn(&((f->t1)));",
            "my_fn((&f->t1));",
            "my_fn(a, & ( f->t1 ));",
            "my_fn((T*) & f->t1);",
            "p = &(f->t1);",
        ] {
            assert_eq!(class_of(t, "t1"), Some(Why::Escape), "{t}");
        }
    }

    #[test]
    fn every_spelling_of_an_address_is_fine_for_a_transient_helper() {
        for t in [
            "rt_bytes_clear(&f->t1);",
            "rt_bytes_clear(&(f->t1));",
            "rt_bytes_clear(& f->t1);",
            "rt_bytes_clear(&((f->t1)));",
            "rt_bytes_clear((&f->t1));",
            "memset(&(f->t1), 0, 8);",
        ] {
            assert_eq!(class_of(t, "t1"), None, "{t}");
        }
    }

    #[test]
    fn a_binary_and_is_not_an_address() {
        for t in ["x = a & f->t1;", "x = a && f->t1;", "x = f->t1 & 3;", "x = a[2] & (f->t1);", "x = (a) & f->t1;", "x = a & ( f->t1 );", "x = f->t1 && b;"] {
            assert_eq!(class_of(t, "t1"), None, "{t}");
        }
    }

    #[test]
    fn a_slot_push_in_any_spelling_is_a_drop_place() {
        for t in ["rt_slot_push(&(f->v1), 0);", "rt_slot_push(& f->v1, 0);", "rt_slot_push((&f->v1), 0);"] {
            assert_eq!(class_of(t, "v1"), Some(Why::Drop), "{t}");
        }
    }

    #[test]
    fn demote_keeps_the_parentheses_around_an_address() {
        let mut l = BTreeSet::new();
        l.insert("t1".to_string());
        assert_eq!(demote("my_fn(&(f->t1)); x = & f->t1;", &l), "my_fn(&(t1)); x = & t1;");
    }

    #[test]
    fn a_temporary_read_before_its_write_in_a_loop_is_the_limit_of_the_text_rule() {
        // Written before the loop (what the emitter does): crossing.
        let ok = "f->t1 = 0;\nW1: ;\nf->h.state = 1; return RT_SUSP;\nR1: ;\nf->t2 = f->t1 + 1;\nf->t1 = f->t2;\ngoto W1;\n";
        let v = analyze(ok, &names(&["t1", "t2"]), &[]);
        assert_eq!(v.frame.get("t1"), Some(&Why::Crossing));
        // The first occurrence is a read after the label and the write comes later: the text rule calls it a local. Not an emitter shape.
        let limit = "W1: ;\nf->h.state = 1; return RT_SUSP;\nR1: ;\nf->t2 = f->t1 + 1;\nf->t1 = f->t2;\ngoto W1;\n";
        let v = analyze(limit, &names(&["t1", "t2"]), &[]);
        assert!(v.locals.contains("t1"), "if this fails the rule became conservative: update the invariant in the module comment");
    }

    #[test]
    fn a_decayed_array_member_is_not_an_address_the_text_can_show() {
        // No type with an array member exists today (module comment); the text `f->t1.items` has no ampersand and is a member read.
        assert_eq!(class_of("my_fn(f->t1.items);", "t1"), None);
    }

    /// D1 of 430a (lane 430 fix round): the C name of a user function starts with its module path, so a module named like a runtime
    /// prefix gave `rt_str_x__keep_new(&f->t1)` the class of a helper. Every prefix, in the spelling `mangle_names` writes and in the long form.
    #[test]
    fn a_user_function_named_after_a_runtime_prefix_is_an_escape() {
        for p in TRANSIENT {
            let stem = if p.ends_with('_') { format!("{p}x") } else { format!("{p}_q") };
            for call in [format!("{stem}__keep_new"), format!("{stem}__keep_step"), format!("{stem}__keep__i0a1b2"), format!("{p}__keep_new")] {
                assert!(!is_transient(&call), "{call}");
                let t = format!("{call}(&f->t1);");
                assert_eq!(class_of(&t, "t1"), Some(Why::Escape), "{t}");
                let t = format!("{call}(a, &(f->t1));");
                assert_eq!(class_of(&t, "t1"), Some(Why::Escape), "{t}");
            }
            // The runtime's own spellings still match: the prefix itself, a name with a suffix, the generated `ddrop<N>`.
            for h in [p.to_string(), format!("{p}x"), format!("{p}12")] {
                assert!(is_transient(&h), "{h}");
            }
        }
    }

    /// N4 of 430a: a call name inside a string literal beside an address is text, not the call that holds it.
    #[test]
    fn a_call_name_inside_a_literal_does_not_make_a_helper() {
        for t in [
            r#"my_fn("rt_str_x(", &f->t1);"#,
            r#"my_fn("rt_str_x(", 1, &(f->t1));"#,
            r#"my_fn(rt_str_lit("a;b{c}d)("), &f->t1);"#,
            "my_fn(\"memset(\", &f->t1);",
        ] {
            assert_eq!(class_of(t, "t1"), Some(Why::Escape), "{t}");
        }
        // A real helper after a literal with parentheses is still a helper.
        assert_eq!(class_of(r#"rt_str_cmp("a(b)", &f->t1);"#, "t1"), None);
    }
}
