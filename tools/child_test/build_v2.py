#!/usr/bin/env python3
"""Lane 044: builds the round 2 child-test set `programs_v2/L<n>.txt` from the held-out set (never run before).
Mechanical rewrite: `pub fn main` becomes `fn main` (the language no longer needs `pub`). Then the slots below are replaced
by programs that use the layer 0 and 1 gaps lane 044 closed (Float, Str `+` and `len`, the equation form, literal patterns)
and by mutants that have exactly one valid repair (lane 046 report, decision (a)). Every replacement is listed in
bench/child_test/PROTOCOL.md section 9 before the first run. Usage: build_v2.py (writes programs_v2/)."""
import os, re

HERE = os.path.dirname(os.path.abspath(__file__))

# (layer, item) -> new source text of that item ("### id [orig|mut]" line excluded)
NEW = {
    ("L0", "p08"): """fn main() {
    let width = 2.5;
    let height = 4.0;
    print(width * height);
    print(width + height, height / 8);
}
""",
    ("L0", "p09"): """fn main() {
    let first = "sun";
    let word = first + "shine";
    print(word, len(word));
}
""",
    ("L0", "p10"): """fn main() {
    let n = 7;
    print(float(n) / 2.0);
    print(to_int(9.99), to_int(-2.5));
}
""",
    ("L0", "f02 orig"): """fn main() {
    let score = (4 + 6) * 3;
    print("score", score);
}
""",
    ("L0", "f02 mut"): """fn main() {
    let score = (4 + 6)) * 3;
    print("score", score);
}
""",
    ("L1", "p08"): """fn half_of(x: Int) = x / 2;
fn add_ten(x: Int) = x + 10;
fn main() {
    print(half_of(add_ten(4)));
    print(add_ten(half_of(9)));
}
""",
    ("L1", "f04 orig"): """fn pair_sum(a: Int, b: Int) = a + b;
fn main() {
    print(pair_sum(3, 8));
}
""",
    ("L1", "f04 mut"): """fn pair_sum(a: Int, b: Int) = a + b
fn main() {
    print(pair_sum(3, 8));
}
""",
    ("L2", "p08"): """fn describe(n: Int): Str {
    match n {
        0 => "none",
        1 => "one",
        2 => "pair",
        _ => "many",
    }
}
fn main() {
    print(describe(0), describe(2), describe(9));
}
""",
    ("L2", "p09"): """fn reply(word: Str): Int {
    match word {
        "yes" => 1,
        "no" => 0,
        _ => -1,
    }
}
fn main() {
    print(reply("yes"), reply("no"), reply("maybe"));
}
""",
    ("L2", "f01 orig"): """enum Fruit { Apple, Pear, Plum }
fn weight(f: Fruit): Int {
    match f {
        Fruit::Apple => 150,
        Fruit::Pear => 180,
        Fruit::Plum => 60,
    }
}
fn main() {
    print(weight(Fruit::Plum));
}
""",
    ("L2", "f01 mut"): """enum Fruit { Apple, Pear, Plum }
fn weight(f: Fruit): Int {
    match f {
        Fruit::Apple => 150,
        Fruit::Pear -> 180,
        Fruit::Plum => 60,
    }
}
fn main() {
    print(weight(Fruit::Plum));
}
""",
    ("L2", "f03 orig"): """fn kind(n: Int): Str {
    match n {
        0 => "zero",
        1 => "one",
        _ => "more",
    }
}
fn main() {
    print(kind(1), kind(5));
}
""",
    ("L2", "f03 mut"): """fn kind(n: Int): Str {
    match n {
        0 => "zero",
        "1" => "one",
        _ => "more",
    }
}
fn main() {
    print(kind(1), kind(5));
}
""",
    ("L2", "f04 orig"): """enum Suit { Hearts, Spades }
fn red(s: Suit): Bool {
    match s {
        Suit::Hearts => true,
        Suit::Spades => false,
    }
}
fn main() {
    print(red(Suit::Hearts));
}
""",
    ("L2", "f04 mut"): """enum Suit { Hearts, Spades }
fn red(s: Suit): Bool {
    match s {
        Suit::Hearts => true,
        Suit::Spades => false,
    }
}
fn main() {
    print(red(Suit::Hearst));
}
""",
}

def main():
    src_dir, out_dir = os.path.join(HERE, "programs_heldout"), os.path.join(HERE, "programs_v2")
    os.makedirs(out_dir, exist_ok=True)
    for L in ("L0", "L1", "L2", "L3"):
        text = open(os.path.join(src_dir, L + ".txt")).read()
        parts = re.split(r"^(### .*\n)", text, flags=re.M)
        out = [parts[0]]
        for i in range(1, len(parts), 2):
            head, body = parts[i], parts[i + 1]
            item = head[4:].strip()
            body = NEW.get((L, item), body.replace("pub fn main", "fn main"))
            out += [head, body]
        open(os.path.join(out_dir, L + ".txt"), "w").write("".join(out))
        print("wrote", L)

if __name__ == "__main__":
    main()
