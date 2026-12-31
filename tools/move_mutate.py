#!/usr/bin/env python3
"""Lane 038: source mutants of the move rules for `match` and `is` on a Result that holds unique payloads.

Status: current
Area: tools
Covers: unknown

Each mutant is a one-place edit of prototype/src (types.rs: the checker rules; cgen.rs: the owned Result places and the
frees; interp.rs: the unwind of a stored Result). The edit is made in a COPY of the repository under
scratch/move_mutate/repo (git-ignored), never in the working tree. A checker mutant is killed when
`cargo test --release --bin caiman-proto` fails. A runtime mutant is killed when one of the tests/programs/mv38_*.cm
programs differs between the interpreter and the C backend under ASan+UBSan (O0), or a cancel program's live blocks
differ from the no-Bytes baseline.

Usage: python3 tools/move_mutate.py [--only NAME] ; writes scratch/move_mutate/results.txt. Slow (tens of minutes on a
loaded laptop): run it with setsid nohup and read the result file.
"""
import os, shutil, subprocess, sys, tempfile, concurrent.futures as cf

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "scratch", "move_mutate")
COPY = os.path.join(WORK, "repo")

# (name, kind, file, old, new). `old` must occur exactly once in the file.
# Equivalent (not listed): removing `check_leaks` at the end of an arm, an `is` then-block, an `else` block or a `while`
# body changes nothing, because `pop_to` reports an unclosed resource (or an unconsumed Result that holds one) as E0107
# when its binding goes out of scope; the extra calls were removed in the last commit.
MUTANTS = [
    ("owning_result_false", "unit", "types.rs", "    fn owning_result(&self, t: &Ty) -> bool {\n        match self.resolve(t) {", "    fn owning_result(&self, t: &Ty) -> bool {\n        match Ty::Unit {"),
    ("name_not_moved_by_read", "unit", "types.rs", "|| self.owning_result(&ty)) {\n            self.root_check", "|| false) {\n            self.root_check"),
    ("match_scrutinee_not_moved", "unit", "types.rs", "let mv_scrut = self.owning_name(scrut);", "let mv_scrut = false;"),
    ("is_binder_does_not_move", "unit", "types.rs", "let mv_scrut = names_bound && self.owning_name(scrut);", "let mv_scrut = false;"),
    ("try_does_not_move_name", "unit", "types.rs", "let mv_inner = self.owning_name(inner);", "let mv_inner = false;"),
    ("wild_arm_may_drop_resource", "unit", "types.rs", "if !covered.contains(v) && payload.iter().any(|t| self.is_resource(t)) {", "if false && !covered.contains(v) && payload.iter().any(|t| self.is_resource(t)) {"),
    ("underscore_binder_may_drop_resource", "unit", "types.rs", "} else if self.is_resource(pt) {", "} else if false && self.is_resource(pt) {"),
    ("is_failure_may_drop_resource", "unit", "types.rs", "                    self.discard_check(&variants, &covered, line);", "                    // mutant"),
    ("nested_result_allowed", "unit", "types.rs", "if self.owning_result(&x) || self.owning_result(&e) {", "if false {"),
    ("result_temp_across_suspension_allowed", "unit", "types.rs", "if self.hold > 0 && !is_place(e) && (self.is_bytes_owned(&v.ty) || self.owning_result(&v.ty)) {", "if self.hold > 0 && !is_place(e) && self.is_bytes_owned(&v.ty) {"),
    ("stored_resource_result_not_linear", "unit", "types.rs", "        self.is_resource(t) || self.holds_resource(t)\n", "        self.is_resource(t)\n"),
    ("unique_channel_end_movable", "unit", "types.rs", "            Ty::Unique(x) => !matches!(self.resolve(&x), Ty::Receiver(_) | Ty::Sender(_) | Ty::Channel(_) | Ty::Handle(_) | Ty::Cell(_) | Ty::Borrow(_)),", "            Ty::Unique(_) => true,"),
    ("field_scrutinee_may_move", "unit", "types.rs", "if owning && s.from_field {", "if false && owning && s.from_field {"),
    ("binder_borrow_check_arm_removed", "unit", "types.rs", "                self.check_binder_borrow(&v, mark, arm.line);", "                // mutant"),
    ("binder_borrow_check_is_then_removed", "unit", "types.rs", "        self.check_binder_borrow(&tv, mark, line);", "        // mutant"),
    ("binder_borrow_check_is_else_removed", "unit", "types.rs", "                self.check_binder_borrow(&ev, mark, line);", "                // mutant"),
    ("i_try_does_not_move_name", "run", "interp.rs", "            expr_move(inner, ops, cx);\n            let unwrap", "            expr(inner, ops, cx);\n            let unwrap"),
    ("c_resource_result_matched_by_copy", "run", "cgen.rs", "Some((place, t)) if self.res_owns(&t) &&", "Some((place, t)) if self.res_mask(&t).is_some() &&"),
    # runtime mutants
    ("m_read_move_top_level_only", "run", "mir_exec.rs", "            if holds_serial(&v) && !is_borrow {\n                *slot = Value::Unit;\n            }\n            Ok(v)", "            if matches!(&v, Value::Record(_, fs) if serial_of(fs) != 0) && !is_borrow {\n                *slot = Value::Unit;\n            }\n            Ok(v)"),
    ("m_payload_keeps_scrutinee", "run", "mir_exec.rs", "                if holds_serial(&v) {\n                    f.env[*of].1 = Value::Unit;\n                }", "                if false && holds_serial(&v) {\n                    f.env[*of].1 = Value::Unit;\n                }"),
    ("m_try_reads_a_copy", "run", "mir_lower.rs", "let v = if matches!(inner.kind, ExprKind::Var(_)) { self.mv(inner) } else { self.expr(inner, false) };", "let v = self.expr(inner, false);"),
    ("m_match_reads_a_copy", "run", "mir_lower.rs", "Operand::Copy(l) if binds && matches!(scrut.kind, ExprKind::Var(_)) && self.class(l).owned() => Operand::Move(l),", "Operand::Copy(l) if false && binds && matches!(scrut.kind, ExprKind::Var(_)) && self.class(l).owned() => Operand::Move(l),"),
    ("c_release_of_result_places_removed", "run", "cgen.rs", "    if let Some(rest) = entry.strip_prefix(\"res:\") {", "    if let Some(rest) = entry.strip_prefix(\"res:\").filter(|_| false) {"),
    ("c_move_does_not_clear_result", "run", "cgen.rs", "                    if !self.fx.borrowed.contains(&place) {\n                        let c = self.clear_res(&place, &m);\n                        self.emit(c);\n                    }", "                    if false {\n                        let c = self.clear_res(&place, &m);\n                        self.emit(c);\n                    }"),
    ("c_let_does_not_own_result", "run", "cgen.rs", "                } else if let Some(m) = self.res_mask(&t) {\n                    self.own_res(&place, &m);", "                } else if let Some(m) = self.res_mask(&t).filter(|_| false) {\n                    self.own_res(&place, &m);"),
    ("c_param_does_not_own_result", "run", "cgen.rs", "            if p.ty.name != \"borrow\" && p.ty.name != \"var\" {\n                if let Some(m) = self.res_mask(t) {", "            if p.ty.name != \"borrow\" && p.ty.name != \"var\" {\n                if let Some(m) = self.res_mask(t).filter(|_| false) {"),
    ("c_temp_scrutinee_not_owned", "run", "cgen.rs", "        if tmp_scrut {\n            if let Some(m) = &mask {", "        if tmp_scrut && false {\n            if let Some(m) = &mask {"),
    ("c_scrutinee_always_copied", "run", "cgen.rs", "Some((place, t)) if self.res_owns(&t) && !self.fx.borrowed.contains(&place) => Some((place, t)),", "Some((place, t)) if false && self.res_owns(&t) && !self.fx.borrowed.contains(&place) => Some((place, t)),"),
    ("c_dropped_temporary_not_freed", "run", "cgen.rs", "                if !matches!(e.kind, ExprKind::Var(_)) && is_temp_name(&p) {\n                    if let Some(m) = self.res_mask(&t) {", "                if !matches!(e.kind, ExprKind::Var(_)) && is_temp_name(&p) {\n                    if let Some(m) = self.res_mask(&t).filter(|_| false) {"),
    ("c_borrowed_temp_not_freed", "run", "cgen.rs", "                            } else if matches!(a.kind, ExprKind::Call { .. }) && is_temp_name(&p) {\n                                if let Some(m) = self.res_mask(&t) {", "                            } else if matches!(a.kind, ExprKind::Call { .. }) && is_temp_name(&p) {\n                                if let Some(m) = self.res_mask(&t).filter(|_| false) {"),
    ("c_result_resource_not_registered", "run", "cgen.rs", "        if let Ty::Res(e, x) = self.shallow(t) {\n            for (tag, part, field) in [(0, *x, \"ok\"), (1, *e, \"err\")] {\n                if let Some(n) = self.resource_of(&part) {", "        if let Ty::Res(e, x) = self.shallow(t).clone().clone() {\n            for (tag, part, field) in [(0, *x, \"ok\"), (1, *e, \"err\")] {\n                if let Some(n) = self.resource_of(&part).filter(|_| false) {"),
    ("c_moved_result_stays_registered", "run", "cgen.rs", "                if !self.fx.borrowed.contains(&place) {\n                    let c = self.unregister_res(&place, &ty);", "                if false {\n                    let c = self.unregister_res(&place, &ty);"),
    ("c_binder_does_not_deactivate_source", "run", "cgen.rs", "                        if self.resource_of(&pty).is_some() {\n                            self.emit(format!(\"{}.f_rt_serial = 0;\", src));", "                        if false && self.resource_of(&pty).is_some() {\n                            self.emit(format!(\"{}.f_rt_serial = 0;\", src));"),
    ("c_arm_binder_not_registered", "run", "cgen.rs", "                        self.bind_resource(&place, &pty);\n                        if self.resource_of(&pty).is_some() {", "                        if self.resource_of(&pty).is_some() {"),
    ("c_bytes_payload_not_cleared", "run", "cgen.rs", "                            self.emit(format!(\"{}.p = NULL;\", src));\n                            self.own_place(&place);", "                            self.own_place(&place);"),
    ("i_unwind_scans_top_level_only", "run", "interp.rs", "                records_in(top, &mut found);", "                if let Value::Record(..) = top { found.push(top); }"),
    ("i_move_keeps_stored_result", "run", "interp.rs", "                            if holds_serial(&v) && !is_borrow {", "                            if matches!(&v, Value::Record(_, fs) if serial_of(fs) != 0) && !is_borrow {"),
    ("i_arm_keeps_scrutinee_copy", "run", "interp.rs", "                    if moved_out {\n                        for n in", "                    if moved_out && false {\n                        for n in"),
]


def sh(cmd, cwd, env=None, timeout=3000):
    e = dict(os.environ)
    if env:
        e.update(env)
    return subprocess.run(cmd, cwd=cwd, env=e, capture_output=True, text=True, timeout=timeout)


def prepare():
    if os.path.isdir(COPY):
        shutil.rmtree(COPY)
    os.makedirs(WORK, exist_ok=True)
    ign = shutil.ignore_patterns("target", ".git", "scratch")
    # shutil.copy (not copy2): fresh mtimes, so cargo rebuilds a target left by an earlier run's last mutant
    shutil.copytree(REPO, COPY, ignore=ign, copy_function=shutil.copy)


EXPECTED_LIVE = {}


def live(bin_path, src, d):
    """Live blocks at exit of the C program for `src` (CAIMAN_STATS), compiled -O2 in the directory d."""
    c = os.path.join(d, "g.c")
    subprocess.run([bin_path, "--emit-c", src, "-o", c], capture_output=True, text=True)
    exe = os.path.join(d, "g.bin")
    subprocess.run(["gcc", "-O2", "-o", exe, c, "-lm"], capture_output=True)
    y = subprocess.run([exe], capture_output=True, text=True, env=dict(os.environ, CAIMAN_STATS="1"))
    for w in y.stderr.split():
        if w.startswith("live="):
            return int(w[5:])
    return -1


def runtime_check(bin_path, repo, record=False):
    """True when every mv38 program agrees between the interpreter and the C backend and the cancel programs do not grow."""
    progs = sorted(f for f in os.listdir(os.path.join(repo, "prototype/tests/programs")) if f.startswith("mv38_") and f.endswith(".cm"))
    out = os.path.join(WORK, "rt")
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(out)
    def one(f):
        src = os.path.join(repo, "prototype/tests/programs", f)
        n = f[:-3]
        d = os.path.join(out, n)
        os.makedirs(d)
        i = subprocess.run([bin_path, src], cwd=d, capture_output=True, text=True, timeout=300)
        m = subprocess.run([bin_path, "--run-mir", src], cwd=d, capture_output=True, text=True, timeout=300)
        if m.stdout != i.stdout:
            return f + ": MIR executor output differs from the AST interpreter"
        c = os.path.join(d, n + ".c")
        e = subprocess.run([bin_path, "--emit-c", src, "-o", c], cwd=d, capture_output=True, text=True, timeout=300)
        if e.returncode != 0:
            return f + ": emit-c failed"
        exe = os.path.join(d, n + ".bin")
        g = subprocess.run(["gcc", "-O0", "-DRT_FRAME_POISON", "-fsanitize=undefined,address", "-Wall", "-Werror", "-o", exe, c, "-lm"], capture_output=True, text=True, timeout=600)
        if g.returncode != 0:
            return f + ": gcc failed"
        r = subprocess.run([exe], cwd=d, capture_output=True, text=True, timeout=300, env=dict(os.environ, ASAN_OPTIONS="detect_leaks=1"))
        if r.stdout != i.stdout:
            return f + ": stdout differs"
        if r.returncode != i.returncode:
            return f + ": exit status differs"
        if "ERROR: " in r.stderr or "runtime error" in r.stderr:
            return f + ": sanitizer report"
        if "cancel" in f:
            # growth view at the default n=200: live blocks equal those of the unmutated compiler (EXPECTED_LIVE)
            if "let n = 200;" in open(src).read():
                a = live(bin_path, src, d)
                want = EXPECTED_LIVE.get(f)
                if want is not None and a != want:
                    return f + ": live %d vs %d" % (a, want)
        elif "let n = 200;" in open(src).read() and "spawn" not in open(src).read():
            # a loop with no riverflows: the live blocks at exit must not depend on the count (no leak per iteration)
            big = os.path.join(d, "big.cm")
            open(big, "w").write(open(src).read().replace("let n = 200;", "let n = 2000;"))
            a = live(bin_path, src, d)
            b = live(bin_path, big, d)
            if a != b:
                return f + ": live blocks grow with the loop count (%d at 200, %d at 2000)" % (a, b)
        return None
    with cf.ThreadPoolExecutor(max_workers=4) as ex:
        for res in ex.map(one, progs):
            if res:
                return res
    return None


def main():
    only = None
    if "--only" in sys.argv:
        only = sys.argv[sys.argv.index("--only") + 1]
    prepare()
    proto = os.path.join(COPY, "prototype")
    env = {"CARGO_TARGET_DIR": os.path.join(WORK, "target")}
    results = []
    # The unmutated compiler first: it must pass, and it fixes the expected live blocks of the cancel programs.
    r = sh(["cargo", "build", "--release", "-q"], proto, env)
    if r.returncode != 0:
        sys.exit("the unmutated copy does not build: " + r.stderr[-400:])
    clean = os.path.join(WORK, "target", "release", "caiman-proto")
    for f in sorted(os.listdir(os.path.join(COPY, "prototype/tests/programs"))):
        if f.startswith("mv38_") and "let n = 200;" in open(os.path.join(COPY, "prototype/tests/programs", f)).read():
            d = os.path.join(WORK, "base_" + f[:-3])
            os.makedirs(d, exist_ok=True)
            EXPECTED_LIVE[f] = live(clean, os.path.join(COPY, "prototype/tests/programs", f), d)
    why = runtime_check(clean, COPY)
    if why:
        sys.exit("the unmutated copy fails its own runtime check: " + why)
    print("expected live blocks:", EXPECTED_LIVE, flush=True)
    for name, kind, fname, old, new in MUTANTS:
        if only and name != only:
            continue
        if "--kind" in sys.argv and kind != sys.argv[sys.argv.index("--kind") + 1]:
            continue
        path = os.path.join(proto, "src", fname)
        orig = open(os.path.join(REPO, "prototype", "src", fname)).read()
        if orig.count(old) != 1:
            results.append((name, "BAD MUTANT (pattern found %d times)" % orig.count(old)))
            print(results[-1], flush=True)
            continue
        open(path, "w").write(orig.replace(old, new))
        try:
            if kind == "unit":
                r = sh(["cargo", "test", "--release", "--bin", "caiman-proto", "-q"], proto, env)
                if "error[E" in r.stderr or "could not compile" in r.stderr:
                    results.append((name, "does not compile"))
                else:
                    results.append((name, "killed" if r.returncode != 0 else "SURVIVED"))
            else:
                r = sh(["cargo", "build", "--release", "-q"], proto, env)
                if r.returncode != 0:
                    results.append((name, "does not compile"))
                else:
                    why = runtime_check(os.path.join(WORK, "target", "release", "caiman-proto"), COPY)
                    results.append((name, "killed (%s)" % why if why else "SURVIVED"))
        finally:
            open(path, "w").write(orig)
        print(results[-1], flush=True)
    os.makedirs(WORK, exist_ok=True)
    with open(os.path.join(WORK, "results.txt"), "w") as f:
        for n, s in results:
            f.write("%s\t%s\n" % (n, s))
        k = sum(1 for _, s in results if s.startswith("killed"))
        f.write("killed %d of %d\n" % (k, len(results)))
    print("done")


if __name__ == "__main__":
    main()
