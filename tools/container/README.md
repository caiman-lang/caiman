# The Linux container of the pre-push tier (the VM on the Mac)

Status: current
Area: tooling
Covers: tools/container

Date: 2026-11-29 (item P2 of `docs/plans/VERIFICATION_PLAN.md`, lane 802). It supersedes nothing. `tools/w_lane/README.md` stays the record of host W's own image.

Purpose: the Mac is the only development machine, and Linux is the tier 1 target. This folder holds the recipe of one Linux image and the scripts that run the pre-push tier in it (verification plan, section 4): gcc, glibc and the GNU tools, ASan, UBSan, TSan and valgrind. The VM is started for a run and stopped after it. The image is never pushed anywhere by these scripts and holds no secret and no agent tooling.

## Files

| File | Runs on | What it does |
|---|---|---|
| Containerfile | the image build | the recipe |
| build.sh | the Mac | builds the image and prints its id; `--pin` writes the id to LOCAL_DIGEST |
| LOCAL_DIGEST | - | one line: the id (sha256) of the one image run.sh starts |
| run.sh | the Mac | starts a fresh container of the pinned image, clones the checkout's HEAD inside it, runs one command there, copies the container's /out folder back |
| pre_push.sh | the container | the affected-set gate of lane 802: step lines in the gate's format, then `PRE-PUSH: PASS` or `PRE-PUSH: FAIL` |
| valgrind_sample.sh | the container | valgrind memcheck on 29 emitted programs, both back ends (a step of pre_push.sh) |
| mutants.sh | the container | five seeded mutants of train T69's head, judged on the gate step of the pinning test target |

## What the image holds

Debian trixie slim, named by digest, with every package from one snapshot date (the `SNAPSHOT` argument of the recipe), plus:

| Tool | Version | From |
|---|---|---|
| gcc, g++ (also as cc and c++) | 16.2.0 (Debian 16.2.0-5) | Debian forky at the snapshot date, with its binutils and glibc |
| Rust | 1.95.0, with clippy | rustup, minimal profile |
| zig | 0.17.1 | the official tarball, sha256 checked |
| valgrind | 3.27.1 | Debian forky, with libc6-dbg |
| clang | 19.1.7 | Debian trixie |
| SQLite | 3.53.4 (library, header, shell; Python's module loads it too) | the official autoconf tarball, sha256 checked |
| OpenSSL headers, zlib headers, Python 3.13, git, make, jq, zstd, util-linux, procps | Debian trixie | - |

The versions are the ones `docs/SETUP.md` section 2 pins. The recipe's last step checks them and fails the build otherwise.

## How it differs from host W's recipe

The base image and the method are those of the two W files (`FROM debian:trixie-slim`; rustup with the minimal profile; a newer gcc from Debian testing at priority 100, linked as gcc, g++, cc and c++ in /usr/local/bin; the build ends with a musttail probe and a sanitizer run). The differences:

1. The base image is named by its digest, and every Debian package comes from the snapshot archive at one date, so a rebuild installs the same versions. W's files take whatever the mirrors hold on the day.
2. gcc 16 and valgrind are asked for at exact versions, from the suite by its name (forky), and the build fails when gcc is not 16.2. W's overlay takes gcc 16 or 15, whichever it finds.
3. binutils also comes from forky. On arm64, gcc 16 writes assembler directives that trixie's assembler (2.44) refuses, so no C file compiles without it. W is x86_64 and did not need it.
4. valgrind (3.27.1, with libc6-dbg), clang, zig, SQLite 3.53.4, the OpenSSL and zlib headers, zstd, file and clippy are added: the tests and the setup page name them.
5. Node, Claude Code and its wrappers, less, the ssh client and perf are left out: this image runs tests, not agent sessions, and a VM has no performance counters.
6. The W-only DNS setting (RES_OPTIONS) is left out.
7. One recipe instead of a base and two overlays; it has cases for arm64 and x86_64 (the zig tarball).

## Use

The VM is the owner's choice of runtime; on the Mac of 2026-11-29 it is Colima with the docker CLI. Start it only for a run and stop it after:

    colima start --vm-type vz --arch aarch64 --cpu 4 --memory 6 --disk 60
    bash tools/container/build.sh --pin          (only when the recipe changed; commit LOCAL_DIGEST)
    CHEAP_LANE=NNN bash tools/container/run.sh scratch/NNN/prepush bash tools/container/pre_push.sh
    bash tools/container/run.sh scratch/NNN/mutants bash tools/container/mutants.sh
    colima stop

run.sh mounts the checkout and its git folder read-only and works on a clone inside the container (committed files only), so the checkout on the Mac gets no Linux build output and a native test run beside it is not disturbed. The folder given as the first argument receives the logs. One VM serves one session at a time (verification plan, section 12.1).

### Several worktrees on one Mac

Wrap a gate in `tools/host_lease.py` so that sessions on one host queue for the VM and the macOS checks instead of colliding. Every VM and macOS run takes one host-wide gate slot, so a VM gate and a macOS check never overlap (overlap made the timing tests fail). The wrapper is optional, and it does not change the gate itself.

    python3 tools/host_lease.py run --gate pre_push --resource vm -- bash tools/container/run.sh scratch/NNN/prepush bash tools/container/pre_push.sh
    python3 tools/host_lease.py run --gate macos --resource macos_check -- bash tools/macos_check.sh

The first line it prints says what happened. `WAIT gate` means another gate runs on the host and the call waits. `ATTACH` means the same gate is already running in this worktree at this HEAD, so the call waits for it and takes its exit code. `REUSE` means a finished run of a clean tree exists, so nothing runs again. `RUN` means the command starts. The command's output goes to the log file named on that line, not to the terminal; the call exits with the command's exit code. Add `--force` to run again. A dirty tree never reuses. The host gate holds one slot, shared by the VM and the macOS checks; `--resource` is recorded but does not add capacity. Leases are files under `~/.cache/caiman/leases/`, locked with `flock`, so a killed session leaves no lease behind.

The container runs with the runtime's system call filter off (`--security-opt seccomp=unconfined`): ThreadSanitizer restarts itself without address randomisation, the default filter refuses that call, and the two TSan runs of the runtime tests then stop with "unable to disable ASLR". The container sees the checkout read-only and nothing else of the Mac.

## The pin

LOCAL_DIGEST holds a local image id. The image is not pushed, so the id is not a registry digest, and another machine that builds the same recipe gets another id (file times differ) with the same package versions. The registry digest that CI jobs use is a separate file that item E5 of the engineering system adds. A rebuild is pinned on purpose: run build.sh with `--pin`, run the tier again, commit the new line.

## What a green run here does not show

- x86_64: gcc's x86 back end, `runtime/os/cpu_x86.h`, and the x86 memory model. The VM is arm64.
- Timing. The VM shares the Mac with other projects.
- The 16 GB program of `mir_diff`, the whole differential corpus, the fuzz tail and the other long steps: they are the nightly's. The fixed-seed sample of 200 programs of the plan is not built yet; pre_push.sh uses the 72 programs whose names contain c58.
- macOS and Windows.
- Instruction counts: a VM has no hardware counters.

A green run in the VM is not merge approval for x86_64 (verification plan, section 13).
