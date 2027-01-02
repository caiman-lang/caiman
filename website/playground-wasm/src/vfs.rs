//! The read-only `std` snapshot the playground compiles against (an in-memory virtual file system).
//!
//! Every entry is the verbatim text of a file of the toolchain `std/` directory, embedded at compile time with
//! `include_str!`, so the sandbox needs no file system: the loader of `world.rs` resolves `import a.b;` against
//! this table the way `prototype/src/loader.rs` resolves it against a directory. The table is public, so a test
//! can materialise it and compare the in-memory load with the real loader.

/// `(path, contents)`: the path is relative to the `std` root, with `/` separators (`std/data.cm` is `data.cm`).
pub static VFS: &[(&str, &str)] = &[
    ("acl.cm", include_str!("../../../std/acl.cm")),
    ("caiman.toml", include_str!("../../../std/caiman.toml")),
    ("classified.cm", include_str!("../../../std/classified.cm")),
    ("cqrs/caiman.toml", include_str!("../../../std/cqrs/caiman.toml")),
    ("cqrs/core.cm", include_str!("../../../std/cqrs/core.cm")),
    ("cqrs/projector.cm", include_str!("../../../std/cqrs/projector.cm")),
    ("cqrs/saga.cm", include_str!("../../../std/cqrs/saga.cm")),
    ("cqrs/sim.cm", include_str!("../../../std/cqrs/sim.cm")),
    ("cqrs/snapshot.cm", include_str!("../../../std/cqrs/snapshot.cm")),
    ("ctx/caiman.toml", include_str!("../../../std/ctx/caiman.toml")),
    ("ctx/ctx.cm", include_str!("../../../std/ctx/ctx.cm")),
    ("ctx/drain.cm", include_str!("../../../std/ctx/drain.cm")),
    ("data.cm", include_str!("../../../std/data.cm")),
    ("decimal/caiman.toml", include_str!("../../../std/decimal/caiman.toml")),
    ("decimal/codec.cm", include_str!("../../../std/decimal/codec.cm")),
    ("decimal/decimal.cm", include_str!("../../../std/decimal/decimal.cm")),
    ("decimal/limbs.cm", include_str!("../../../std/decimal/limbs.cm")),
    ("decimal/money128.cm", include_str!("../../../std/decimal/money128.cm")),
    ("err/caiman.toml", include_str!("../../../std/err/caiman.toml")),
    ("err/err.cm", include_str!("../../../std/err/err.cm")),
    ("err/firewall.cm", include_str!("../../../std/err/firewall.cm")),
    ("err/grpc_status.cm", include_str!("../../../std/err/grpc_status.cm")),
    ("err/problem.cm", include_str!("../../../std/err/problem.cm")),
    ("frame.cm", include_str!("../../../std/frame.cm")),
    ("io.cm", include_str!("../../../std/io.cm")),
    ("iter.cm", include_str!("../../../std/iter.cm")),
    ("json.cm", include_str!("../../../std/json.cm")),
    ("money.cm", include_str!("../../../std/money.cm")),
    ("obs.cm", include_str!("../../../std/obs.cm")),
    ("resilience/adaptive.cm", include_str!("../../../std/resilience/adaptive.cm")),
    ("resilience/breaker.cm", include_str!("../../../std/resilience/breaker.cm")),
    ("resilience/bulkhead.cm", include_str!("../../../std/resilience/bulkhead.cm")),
    ("resilience/caiman.toml", include_str!("../../../std/resilience/caiman.toml")),
    ("resilience/gcra.cm", include_str!("../../../std/resilience/gcra.cm")),
    ("resilience/hedge.cm", include_str!("../../../std/resilience/hedge.cm")),
    ("resilience/resilience.cm", include_str!("../../../std/resilience/resilience.cm")),
    ("resilience/types.cm", include_str!("../../../std/resilience/types.cm")),
    ("stream.cm", include_str!("../../../std/stream.cm")),
    ("streamstore.cm", include_str!("../../../std/streamstore.cm")),
    ("syncx/broadcast.cm", include_str!("../../../std/syncx/broadcast.cm")),
    ("syncx/caiman.toml", include_str!("../../../std/syncx/caiman.toml")),
    ("syncx/coord.cm", include_str!("../../../std/syncx/coord.cm")),
    ("syncx/errgroup.cm", include_str!("../../../std/syncx/errgroup.cm")),
    ("syncx/mutex.cm", include_str!("../../../std/syncx/mutex.cm")),
    ("syncx/oneshot.cm", include_str!("../../../std/syncx/oneshot.cm")),
    ("syncx/pool.cm", include_str!("../../../std/syncx/pool.cm")),
    ("syncx/singleflight.cm", include_str!("../../../std/syncx/singleflight.cm")),
    ("syncx/syncx.cm", include_str!("../../../std/syncx/syncx.cm")),
    ("syncx/types.cm", include_str!("../../../std/syncx/types.cm")),
    ("syncx/watch.cm", include_str!("../../../std/syncx/watch.cm")),
    ("wire/caiman.toml", include_str!("../../../std/wire/caiman.toml")),
    ("wire/once_cell.cm", include_str!("../../../std/wire/once_cell.cm")),
    ("wire/pool.cm", include_str!("../../../std/wire/pool.cm")),
    ("wire/scope.cm", include_str!("../../../std/wire/scope.cm")),
];

/// The contents of a file of the snapshot, by its path relative to the `std` root.
pub fn read(path: &str) -> Option<&'static str> {
    VFS.iter().find(|(p, _)| *p == path).map(|(_, text)| *text)
}

/// Whether the snapshot holds a file at `path` (relative to the `std` root).
pub fn has(path: &str) -> bool {
    read(path).is_some()
}

/// The manifests of the snapshot, by the directory they sit in (relative to the `std` root, `""` for the root).
pub fn manifests() -> Vec<(&'static str, &'static str)> {
    let mut out: Vec<(&str, &str)> = VFS
        .iter()
        .filter(|(p, _)| p.ends_with("caiman.toml"))
        .map(|(p, text)| (p.rsplit_once('/').map_or("", |(dir, _)| dir), *text))
        .collect();
    out.sort();
    out
}
