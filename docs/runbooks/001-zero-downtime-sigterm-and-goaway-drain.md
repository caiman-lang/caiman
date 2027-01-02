# Zero-downtime SIGTERM and GOAWAY drain

Status: current
Area: operations
Covers: std/ctx/drain.cm, std/h2_server/h2_server.cm, std/h2_server/conn_driver.cm, std/h2_server/stream_io.cm, runtime/rt_main.h, docs/spec/STD_CTX.md, docs/spec/STD_H2_SERVER.md

Stop an HTTP/2 service without cutting a stream that is still in flight. `std/ctx/drain.cm` turns the first SIGTERM or SIGINT into a two-phase drain with a deadline, and `std/h2_server` runs a two-phase GOAWAY on every open connection and reports what it managed to finish.

## When to use

- A rolling restart, a node drain, or a certificate rotation (runbook 002) that must finish the work already accepted.
- An incident where clients saw a truncated response or a connection reset when the process was stopped.

## Preconditions

- The service serves HTTP/2 through `h2_server_listen_and_serve`, and the drain is installed with `drain_install`; a program that never calls `drain_install` keeps the default SIGTERM behaviour of `runtime/rt_main.h`.
- You can deliver SIGTERM to the process (an orchestrator, a supervisor, or `kill`).
- The grace period is agreed: `grace_ms` for the runtime drain and `drain_budget_ms` in `H2ServerCfg` for the per-connection GOAWAY budget.

## Steps

### 1. Install the drain and rehearse it without a signal

<!-- caiman-check: run $PROTO $PROG -->
```caiman
import std.ctx.drain;

fn state_code(s: DrainState): Int {
    match s {
        DrainState::Running => 0,
        DrainState::Draining(_, _) => 1,
        DrainState::Stopped(_) => 2,
    }
}

fn watcher(events: Channel[Int], seen: Channel[Int]) with Suspend {
    let v = recv(events);
    discard send(seen, v);
}

pub fn main() with Clock, Suspend, Spawn {
    match drain_install(25000) {
        Ok(dh) => {
            let events = drain_events(dh);
            let seen: Channel[Int] = channel(4, Block);
            discard spawn watcher(events, seen);
            drain_sim_schedule(DrainSignal::SigTerm, 2);
            yield();
            yield();
            yield();
            print("event", recv(seen));
            print("state", state_code(drain_state(dh)));
        },
        Err(_) => { print("install failed"); },
    }
}
```

Running it prints `event 1` and `state 1`: the runtime signalled the drain channel and the state moved from `Running` to `Draining`.

- `drain_install(grace_ms)` arms the drain and returns a `DrainHandle`; it needs the `Clock` effect.
- `drain_events(dh)` is a channel the runtime signals with `1` when the drain starts.
- `drain_state(dh)` answers `Running`, `Draining(signal, deadline_ns)` or `Stopped(signal)`.
- `drain_sim_schedule(DrainSignal::SigTerm, at_tick)` rehearses a signal, so a test or a canary never has to send a real one. `drain_trigger(dh, grace_ms)` starts the same drain from your own code.

### 2. Wire the drain to the HTTP/2 server

<!-- caiman-check: run $CAIMAN check $PROG -->
```caiman
import std.data;
import std.io;
import std.acl;
import std.ctx.drain;
import std.h2_server.stream_io;
import std.h2_server.conn_driver;
import std.h2_server.h2_server;

fn serve(srv: H2Server, port: Int, req_ch: Channel[H2StreamReq], ready_ch: Channel[Int], done_ch: Channel[H2DrainStats]) with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let stats = match h2_server_listen_and_serve(srv, port, req_ch, ready_ch) {
        Ok(s) => s,
        Err(_) => H2DrainStats { active_at_start: 0, phase1_ping_rtt_ms: 0, phase2_last_peer_sid: 0, completed_cleanly: false },
    };
    h2_server_close(srv);
    discard send(done_ch, stats);
}

pub fn main() with Foreign[Tls], Net, Suspend, Spawn, Clock {
    match h2_server_new(h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh), 0, acl_tab_new()) {
        Ok(srv) => {
            let drain = h2_server_drain_ch(srv);
            let req_ch: Channel[H2StreamReq] = channel(16, Block);
            let ready_ch: Channel[Int] = channel(1, Block);
            let done_ch: Channel[H2DrainStats] = channel(1, Block);
            discard spawn serve(srv, 8443, req_ch, ready_ch, done_ch);
            discard recv(ready_ch);
            match drain_install(25000) {
                Ok(dh) => {
                    discard recv(drain_events(dh));
                    discard send(drain, 1);
                    let st = recv(done_ch);
                    print("active at start", st.active_at_start);
                    print("last peer stream id", st.phase2_last_peer_sid);
                    print("completed cleanly", st.completed_cleanly);
                },
                Err(_) => { print("drain install failed"); },
            }
        },
        Err(_) => { print("bad server config"); },
    }
}
```

The order matters: take the drain channel with `h2_server_drain_ch(srv)` while you still hold `srv`, then move `srv` into the serving riverflow. When the drain event arrives, send `1` on that channel. From there:

1. `h2_server_listen_and_serve` leaves its accept loop and closes the listener.
2. It calls `h2_server_fanout_drain`, which signals every connection driver.
3. Each connection driver runs the two phases: phase 1 sends a GOAWAY with the last stream id `2^31-1` plus a PING and records `active_at_start`; after 1000 ms phase 2 sends a GOAWAY with the peer's last stream id.
4. A connection with no open stream completes cleanly; a connection that reaches `drain_budget_ms` cancels its remaining streams with `RST_STREAM` and reports `completed_cleanly = false`.
5. The call waits for every driver and returns the aggregate `H2DrainStats`; `h2_server_close(srv)` releases the server.

For a TLS service use `H2TransportMode::MtlsSpiffe` or `H2TransportMode::TlsAlpnH2` with a context from `std/tls` (runbook 002); `h2_server_new` refuses a negative context outside `CleartextTrustedMesh`.

### 3. Refuse new work while the drain runs

`drain_accept_ctx(dh)` returns a context that is already cancelled, for anything that admits new work. `drain_inflight_ctx(dh)` returns a context that stays alive until the deadline, for work already accepted. The second signal during a drain, or the deadline, moves the state to `Stopped` and cancels the in-flight context; the runtime's hard exit guard fires at `grace_ms + 1000`.

### 4. Build, run and stop

```bash
export CARGO_BUILD_JOBS=3 RUST_TEST_THREADS=3
cargo build --release --manifest-path prototype/Cargo.toml --bins
caiman build --release -o build/api src/main.cm
CAIMAN_STATS=1 ./build/api
kill -TERM <pid>
```

## Verify

- The process logs the drain statistics: `active_at_start`, `phase2_last_peer_sid` and `completed_cleanly`.
- `completed_cleanly` is true for every connection that had work in flight; a false value means `drain_budget_ms` expired and streams were cancelled.
- With `CAIMAN_STATS=1` the runtime prints its stats line at exit and on SIGTERM; compare `live=` and `peak_live_bytes=` with a run that was not drained. `runtime/rt_stats.h` counts every build, so the line is comparable between runs.
- Rehearse first: run the program of step 1, or call `drain_trigger` from an admin path, and confirm the state moves to `Draining`.

## Rollback

- The drain is opt-in. Deploy the previous build, or remove the `drain_install` call, and the process returns to the default SIGTERM behaviour.
- There is no way to cancel a drain in progress: a second signal or the deadline ends it. To buy more time, raise `grace_ms` and `drain_budget_ms` and redeploy.

## Not on this version

- No readiness or health endpoint helper exists in `std`: the application decides what to answer while draining, using `drain_accept_ctx` for a context that refuses new work.
- No orchestrator manifest, pre-stop hook or deployment descriptor is in the repository.
- No recorded drain trace format exists; the statistics above and the stats line are the evidence.

## See also

- [std/ctx](../spec/STD_CTX.md)
- [std/h2_server](../spec/STD_H2_SERVER.md)
- [Runtime counters and the stats record](../spec/STATS_JSON.md)
