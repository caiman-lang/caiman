# Parse an HTTP request and dispatch a typed Route enum

Status: current
Area: recipes
Covers: examples/recipes, std/http.cm, std/rest.cm, tools/check_recipes.py

Tags: http, rest, routing, enums, match
Goal: parse an HTTP/1.1 request with `std.http`, match its path and integer parameter with `std.rest`, and handle every route variant
Guide: 4, 17
Wrong: examples/recipes/016-http-parser-and-typed-router.wrong.cm

## Program

Feed raw HTTP/1.1 bytes into `http_new`, pull events with `http_next`, extract the target and origin path with `http_target_into` and `rest_path_into`, and match templates with `rest_match` and `rest_cap_int` to produce an application `enum Route`.

Source: `examples/recipes/016-http-parser-and-typed-router.cm`
```
// Recipe 016: parse an HTTP/1.1 request with `std.http`, extract the path and typed parameter with `std.rest`, and
// dispatch via an application `enum Route` whose `match` is verified exhaustive at compile time.
import std.http;
import std.rest;

enum Route { Health, Order(Int), NotFound }

fn match_route(method: Int, path: borrow Bytes): Route {
    var caps = rest_caps();
    if method == 1 && rest_match(path, "/health", caps) {
        return Route::Health;
    }
    if method == 1 && rest_match(path, "/orders/:id", caps) {
        match rest_cap_int(path, caps, 0) {
            Some(id) => { return Route::Order(id); },
            None => { return Route::NotFound; },
        }
    }
    Route::NotFound
}

fn handle(r: Route): Int {
    match r {
        Route::Health => 200,
        Route::Order(id) => 200 + id,
        Route::NotFound => 404,
    }
}

fn parse_and_route(raw: Str): Int {
    var p = http_new(0, 1024, 512, 16, 1024, 0);
    let req = bytes_from_str(raw);
    discard http_feed(p, req, 0, bytes_len(req));
    http_end(p);
    var ev = http_next(p);
    while ev > 0 && ev != 3 {
        ev = http_next(p);
    }
    var target = bytes_new(0);
    http_target_into(p, target);
    var path = bytes_new(0);
    rest_path_into(target, path);
    handle(match_route(http_method(p), path))
}

pub fn main() {
    print("health", parse_and_route("GET /health HTTP/1.1\r\nHost: ex\r\n\r\n"));
    print("order", parse_and_route("GET /orders/42?v=1 HTTP/1.1\r\nHost: ex\r\n\r\n"));
    print("other", parse_and_route("GET /unknown HTTP/1.1\r\nHost: ex\r\n\r\n"));
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/016-http-parser-and-typed-router.expected`
```
health 200
order 242
other 404
```

## Why it is safe

- `http_target_into` and `rest_path_into` write into caller-owned `var Bytes` buffers, keeping parser state bounded.
- `rest_cap_int` parses captured path segments into `Option[Int]`, turning malformed numbers into `Route::NotFound`.
- `handle` dispatches on `Route` with an exhaustive `match`, so adding a new route variant stops compilation until handled.

## Wrong attempt

Dropping the `Route::NotFound` arm from `match r` leaves a route variant unhandled:

Wrong source: `examples/recipes/016-http-parser-and-typed-router.wrong.cm`
```
// Recipe 016: parse an HTTP/1.1 request with `std.http`, extract the path and typed parameter with `std.rest`, and
// dispatch via an application `enum Route` whose `match` is verified exhaustive at compile time.
import std.http;
import std.rest;

enum Route { Health, Order(Int), NotFound }

fn match_route(method: Int, path: borrow Bytes): Route {
    var caps = rest_caps();
    if method == 1 && rest_match(path, "/health", caps) {
        return Route::Health;
    }
    if method == 1 && rest_match(path, "/orders/:id", caps) {
        match rest_cap_int(path, caps, 0) {
            Some(id) => { return Route::Order(id); },
            None => { return Route::NotFound; },
        }
    }
    Route::NotFound
}

fn handle(r: Route): Int {
    match r {
        Route::Health => 200,
        Route::Order(id) => 200 + id,
    }
}

fn parse_and_route(raw: Str): Int {
    var p = http_new(0, 1024, 512, 16, 1024, 0);
    let req = bytes_from_str(raw);
    discard http_feed(p, req, 0, bytes_len(req));
    http_end(p);
    var ev = http_next(p);
    while ev > 0 && ev != 3 {
        ev = http_next(p);
    }
    var target = bytes_new(0);
    http_target_into(p, target);
    var path = bytes_new(0);
    rest_path_into(target, path);
    handle(match_route(http_method(p), path))
}

pub fn main() {
    print("health", parse_and_route("GET /health HTTP/1.1\r\nHost: ex\r\n\r\n"));
    print("order", parse_and_route("GET /orders/42?v=1 HTTP/1.1\r\nHost: ex\r\n\r\n"));
    print("other", parse_and_route("GET /unknown HTTP/1.1\r\nHost: ex\r\n\r\n"));
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/016-http-parser-and-typed-router.wrong.expected_err`
```
warning[W1505]: package `std` has 602 top-level items (limit 400)
error[E1407]: non-exhaustive `match`: no arm for `Route::NotFound` and no `_` at line 23
help: add an arm for each missing choice, or one last arm `_ => ...`; missing choices: `Route::NotFound`
```

## Fix

Add the missing `Route::NotFound` arm to make the `match` exhaustive:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -23,6 +23,7 @@
     match r {
         Route::Health => 200,
         Route::Order(id) => 200 + id,
+        Route::NotFound => 404,
     }
 }
 
```

## See also

- [Structs, enums and `match`](../spec/LANGUAGE_GUIDE.md) (guide section 4)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
