#!/usr/bin/env python3
"""Compile every code snippet the documentation portal ships, and compare each one with its declared outcome.

Usage:
  python3 tools/check_website_snippets.py                 check the repository at the git top level
  python3 tools/check_website_snippets.py --root DIR      check another tree
  python3 tools/check_website_snippets.py --bin PATH      name the compiler (default: see below)
  python3 tools/check_website_snippets.py --list          print the snippets and their expectations, check nothing
  python3 tools/check_website_snippets.py --self-test     seeded fixtures with a fake compiler; asserts the verdicts

Exit: 0 every snippet matched its expectation, 1 a snippet failed (or there was nothing to check),
      2 usage error or no compiler binary.

THE COMPILER
  $CAIMAN_PROTO, else <root>/prototype/target/release/caiman-proto, else <root>/prototype/target/debug/caiman-proto.
  With none of them the tool exits 2 with a message; it never passes silently.
  Every snippet is compiled with `caiman-proto check`, from the repository root, with CAIMAN_STD_ROOT set to
  <root>/std when that directory exists. The front end is what is verified: a program that only fails while it
  runs is not this tool's business (tools/check_recipes.py runs those on both engines).

WHAT IS CHECKED (three sources, all of them; nothing is skipped)
  1. Snippets inside the portal: every *.json file under website/, except website/node_modules,
     website/dist and website/.astro. A snippet is any JSON object with a string "source"; it MUST also
     carry an "expect" value, and an object with "source" and no "expect" fails the run.
     The convention for "expect" is exactly one of:
        "ok"                              the front end accepts the program (exit status 0)
        "error:<CODE>"                    the front end rejects it and stderr holds `error[<CODE>]:`
                                          (<CODE> is a letter and four digits, for example E1401)
        {"ok": true}                      same as "ok"
        {"ok": false, "error_code": "E0406"}   same as "error:E0406"
        {"timeout": true}                 an unbounded program: the front end must still accept it
                                          (the page's wall-clock run budget is what stops it; the module has no
                                          step counter)
     Anything else is a failure of the convention, not a pass.
  2. The recipe programs the portal renders. For every docs/recipes/NNN-slug.md:
       - the entry named by the `Source:` marker (or by `Run:`) must pass the front end;
       - the file named by `Wrong:` must fail with the code stored in its `.wrong.expected_err`, and when the
         recipe's `Mode:` is `test` the wrong attempt is a runtime failure instead, so the front end must
         accept it (tools/check_recipes.py verifies those on both engines).
     These files are checked where they live, never copied: a package recipe needs its siblings.
  3. The tour programs the portal renders. For every `Program: `path`` marker in docs/TOUR.md whose section
     names a `docs/tour_expected/NN.out` file: when that stored output holds `error[<CODE>]:` the program
     must fail with that code, otherwise it must pass.

WHY THE EXPECTATION IS DECLARED AND NOT GUESSED
  A documentation site that only proves "it compiles" cannot show a program the compiler rejects. The declared
  expectation lets a page ship a failing example (the wrong attempt of a recipe, a diagnostic page) and still
  have CI prove that the compiler rejects it with the code the page names.
"""
import argparse
import json
import os
import re
import subprocess
import sys
import tempfile

CODE_RE = re.compile(r"^[A-Z][0-9]{4}$")
SKIP_DIRS = {"node_modules", "dist", ".astro"}
TIMEOUT_SECONDS = 180


def git_root():
    try:
        out = subprocess.run(["git", "rev-parse", "--show-toplevel"], check=True, capture_output=True, text=True)
        return out.stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return os.getcwd()


def find_binary(root, explicit):
    if explicit:
        return explicit if os.path.isfile(explicit) and os.access(explicit, os.X_OK) else None
    env = os.environ.get("CAIMAN_PROTO", "")
    if env:
        return env if os.path.isfile(env) and os.access(env, os.X_OK) else None
    found = []
    for candidate in ("prototype/target/release/caiman-proto", "prototype/target/debug/caiman-proto"):
        full = os.path.join(root, candidate)
        if os.path.isfile(full) and os.access(full, os.X_OK):
            found.append((os.path.getmtime(full), full))
    if not found:
        return None
    found.sort(key=lambda pair: pair[0], reverse=True)
    return found[0][1]


def normalise_expect(value):
    """Return ('ok', None), ('error', CODE) or None when the value is not one of the documented forms."""
    if isinstance(value, str):
        if value == "ok":
            return ("ok", None)
        if value.startswith("error:"):
            code = value.split(":", 1)[1].strip()
            return ("error", code) if CODE_RE.match(code) else None
        return None
    if isinstance(value, dict):
        if value.get("timeout") is True or value.get("ok") is True:
            return ("ok", None)
        if value.get("ok") is False:
            code = value.get("error_code")
            if isinstance(code, str) and CODE_RE.match(code):
                return ("error", code)
            return None
    return None


def walk_objects(value, where):
    """Yield (json path, object) for every dict inside a parsed JSON document."""
    if isinstance(value, dict):
        yield where, value
        for key in sorted(value.keys()):
            yield from walk_objects(value[key], where + "/" + str(key))
    elif isinstance(value, list):
        for index, item in enumerate(value):
            yield from walk_objects(item, where + "/%d" % index)


def collect_website(root):
    """Snippets declared in JSON files under website/."""
    website = os.path.join(root, "website")
    snippets = []
    problems = []
    if not os.path.isdir(website):
        return snippets, problems
    for dirpath, dirnames, filenames in os.walk(website):
        dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
        for name in sorted(filenames):
            if not name.endswith(".json"):
                continue
            full = os.path.join(dirpath, name)
            rel = os.path.relpath(full, root).replace(os.sep, "/")
            try:
                with open(full, encoding="utf-8") as handle:
                    data = json.load(handle)
            except (OSError, ValueError) as err:
                problems.append("%s: cannot read the JSON (%s)" % (rel, err))
                continue
            for where, obj in walk_objects(data, ""):
                source = obj.get("source")
                if not isinstance(source, str):
                    continue
                identifier = obj.get("id")
                label = "%s%s" % (rel, where)
                if isinstance(identifier, str) and identifier:
                    label = "%s (%s)" % (label, identifier)
                if "expect" not in obj:
                    problems.append("%s: a snippet has no \"expect\" value" % label)
                    continue
                expectation = normalise_expect(obj["expect"])
                if expectation is None:
                    problems.append("%s: \"expect\" is not one of the documented forms: %r" % (label, obj["expect"]))
                    continue
                snippets.append({
                    "id": label,
                    "kind": "temp",
                    "source": source,
                    "expect": expectation,
                    "origin": rel,
                })
    return snippets, problems


def read_text(path):
    with open(path, encoding="utf-8") as handle:
        return handle.read()


def first_code(text):
    match = re.search(r"error\[([A-Z][0-9]{4})\]:", text or "")
    return match.group(1) if match else None


def collect_recipes(root):
    """The programs of docs/recipes/*.md, checked where they live."""
    snippets = []
    problems = []
    directory = os.path.join(root, "docs", "recipes")
    if not os.path.isdir(directory):
        return snippets, problems
    for name in sorted(os.listdir(directory)):
        if not re.match(r"^\d{3}-[a-z0-9-]+\.md$", name):
            continue
        rel = "docs/recipes/" + name
        try:
            text = read_text(os.path.join(root, rel))
        except OSError as err:
            problems.append("%s: cannot read (%s)" % (rel, err))
            continue
        headers = dict(re.findall(r"^([A-Z][A-Za-z ]*):[ \t]*(.*)$", text, re.M))
        source_match = re.search(r"^Source:[ \t]*`([^`]+)`", text, re.M)
        source = source_match.group(1) if source_match else headers.get("Run", "").strip()
        wrong = headers.get("Wrong", "").strip()
        mode = headers.get("Mode", "run").strip()
        if not source:
            problems.append("%s: no `Source:` marker and no `Run:` header" % rel)
        elif not os.path.isfile(os.path.join(root, source)):
            problems.append("%s: the program %s does not exist" % (rel, source))
        else:
            snippets.append({
                "id": "%s program (%s)" % (name[:-3], source),
                "kind": "repo",
                "path": source,
                "expect": ("ok", None),
                "origin": rel,
            })
        if not wrong:
            problems.append("%s: no `Wrong:` header" % rel)
        elif not os.path.isfile(os.path.join(root, wrong)):
            problems.append("%s: the wrong attempt %s does not exist" % (rel, wrong))
        else:
            stored = re.sub(r"\.wrong\.cm$", ".wrong.expected_err", wrong)
            code = None
            if os.path.isfile(os.path.join(root, stored)):
                code = first_code(read_text(os.path.join(root, stored)))
            else:
                problems.append("%s: the stored message %s does not exist" % (rel, stored))
            if mode == "test" or code is None:
                expectation = ("ok", None)
                note = "mode test: the wrong attempt fails while it runs" if mode == "test" else \
                    "the stored message holds no front-end error code"
            else:
                expectation = ("error", code)
                note = None
            entry = {
                "id": "%s wrong attempt (%s)" % (name[:-3], wrong),
                "kind": "repo",
                "path": wrong,
                "expect": expectation,
                "origin": rel,
            }
            if note:
                entry["note"] = note
            snippets.append(entry)
    return snippets, problems


def collect_tour(root):
    """The programs of docs/TOUR.md, with the expectation the tour's own recorded output implies."""
    snippets = []
    problems = []
    rel = "docs/TOUR.md"
    full = os.path.join(root, rel)
    if not os.path.isfile(full):
        return snippets, problems
    try:
        text = read_text(full)
    except OSError as err:
        problems.append("%s: cannot read (%s)" % (rel, err))
        return snippets, problems
    for section in re.split(r"^## ", text, flags=re.M)[1:]:
        program = re.search(r"^Program:[ \t]*`([^`]+)`", section, re.M)
        expected = re.search(r"docs/tour_expected/(\d\d)\.out", section)
        if not program:
            continue
        path = program.group(1)
        if not expected:
            problems.append("%s: the section of %s names no docs/tour_expected/NN.out" % (rel, path))
            continue
        if not os.path.isfile(os.path.join(root, path)):
            problems.append("%s: the program %s does not exist" % (rel, path))
            continue
        stored_rel = "docs/tour_expected/%s.out" % expected.group(1)
        code = None
        if os.path.isfile(os.path.join(root, stored_rel)):
            code = first_code(read_text(os.path.join(root, stored_rel)))
        else:
            problems.append("%s: the recorded output %s does not exist" % (rel, stored_rel))
        snippets.append({
            "id": "tour program %s (%s)" % (expected.group(1), path),
            "kind": "repo",
            "path": path,
            "expect": ("error", code) if code else ("ok", None),
            "origin": rel,
        })
    return snippets, problems


def run_check(binary, root, path):
    env = dict(os.environ)
    std = os.path.join(root, "std")
    if os.path.isdir(std):
        env["CAIMAN_STD_ROOT"] = std
    try:
        proc = subprocess.run(
            [binary, "check", path],
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
            timeout=TIMEOUT_SECONDS,
        )
    except subprocess.TimeoutExpired:
        return None, "", "the compiler did not finish within %d seconds" % TIMEOUT_SECONDS
    except OSError as err:
        return None, "", "cannot run the compiler: %s" % err
    return proc.returncode, proc.stdout, proc.stderr


def check_snippet(binary, root, snippet, tmpdir):
    if snippet["kind"] == "temp":
        path = os.path.join(tmpdir, "snippet.cm")
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(snippet["source"])
    else:
        path = snippet["path"]
    status, _out, err = run_check(binary, root, path)
    want, code = snippet["expect"]
    if status is None:
        return False, err
    if want == "ok":
        if status == 0:
            return True, None
        first = (err.strip().splitlines() or ["no message"])[0]
        return False, "expected the front end to accept it, exit status %s: %s" % (status, first)
    if status == 0:
        return False, "expected error[%s], the front end accepted the program" % code
    if ("error[%s]:" % code) not in err:
        found = ", ".join(sorted(set(re.findall(r"error\[([A-Z][0-9]{4})\]:", err)))) or "none"
        return False, "expected error[%s], the compiler reported %s" % (code, found)
    return True, None


def collect(root):
    snippets = []
    problems = []
    for collector in (collect_website, collect_recipes, collect_tour):
        found, issues = collector(root)
        snippets.extend(found)
        problems.extend(issues)
    return snippets, problems


def main(argv=None):
    convention = ""
    if __doc__ and "THE COMPILER" in __doc__:
        convention = "THE COMPILER" + __doc__.split("THE COMPILER", 1)[1]
    parser = argparse.ArgumentParser(
        prog="check_website_snippets.py",
        description="Compile every snippet the documentation portal ships and compare it with its declared outcome.",
        epilog=convention or None,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--root", metavar="DIR", default=None, help="repository root (default: the git top level)")
    parser.add_argument("--bin", metavar="PATH", default=None, help="the compiler binary to use")
    parser.add_argument("--min-snippets", metavar="N", type=int, default=1, help="minimum snippet count required to pass")
    parser.add_argument("--list", action="store_true", help="print the snippets and their expectations, check nothing")
    parser.add_argument("--self-test", action="store_true", help="run the seeded fixtures with a fake compiler")
    args = parser.parse_args(argv)

    if args.self_test:
        return self_test()

    root = os.path.abspath(args.root or git_root())
    snippets, problems = collect(root)
    if args.list:
        for snippet in snippets:
            want, code = snippet["expect"]
            print("%-9s %s" % ("ok" if want == "ok" else "error:%s" % code, snippet["id"]))
        for problem in problems:
            print("PROBLEM  %s" % problem)
        print("SNIPPETS: %d listed, %d convention problem(s)" % (len(snippets), len(problems)))
        return 1 if problems else 0

    binary = find_binary(root, args.bin)
    if not binary:
        print(
            "check_website_snippets: no compiler binary found. Build it "
            "(cargo build --manifest-path prototype/Cargo.toml --bin caiman-proto), or set CAIMAN_PROTO, or pass --bin.",
            file=sys.stderr,
        )
        return 2
    print("check_website_snippets: binary=%s root=%s" % (os.path.relpath(binary, root), root))

    failures = list(problems)
    for problem in problems:
        print("FAIL  %s" % problem)

    with tempfile.TemporaryDirectory(prefix="website_snippets_") as tmpdir:
        for snippet in snippets:
            ok, message = check_snippet(binary, root, snippet, tmpdir)
            want, code = snippet["expect"]
            label = "ok" if want == "ok" else "error:%s" % code
            note = " (%s)" % snippet["note"] if snippet.get("note") else ""
            if ok:
                print("ok    %-11s %s%s" % (label, snippet["id"], note))
            else:
                print("FAIL  %-11s %s: %s" % (label, snippet["id"], message))
                failures.append(snippet["id"])

    if not snippets and not problems:
        print("FAIL  no snippet was found, so nothing was verified")
        failures.append("no snippet")
    elif len(snippets) < args.min_snippets:
        print("FAIL  checked %d snippet(s), below --min-snippets %d" % (len(snippets), args.min_snippets))
        failures.append("below --min-snippets")
    print("SNIPPETS: %d checked, %d failed" % (len(snippets), len(failures)))
    if failures:
        print("SNIPPETS: FAIL")
        return 1
    print("SNIPPETS: PASS")
    return 0


# ---------------------------------------------------------------- self-test
FAKE_COMPILER = """#!/usr/bin/env python3
import sys
path = sys.argv[-1]
text = open(path, encoding='utf-8').read()
if 'SEED_BAD' in text:
    sys.stderr.write('error[E1234]: seeded failure at line 1\\n')
    sys.exit(1)
sys.exit(0)
"""


def self_test():
    failures = []

    def expect(label, condition, detail=""):
        if not condition:
            failures.append("%s %s" % (label, detail))

    def write(root, rel, text):
        path = os.path.join(root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(text)

    def build(root):
        write(root, "tools/fake-compiler.py", FAKE_COMPILER)
        os.chmod(os.path.join(root, "tools", "fake-compiler.py"), 0o755)
        write(root, "std/placeholder.cm", "// the tool sets CAIMAN_STD_ROOT to this directory\n")
        write(root, "website/src/data/snippets.json", json.dumps({
            "version": 1,
            "snippets": [
                {"id": "good", "source": "fn main() {}\n", "expect": "ok"},
                {"id": "bad", "source": "// SEED_BAD\nfn main() {}\n", "expect": "error:E1234"},
                {"id": "object-ok", "source": "fn main() {}\n", "expect": {"ok": True}},
                {"id": "timeout", "source": "fn main() {}\n", "expect": {"timeout": True}},
            ],
        }, indent=2))
        write(root, "website/playground-wasm/src/presets.json", json.dumps({
            "version": 1,
            "presets": [
                {"id": "p1", "title": "preset", "source": "// SEED_BAD\nfn main() {}\n",
                 "expect": {"ok": False, "error_code": "E1234"}},
            ],
        }, indent=2))
        write(root, "docs/recipes/001-demo.md", (
            "# Demo\n\nStatus: current\nArea: recipes\nCovers: examples/recipes\n\n"
            "Tags: demo\nGoal: demo\nWrong: examples/recipes/001-demo.wrong.cm\n\n"
            "## Program\n\nSource: `examples/recipes/001-demo.cm`\n```\nfn main() {}\n```\n\n"
            "## Wrong attempt\n\nWrong source: `examples/recipes/001-demo.wrong.cm`\n```\n// SEED_BAD\n```\n"
        ))
        write(root, "examples/recipes/001-demo.cm", "fn main() {}\n")
        write(root, "examples/recipes/001-demo.wrong.cm", "// SEED_BAD\nfn main() {}\n")
        write(root, "examples/recipes/001-demo.wrong.expected_err", "error[E1234]: seeded failure at line 1\n")
        write(root, "docs/recipes/002-testmode.md", (
            "# Test mode\n\nStatus: current\nArea: recipes\nCovers: examples/recipes\n\n"
            "Tags: demo\nGoal: demo\nMode: test\nWrong: examples/recipes/002-testmode.wrong.cm\n\n"
            "## Program\n\nSource: `examples/recipes/002-testmode.cm`\n```\nfn main() {}\n```\n"
        ))
        write(root, "examples/recipes/002-testmode.cm", "fn main() {}\n")
        write(root, "examples/recipes/002-testmode.wrong.cm", "fn main() {}\n")
        write(root, "examples/recipes/002-testmode.wrong.expected_err", "FAIL demo:1  check\n")
        write(root, "docs/TOUR.md", (
            "# Tour\n\n## 1. First\n\nProgram: `prototype/tests/programs/ok.cm`.\n\n"
            "Command and recorded output (`docs/tour_expected/01.out`):\n```\n$ run\nok\n```\n\n"
            "## 2. Second\n\nProgram: `prototype/examples/bad.cm`.\n\n"
            "Command and recorded output (`docs/tour_expected/02.out`):\n```\n$ run\nerror[E1234]: seeded\n```\n"
        ))
        write(root, "prototype/tests/programs/ok.cm", "fn main() {}\n")
        write(root, "prototype/examples/bad.cm", "// SEED_BAD\nfn main() {}\n")
        write(root, "docs/tour_expected/01.out", "ok\n")
        write(root, "docs/tour_expected/02.out", "error[E1234]: seeded failure at line 1\n")

    def run(root, extra=None):
        argv = ["--root", root, "--bin", os.path.join(root, "tools", "fake-compiler.py")]
        if extra:
            argv.extend(extra)
        return main(argv)

    with tempfile.TemporaryDirectory(prefix="website_snippets_selftest_") as tmp:
        good = os.path.join(tmp, "good")
        os.makedirs(good)
        build(good)
        code = run(good)
        expect("the good tree passes", code == 0, "exit %s" % code)
        listed = run(good, ["--list"])
        expect("--list exits 0", listed == 0, "exit %s" % listed)

        wrong_expect = os.path.join(tmp, "wrong-expect")
        os.makedirs(wrong_expect)
        build(wrong_expect)
        path = os.path.join(wrong_expect, "website/src/data/snippets.json")
        data = json.loads(read_text(path))
        data["snippets"][1]["expect"] = "ok"
        write(wrong_expect, "website/src/data/snippets.json", json.dumps(data, indent=2))
        expect("a wrong expectation fails", run(wrong_expect) == 1)

        no_expect = os.path.join(tmp, "no-expect")
        os.makedirs(no_expect)
        build(no_expect)
        path = os.path.join(no_expect, "website/src/data/snippets.json")
        data = json.loads(read_text(path))
        del data["snippets"][0]["expect"]
        write(no_expect, "website/src/data/snippets.json", json.dumps(data, indent=2))
        expect("a snippet without expect fails", run(no_expect) == 1)

        bad_form = os.path.join(tmp, "bad-form")
        os.makedirs(bad_form)
        build(bad_form)
        path = os.path.join(bad_form, "website/src/data/snippets.json")
        data = json.loads(read_text(path))
        data["snippets"][0]["expect"] = "maybe"
        write(bad_form, "website/src/data/snippets.json", json.dumps(data, indent=2))
        expect("an unknown expectation form fails", run(bad_form) == 1)

        wrong_code = os.path.join(tmp, "wrong-code")
        os.makedirs(wrong_code)
        build(wrong_code)
        path = os.path.join(wrong_code, "website/src/data/snippets.json")
        data = json.loads(read_text(path))
        data["snippets"][1]["expect"] = "error:E9999"
        write(wrong_code, "website/src/data/snippets.json", json.dumps(data, indent=2))
        expect("a different error code fails", run(wrong_code) == 1)

        empty = os.path.join(tmp, "empty")
        os.makedirs(empty)
        write(empty, "tools/fake-compiler.py", FAKE_COMPILER)
        os.chmod(os.path.join(empty, "tools", "fake-compiler.py"), 0o755)
        expect("an empty tree fails", run(empty) == 1)
        expect("--min-snippets floor fails when higher than count", run(good, ["--min-snippets", "999"]) == 1)

        no_binary = main(["--root", good, "--bin", os.path.join(good, "tools", "missing")])
        expect("a missing binary exits 2", no_binary == 2, "exit %s" % no_binary)

    if failures:
        for failure in failures:
            print("FAIL:", failure)
        print("SNIPPETS SELF-TEST: FAIL (%d case(s))" % len(failures))
        return 1
    print("SNIPPETS SELF-TEST: PASS (the good tree passes; every seeded defect fails)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
