# Handle every case of an enum with match

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: structs, enums, match
Goal: describe a value that is one of several shapes and handle each shape in one place, so a new shape cannot be forgotten
Guide: 4
Wrong: examples/recipes/008-structs-enums-match.wrong.cm

## Program

Declare a `struct` for plain data and an `enum` whose variants carry payloads, then write one `match` with one arm for each variant. The `Rect` arm binds both of its numbers and uses the first.

Source: `examples/recipes/008-structs-enums-match.cm`
```
// Recipe 008: a struct, an enum with payloads and a `match` that has one arm for every variant. The program prints
// the width of each shape and a point.
struct Point { x: Int, y: Int }

enum Shape { Circle(Int), Rect(Int, Int), Empty }

// One arm per variant: if `Shape` gains a variant, this `match` stops compiling until the new arm is written.
fn width(s: Shape): Int {
    match s {
        Shape::Circle(r) => 2 * r,
        Shape::Rect(w, h) => w,
        Shape::Empty => 0,
    }
}

pub fn main() {
    let p = Point { x: 3, y: 4 };
    print("circle", width(Shape::Circle(5)));
    print("rect", width(Shape::Rect(6, 2)));
    print("empty", width(Shape::Empty));
    print("point", p.x, p.y, p.x + p.y);
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/008-structs-enums-match.expected`
```
circle 10
rect 6
empty 0
point 3 4 7
```

## Why it is safe

- `match` has one arm per variant, so every `Shape` is handled; if a variant is added later, this `match` stops compiling until its arm is written.
- `Point` is a `struct` of two `Int` fields: an immutable value that is copied freely and read with `p.x`, with no ownership to track.
- `width` takes the `Shape` by value and returns an `Int`; it has no effect and changes nothing outside itself.

## Wrong attempt

Leaving out the arm for `Shape::Empty` is the usual way to forget a case:

Wrong source: `examples/recipes/008-structs-enums-match.wrong.cm`
```
// Recipe 008: a struct, an enum with payloads and a `match` that has one arm for every variant. The program prints
// the width of each shape and a point.
struct Point { x: Int, y: Int }

enum Shape { Circle(Int), Rect(Int, Int), Empty }

// One arm per variant: if `Shape` gains a variant, this `match` stops compiling until the new arm is written.
fn width(s: Shape): Int {
    match s {
        Shape::Circle(r) => 2 * r,
        Shape::Rect(w, h) => w,
    }
}

pub fn main() {
    let p = Point { x: 3, y: 4 };
    print("circle", width(Shape::Circle(5)));
    print("rect", width(Shape::Rect(6, 2)));
    print("empty", width(Shape::Empty));
    print("point", p.x, p.y, p.x + p.y);
}
```

The compiler refuses the `match` and names the missing variant, on both engines:

Message: `examples/recipes/008-structs-enums-match.wrong.expected_err`
```
error[E1407]: non-exhaustive `match`: no arm for `Shape::Empty` and no `_` at line 9
help: add an arm for each missing choice, or one last arm `_ => ...`; missing choices: `Shape::Empty`
```

## Fix

Add the arm (or end the `match` with one last arm `_ => ...` when one answer covers every other case):

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -9,6 +9,7 @@
     match s {
         Shape::Circle(r) => 2 * r,
         Shape::Rect(w, h) => w,
+        Shape::Empty => 0,
     }
 }
 
```

## See also

- [Structs, enums and `match`](../spec/LANGUAGE_GUIDE.md) (guide section 4)
