# Write a file and close it on every path

Status: current
Area: recipes
Covers: examples/recipes, std/io.cm, tools/check_recipes.py

Tags: files, io, resource, result
Goal: write a file with the low-level calls and close it on every path, with a failed write as a value
Guide: 14, 9
Wrong: examples/recipes/006-write-a-file-and-close-it-on-every-path.wrong.cm

## Program

`save` binds the file to a `let`, keeps the result of `file_append` in a `let`, closes the file with `discard f.close();` and only then returns the kept result. `main` goes through `run`, which saves two lines, reads the file back with `io_file_read_path` and prints its byte and line counts. The program reads only a file it wrote itself because the interpreter has a simulated disk.

Source: `examples/recipes/006-write-a-file-and-close-it-on-every-path.cm`
```
// Recipe 006: write a file and close it on every path. `save` creates a file, appends the text, closes the file and
// only then returns the result of the append. `main` reads the file back and prints its byte and line counts. The
// program reads only a file it wrote itself because the interpreter has a simulated disk.
import std.io;

// Writes `text` to a new file. The file is bound to a `let`, the append result is kept in a `let` (no `?` while the
// file is open), the file is closed, and then the kept result is returned.
fn save(path: Str, text: borrow Bytes): Result[IoError, Int] with Disk {
    let f = file_create(path)?;
    let n = file_append(f, text, 0, bytes_len(text));
    discard f.close();
    n
}

// Saves a small text, reads it back and prints its byte and line counts. A failed save or read is a value.
fn run(path: Str): Result[IoErr, Int] with Disk {
    var w = io_w_new(32);
    io_w_line(w, bytes_from_str("alpha"));
    io_w_line(w, bytes_from_str("beta"));
    match save(path, w) {
        Ok(n) => print("saved", n),
        Err(_) => { return Err(IoErr::Failed); }
    }
    let b = io_file_read_path(path, 4096)?;
    print("bytes", bytes_len(b), "lines", io_count_lines(b));
    Ok(bytes_len(b))
}

pub fn main() with Disk {
    match run("saved.txt") {
        Ok(n) => print("read back", n),
        Err(e) => print("cannot save:", e),
    }
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/006-write-a-file-and-close-it-on-every-path.expected`
```
saved 11
bytes 11 lines 2
read back 11
```

## Why it is safe

- A `File` is a resource: `f` is closed once, on the only path that leaves `save` after it was opened. The `?` on `file_create` comes before the file exists, so no open file is left behind.
- `file_append` answers a `Result`; keeping it in a `let` lets `save` close first and report afterwards, so a failed append is a value that the caller matches.
- `text` is `borrow Bytes`: `save` reads the buffer and the caller keeps it. Bind the file to a `let`; `file_create(path)?.close()` fails in C (guide section 19 item 5).
- `with Disk` is declared on `save`, `run` and `main`. The text ends with a newline, so `io_count_lines` counts both lines.

## Wrong attempt

Writing `?` after `file_append` returns early while `f` is still open, so the compiler refuses the exit:

Wrong source: `examples/recipes/006-write-a-file-and-close-it-on-every-path.wrong.cm`
```
// Recipe 006: write a file and close it on every path. `save` creates a file, appends the text, closes the file and
// only then returns the result of the append. `main` reads the file back and prints its byte and line counts. The
// program reads only a file it wrote itself because the interpreter has a simulated disk.
import std.io;

// Writes `text` to a new file. The file is bound to a `let`, the append result is kept in a `let` (no `?` while the
// file is open), the file is closed, and then the kept result is returned.
fn save(path: Str, text: borrow Bytes): Result[IoError, Int] with Disk {
    let f = file_create(path)?;
    let n = file_append(f, text, 0, bytes_len(text))?;
    discard f.close();
    Ok(n)
}

// Saves a small text, reads it back and prints its byte and line counts. A failed save or read is a value.
fn run(path: Str): Result[IoErr, Int] with Disk {
    var w = io_w_new(32);
    io_w_line(w, bytes_from_str("alpha"));
    io_w_line(w, bytes_from_str("beta"));
    match save(path, w) {
        Ok(n) => print("saved", n),
        Err(_) => { return Err(IoErr::Failed); }
    }
    let b = io_file_read_path(path, 4096)?;
    print("bytes", bytes_len(b), "lines", io_count_lines(b));
    Ok(bytes_len(b))
}

pub fn main() with Disk {
    match run("saved.txt") {
        Ok(n) => print("read back", n),
        Err(e) => print("cannot save:", e),
    }
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/006-write-a-file-and-close-it-on-every-path.wrong.expected_err`
```
error[E0107]: resource `f` (declared at line 9) is not closed before this exit at line 10
help: call `f.close()` before this exit, or move it; or bind it in a `with` scope (`with r = ... { ... }`)
```

## Fix

Keep the `Result` in a `let`, close the file, then return the kept result:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -7,9 +7,9 @@
 // file is open), the file is closed, and then the kept result is returned.
 fn save(path: Str, text: borrow Bytes): Result[IoError, Int] with Disk {
     let f = file_create(path)?;
-    let n = file_append(f, text, 0, bytes_len(text))?;
+    let n = file_append(f, text, 0, bytes_len(text));
     discard f.close();
-    Ok(n)
+    n
 }
 
 // Saves a small text, reads it back and prints its byte and line counts. A failed save or read is a value.
```

## See also

- [Files and std/io.cm](../spec/LANGUAGE_GUIDE.md) (guide section 14)
- [Effects](../spec/LANGUAGE_GUIDE.md) (guide section 9)
- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
