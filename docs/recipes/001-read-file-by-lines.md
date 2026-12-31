# Read a file line by line

Status: current
Area: recipes
Covers: examples/recipes, std/io.cm, tools/check_recipes.py

Tags: files, io, lines, result
Goal: read a text file and handle each of its lines in order, with a failed read as a value
Guide: 14
Wrong: examples/recipes/001-read-file-by-lines.wrong.cm

## Program

Write the file, read the whole buffer back with `io_file_read_path`, then walk the buffer with `io_line_next_eof` and copy each line with `io_line_copy_eof` (so a final line without a trailing newline is visited too). The program writes the file itself because the interpreter has a simulated disk that sees only files the program wrote.

Source: `examples/recipes/001-read-file-by-lines.cm`
```
// Recipe 001: read a file line by line. The program writes three lines (the last without a trailing newline),
// reads the file back and prints each line with its number. It writes the file itself because the interpreter has a simulated disk.
import std.io;

// Prints the numbered lines of a whole-file buffer (including an unterminated final line) and returns how many it printed.
fn show(b: borrow Bytes): Int {
    var pos = 0;
    var n = 1;
    while io_line_next_eof(b, pos) >= 0 {
        var out = io_w_new(32);
        io_w_int(out, n);
        io_w_text(out, ": ");
        io_w_bytes(out, io_line_copy_eof(b, pos));
        raw_line(out);
        pos = io_line_next_eof(b, pos);
        n = n + 1;
    }
    n - 1
}

fn run(path: Str): Result[IoErr, Int] with Disk {
    var w = io_w_new(32);
    io_w_line(w, bytes_from_str("alpha"));
    io_w_line(w, bytes_from_str("beta"));
    io_w_text(w, "gamma");
    discard io_file_write_new(path, w)?;
    let b = io_file_read_path(path, 4096)?;
    Ok(show(b))
}

pub fn main() with Disk {
    match run("lines.txt") {
        Ok(n) => print("lines", n),
        Err(e) => print("cannot read:", e),
    }
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/001-read-file-by-lines.expected`
```
1: alpha
2: beta
3: gamma
lines 3
```

## Why it is safe

- `show(b: borrow Bytes)` only reads the buffer: the caller keeps `b`, and nothing is copied except one line at a time.
- `with Disk` is declared on `run` and on `main`, so the effect is visible in both signatures.
- `Result` and `?`: a failed write or read is a value that `run` returns, not a crash; `main` matches it.
- Because the buffer holds the whole file, `io_line_next_eof` and `io_line_copy_eof` visit the third line (`"gamma"`) even though it has no trailing newline (`io_line_next` is for a streaming buffer still being filled, where `-1` means "read more").

## Wrong attempt

Forgetting the `?` after `io_file_read_path` leaves `b` as a `Result`, and `show(b)` wants `Bytes`:

Wrong source: `examples/recipes/001-read-file-by-lines.wrong.cm`
```
// Recipe 001: read a file line by line. The program writes three lines (the last without a trailing newline),
// reads the file back and prints each line with its number. It writes the file itself because the interpreter has a simulated disk.
import std.io;

// Prints the numbered lines of a whole-file buffer (including an unterminated final line) and returns how many it printed.
fn show(b: borrow Bytes): Int {
    var pos = 0;
    var n = 1;
    while io_line_next_eof(b, pos) >= 0 {
        var out = io_w_new(32);
        io_w_int(out, n);
        io_w_text(out, ": ");
        io_w_bytes(out, io_line_copy_eof(b, pos));
        raw_line(out);
        pos = io_line_next_eof(b, pos);
        n = n + 1;
    }
    n - 1
}

fn run(path: Str): Result[IoErr, Int] with Disk {
    var w = io_w_new(32);
    io_w_line(w, bytes_from_str("alpha"));
    io_w_line(w, bytes_from_str("beta"));
    io_w_text(w, "gamma");
    discard io_file_write_new(path, w)?;
    let b = io_file_read_path(path, 4096);
    Ok(show(b))
}

pub fn main() with Disk {
    match run("lines.txt") {
        Ok(n) => print("lines", n),
        Err(e) => print("cannot read:", e),
    }
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/001-read-file-by-lines.wrong.expected_err`
```
error[E1401]: type mismatch: expected Bytes, found Result[IoErr, unique Bytes] at line 28
help: give a value of type Bytes here, or change what it is used for
```

## Fix

Add the `?`, so a failed read returns early and `b` is the `Bytes`:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -24,7 +24,7 @@
     io_w_line(w, bytes_from_str("beta"));
     io_w_text(w, "gamma");
     discard io_file_write_new(path, w)?;
-    let b = io_file_read_path(path, 4096);
+    let b = io_file_read_path(path, 4096)?;
     Ok(show(b))
 }
 
```

## See also

- [Files and std/io.cm](../spec/LANGUAGE_GUIDE.md) (guide section 14)
- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Ownership: move, borrow, var](../spec/LANGUAGE_GUIDE.md) (guide section 7)
