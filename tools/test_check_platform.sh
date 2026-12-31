#!/usr/bin/env bash
# Lane 025 C3 / T0-03 M3: the platform-boundary rule is active. Seeds violations in a scratch copy and checks that
# tools/check_platform.py fails on each, that a listed exception (with a removal note) passes, and that an exception
# without a removal note is rejected. Exit 0 = the rule works.
set -u
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
T="$REPO/scratch/platform_seed"
rm -rf "$T"; mkdir -p "$T/runtime" "$T/prototype/src" "$T/tools"
cp "$REPO"/runtime/*.h "$T/runtime/"
cp "$REPO/prototype/src/cgen.rs" "$T/prototype/src/"
cp "$REPO/prototype/src/cgen_mir.rs" "$T/prototype/src/"
cp "$T/runtime/rt_net.h" "$T/net.bak"
cp "$T/prototype/src/cgen.rs" "$T/cgen.bak"
cp "$T/prototype/src/cgen_mir.rs" "$T/cgen_mir.bak"

ck() { python3 "$REPO/tools/check_platform.py" --root "$T" >"$T/out.txt" 2>&1; }
fail=0
expect() { # description wanted-rc
  ck; rc=$?
  if [ "$rc" != "$2" ]; then echo "FAIL $1 (rc=$rc, wanted $2)"; sed 's/^/   /' "$T/out.txt" | head -8; fail=1; else echo "ok   $1"; fi
}

expect "clean tree passes" 0

printf 'static inline int seeded(int fd) { return fsync(fd); }\n' >> "$T/runtime/rt_net.h"
expect "a seeded call (fsync) in rt_net.h fails" 1
cp "$T/net.bak" "$T/runtime/rt_net.h"

printf '#include <sys/epoll.h>\n' >> "$T/runtime/rt_file.h"
expect "a seeded platform header in rt_file.h fails" 1
cp "$REPO/runtime/rt_file.h" "$T/runtime/rt_file.h"

printf 'static int seeded2 = EAGAIN;\n' >> "$T/runtime/rt_sched.h"
expect "a seeded constant (EAGAIN) in rt_sched.h fails" 1

printf 'runtime/rt_sched.h | EAGAIN | test only: remove when the seeded case is deleted\n' > "$T/tools/platform_exceptions.txt"
expect "a listed exception with a removal note passes" 0

printf 'runtime/rt_sched.h | EAGAIN |\n' > "$T/tools/platform_exceptions.txt"
expect "an exception without a removal note is rejected" 2
rm -f "$T/tools/platform_exceptions.txt"; cp "$REPO/runtime/rt_sched.h" "$T/runtime/rt_sched.h"

printf '\nconst SEEDED: &str = "static inline void x(int fd) { close(fd); }";\n' >> "$T/prototype/src/cgen.rs"
expect "a seeded call inside an emitted-C string at EOF of cgen.rs fails" 1
cp "$T/cgen.bak" "$T/prototype/src/cgen.rs"

printf '\nconst SEEDED_MIR: &str = "static inline void x(int fd) { kevent64(fd, 0, 0, 0, 0, 0); }";\n' >> "$T/prototype/src/cgen_mir.rs"
expect "a seeded call inside an emitted-C string at EOF of cgen_mir.rs fails" 1
cp "$T/cgen_mir.bak" "$T/prototype/src/cgen_mir.rs"

cat >> "$T/prototype/src/cgen_mir.rs" <<'EOF'
#[cfg(test)]
mod seeded_lexer_test {
    /* outer /* nested { comment } */ */
    fn helper<'a>(_: &'a str, _: &'_ str) -> char {
        let _s = r#"ignore { close(fd); }"#;
        let _b = br##"ignore "# kqueue();"##;
        let _q = '\'';
        '}'
    }
}
EOF
expect "cfg(test) with lifetimes, char literals, nested comments, raw strings is skipped" 0
printf '\nconst AFTER_CFG_TEST: &str = "CreateIoCompletionPort(0, 0, 0, 0);";\n' >> "$T/prototype/src/cgen_mir.rs"
expect "code after cfg(test) with lifetimes/raw strings is still scanned" 1
cp "$T/cgen_mir.bak" "$T/prototype/src/cgen_mir.rs"

cat >> "$T/runtime/rt_net.h" <<'EOF'
#define _DARWIN_C_SOURCE 1
#include <sys/event.h>
static inline int seeded_kq(int fd, struct kevent64_s* ev) { return kevent64(fd, ev, 1, 0, 0, 0) + kqueue() + EVFILT_READ; }
EOF
expect "seeded kqueue symbols in rt_net.h fail" 1
cp "$T/net.bak" "$T/runtime/rt_net.h"

cat >> "$T/runtime/rt_net.h" <<'EOF'
#include <linux/io_uring.h>
static inline int seeded_uring(struct io_uring_params* p) { return io_uring_setup(8, p) + IORING_OP_RECV; }
EOF
expect "seeded io_uring symbols in rt_net.h fail" 1
cp "$T/net.bak" "$T/runtime/rt_net.h"

cat >> "$T/runtime/rt_net.h" <<'EOF'
#define _WIN32 1
#include <winsock2.h>
static inline int seeded_iocp(OVERLAPPED* ov, WSABUF* b) { (void)ov; (void)b; return (int)(intptr_t)CreateIoCompletionPort(0, 0, 0, 0) + GetQueuedCompletionStatusEx(0, 0, 0, 0, 0, 0) + WSARecv(0, b, 1, 0, 0, ov, 0); }
EOF
expect "seeded Win32/IOCP symbols in rt_net.h fail" 1
cp "$T/net.bak" "$T/runtime/rt_net.h"

mkdir -p "$T/runtime/sub"
printf 'static inline int seeded_sub(void) { return kqueue(); }\n' > "$T/runtime/sub/seeded.h"
expect "recursive runtime/sub/seeded.h fails" 1
rm -rf "$T/runtime/sub"

mkdir -p "$T/runtime/sub/tests"
printf 'static inline int seeded_sub_tests(void) { return io_uring_setup(1, 0); }\n' > "$T/runtime/sub/tests/seeded.h"
expect "recursive runtime/sub/tests/seeded.h fails" 1
rm -rf "$T/runtime/sub"

mkdir -p "$T/runtime/os" "$T/runtime/tests"
printf 'static inline int os_ok(void) { return kqueue() + io_uring_setup(1, 0) + EVFILT_READ; }\n' > "$T/runtime/os/seeded_ok.h"
printf 'static inline void* tests_ok(void) { return CreateIoCompletionPort(0, 0, 0, 0); }\n' > "$T/runtime/tests/seeded_ok.h"
expect "runtime/os/ and runtime/tests/ are excluded" 0
rm -rf "$T/runtime/os" "$T/runtime/tests"

printf '/* mentions epoll_wait and sendfile(2) only in a comment */\n' >> "$T/runtime/rt_net.h"
expect "names in comments do not count" 0

rm -rf "$T"
[ $fail -eq 0 ] && echo "PLATFORM RULE TEST: PASS" || { echo "PLATFORM RULE TEST: FAIL"; exit 1; }
