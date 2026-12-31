#!/usr/bin/env python3
"""Lane 156 (C3, R-OWN-12): eight compiler mutants, each dropping the implicit close of a `with` block on one exit kind
(the block's end, `return`, `?`, `break`) in one engine (the interpreter or C), and an unmutated control. Each is applied to a
copy of the crate under scratch/with_mutants/ (git-ignored; prototype/, runtime/, std/ and the two files outside the crate
that the build reads), built in release, and the R-OWN-12 tests run: `cargo test --release --test with_block` and
`cargo test --release --bins own_12`. A mutant is KILLED when at least one test fails; the control must have none.
Usage: python3 tools/with_mutants.py [name...]   (about a minute per mutant on an idle 8-core host)"""
import os, re, shutil, subprocess, sys
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(ROOT, "scratch", "with_mutants")
TGT = WORK + "/target"
MUTANTS = {
    # the control: no change, every test must pass (proves the copy builds and the tests run)
    "control": ("src/interp.rs", "fn close_hooks(prog: &Program) -> CloseHooks {", "fn close_hooks(prog: &Program) -> CloseHooks {"),
    # interpreter: the four exit kinds
    "interp_fall": ("src/interp.rs", "let r = if holds_serial(&v) { self.close_value(v) } else { Value::Ok(Box::new(Value::Unit)) };\n                    let f = top(frames);\n                    // A `return`",
                    "let r = if holds_serial(&v) && *mode != WithMode::End { self.close_value(v) } else { Value::Ok(Box::new(Value::Unit)) };\n                    let f = top(frames);\n                    // A `return`"),
    "interp_return": ("src/interp.rs", "let r = if holds_serial(&v) { self.close_value(v) } else { Value::Ok(Box::new(Value::Unit)) };\n                    let f = top(frames);\n                    // A `return`",
                      "let r = if holds_serial(&v) && *mode != WithMode::Ret { self.close_value(v) } else { Value::Ok(Box::new(Value::Unit)) };\n                    let f = top(frames);\n                    // A `return`"),
    "interp_question": ("src/interp.rs", "            if holds_serial(&v) {\n                self.close_value(v);\n            }",
                        "            if holds_serial(&v) && false {\n                self.close_value(v);\n            }"),
    "interp_break": ("src/interp.rs", "let r = if holds_serial(&v) { self.close_value(v) } else { Value::Ok(Box::new(Value::Unit)) };\n                    let f = top(frames);\n                    // A `return`",
                     "let r = if holds_serial(&v) && *mode != WithMode::Exit { self.close_value(v) } else { Value::Ok(Box::new(Value::Unit)) };\n                    let f = top(frames);\n                    // A `return`"),
    # C: the four exit kinds
    "c_fall": ("src/cgen.rs", "            let k = self.fx.withs.len() - 1;\n            self.with_close(k, None, owned.then_some((bv.as_str(), &bt)), line)?;",
               "            let k = self.fx.withs.len() - 1;\n            let _ = (k, owned);"),
    "c_return": ("src/cgen.rs", "                    for k in (0..self.fx.withs.len()).rev() {\n                        self.with_close(k, keep.as_deref(), owned.then_some((v.as_str(), &t)), *line)?;\n                    }",
                 "                    let _ = (&keep, owned);"),
    "c_question": ("src/cgen.rs", "        let (tries, top) = (self.fx.tries.len(), self.fx.withs.len());\n        self.with_drops(tries, top, line)?;",
                   "        let (tries, top) = (self.fx.tries.len(), self.fx.withs.len());\n        let _ = (tries, top);"),
    "c_break": ("src/cgen.rs", "    fn loop_with_closes(&mut self, line: usize) -> R<()> {\n",
                "    fn loop_with_closes(&mut self, line: usize) -> R<()> {\n        if line > 0 {\n            return Ok(());\n        }\n"),
}

def copy_tree(dst):
    if os.path.exists(dst):
        shutil.rmtree(dst)
    os.makedirs(dst)
    for d in ("runtime", "std"):
        shutil.copytree(os.path.join(ROOT, d), os.path.join(dst, d))
    os.makedirs(os.path.join(dst, "tools"))
    shutil.copy(os.path.join(ROOT, "tools", "default_cflags.txt"), os.path.join(dst, "tools"))
    os.makedirs(os.path.join(dst, "bench", "kernels", "k4"))
    shutil.copy(os.path.join(ROOT, "bench", "kernels", "k4", "kernel_a.cm"), os.path.join(dst, "bench", "kernels", "k4"))
    shutil.copytree(os.path.join(ROOT, "prototype"), os.path.join(dst, "prototype"), ignore=shutil.ignore_patterns("target"))

def run(name):
    path, old, new = MUTANTS[name]
    m = WORK + "/m"
    copy_tree(m)
    p = os.path.join(m, "prototype", path)
    s = open(p).read()
    assert s.count(old) == 1, (name, s.count(old))
    open(p, "w").write(s.replace(old, new))
    env = dict(os.environ, CARGO_TARGET_DIR=TGT, CARGO_BUILD_JOBS="8")
    failed = []
    for args in (["--test", "with_block"], ["--bins", "own_12"]):
        r = subprocess.run(["cargo", "test", "--release", "--color", "never"] + args, cwd=m + "/prototype", env=env, capture_output=True, text=True, timeout=1800)
        out = r.stdout + r.stderr
        if "could not compile" in out or ("error:" in out and "test result" not in out):
            return name, "BUILD FAILED", out[-2000:]
        failed += re.findall(r"^test (\S+) \.\.\. FAILED", out, re.M)
    return name, ("KILLED" if failed else "SURVIVED"), failed

if __name__ == "__main__":
    names = sys.argv[1:] or list(MUTANTS)
    for n in names:
        name, verdict, detail = run(n)
        print(name, verdict, detail if isinstance(detail, list) else detail[-600:], flush=True)
