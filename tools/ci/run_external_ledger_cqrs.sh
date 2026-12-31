#!/usr/bin/env bash
# B-2454: External 5-layer caiman-ledger-cqrs CI retrieval & verification harness (O7=B-CI, 0 symlinks).
# Modes:
#   bash tools/ci/run_external_ledger_cqrs.sh --self-test
#   LEDGER_CQRS_DIR=/path/to/caiman-ledger-cqrs bash tools/ci/run_external_ledger_cqrs.sh
#   LEDGER_CQRS_REPO=... LEDGER_CQRS_REF=main bash tools/ci/run_external_ledger_cqrs.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
export CAIMAN_STD_ROOT="${CAIMAN_STD_ROOT:-$REPO_ROOT/std}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
export RUST_TEST_THREADS="${RUST_TEST_THREADS:-2}"

SELF_TEST=0
for arg in "$@"; do
    case "$arg" in
        --self-test) SELF_TEST=1 ;;
        -h|--help)
            echo "usage: $0 [--self-test]"
            exit 0
            ;;
        *)
            echo "error: unknown argument: $arg" >&2
            exit 2
            ;;
    esac
done

TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/caiman-ledger-cqrs.XXXXXX")"
cleanup() {
    rm -rf "$TMP_ROOT"
}
trap cleanup EXIT

find_compiler() {
    if [ -n "${CAIMAN_PROTO:-}" ] && [ -x "$CAIMAN_PROTO" ]; then
        echo "$CAIMAN_PROTO"
        return 0
    fi
    if [ -x "$REPO_ROOT/prototype/target/debug/caiman-proto" ]; then
        echo "$REPO_ROOT/prototype/target/debug/caiman-proto"
        return 0
    fi
    if [ -x "$REPO_ROOT/prototype/target/release/caiman-proto" ]; then
        echo "$REPO_ROOT/prototype/target/release/caiman-proto"
        return 0
    fi
    cargo build --manifest-path "$REPO_ROOT/prototype/Cargo.toml" --bin caiman-proto >&2
    echo "$REPO_ROOT/prototype/target/debug/caiman-proto"
}

generate_self_test_app() {
    local dst="$1"
    mkdir -p \
        "$dst/ledger_domain" \
        "$dst/ledger_ports" \
        "$dst/ledger_application" \
        "$dst/ledger_adapters" \
        "$dst/ledger_app"

    cat > "$dst/ledger_domain/caiman.toml" <<'EOF'
package = "ledger_domain"
layer = 3
depends = ["std", "decimal"]
shared = ["std", "decimal"]
exposes = ["*"]
opaque = ["AccountState"]
aggregates = ["AccountState"]
classified_fields = ["owner_iban"]

[limits]
max_exposed = 200
EOF

    cat > "$dst/ledger_domain/domain.cm" <<'EOF'
import std.classified;
import std.decimal.decimal;
import std.decimal.money128;

struct CustomerKyc {
    account_id: Int,
    owner_iban: Classified[Str],
}

struct AccountState {
    account_id: Int,
    ccy: Int,
    debits: Money128,
    credits: Money128,
    version: Int,
}

pub fn domain_open_account(account_id: Int, ccy: Int, places: Int): Result[DecimalError, AccountState] {
    let z = money128_from_minor(0, ccy, places)?;
    Ok(AccountState {
        account_id: account_id,
        ccy: ccy,
        debits: z,
        credits: z,
        version: 1,
    })
}

pub fn domain_post_balanced(st: borrow AccountState, amt: Money128): Result[DecimalError, AccountState] {
    let nd = money128_add(st.debits, amt)?;
    let nc = money128_add(st.credits, amt)?;
    Ok(AccountState {
        account_id: st.account_id,
        ccy: st.ccy,
        debits: nd,
        credits: nc,
        version: st.version + 1,
    })
}

pub fn domain_is_balanced(st: borrow AccountState): Bool {
    match money128_eq(st.debits, st.credits) { Ok(v) => v, Err(_) => false }
}

pub fn domain_version(st: borrow AccountState): Int { st.version }
pub fn domain_debits(st: borrow AccountState): Money128 { st.debits }

pub fn domain_make_kyc(account_id: Int, iban: Str): CustomerKyc {
    CustomerKyc { account_id: account_id, owner_iban: classify(iban) }
}

pub fn domain_masked_iban(kyc: borrow CustomerKyc): Str {
    cls_mask_last(kyc.owner_iban, 4)
}
EOF

    cat > "$dst/ledger_ports/caiman.toml" <<'EOF'
package = "ledger_ports"
layer = 4
depends = ["std", "decimal", "ledger_domain"]
shared = ["std", "decimal", "ledger_domain"]
exposes = ["*"]

[limits]
max_exposed = 200
EOF

    cat > "$dst/ledger_ports/ports.cm" <<'EOF'
import std.decimal.decimal;
import std.decimal.money128;
import ledger_domain.domain;

struct TransferRequest {
    account_id: Int,
    gross_minor: Int,
    ccy: Int,
    places: Int,
    epoch: Int,
}

pub fn port_apply_split(st: borrow AccountState, req: borrow TransferRequest): Result[DecimalError, AccountState] {
    let gross = money128_from_minor(req.gross_minor, req.ccy, req.places)?;
    var weights: Vec[Int] = [];
    vec_push(weights, 70);
    vec_push(weights, 30);
    let legs = money128_allocate_weights(gross, weights, req.places)?;
    let s1 = domain_post_balanced(st, legs[0])?;
    domain_post_balanced(s1, legs[1])
}
EOF

    cat > "$dst/ledger_application/caiman.toml" <<'EOF'
package = "ledger_application"
layer = 5
depends = ["std", "decimal", "ledger_domain", "ledger_ports", "cqrs"]
shared = ["std", "decimal", "ledger_domain", "ledger_ports", "cqrs"]
exposes = ["*"]

[limits]
max_exposed = 200
EOF

    cat > "$dst/ledger_application/service.cm" <<'EOF'
import std.cqrs.core;
import std.cqrs.projector;
import std.cqrs.saga;
import std.decimal.decimal;
import std.decimal.money128;
import ledger_domain.domain;
import ledger_ports.ports;

pub fn app_run_settlement(req: borrow TransferRequest): Result[DecimalError, Bool] {
    let acct0 = domain_open_account(req.account_id, req.ccy, req.places)?;
    let acct1 = port_apply_split(acct0, req)?;
    let ev = EventEnvelope {
        stream_id: "acct:101",
        version: domain_version(acct1),
        event_type: 1,
        schema_ver: 1,
        fencing_epoch: req.epoch,
        arg0: req.account_id,
        arg1: req.gross_minor,
        arg2: req.ccy,
        arg3: 0,
    };
    let rm0 = read_model_init();
    let proj_ok = cqrs_project_step(rm0, ev) is Ok(_);
    let saga_ok = saga_run_with_retries(0, 1, 9001, 1700000000000, 3) is Ok(_);
    Ok(domain_is_balanced(acct1) && domain_version(acct1) == 3 && proj_ok && saga_ok)
}
EOF

    cat > "$dst/ledger_adapters/caiman.toml" <<'EOF'
package = "ledger_adapters"
layer = 6
depends = ["std", "ledger_ports", "cqrs_pg"]
shared = ["std", "ledger_ports", "cqrs_pg"]
exposes = ["*"]

[limits]
max_exposed = 200
EOF

    cat > "$dst/ledger_adapters/outbox_adapter.cm" <<'EOF'
import std.cqrs_pg.outbox;
import ledger_ports.ports;

pub fn adapter_build_outbox_batch(req: borrow TransferRequest, seq: Int): Bytes {
    var pay = bytes_with_cap(16);
    bytes_push_be(pay, 8, req.account_id);
    bytes_push_be(pay, 8, req.gross_minor);
    let row = OutboxRow {
        seq: seq,
        topic: "ledger.settlements",
        partition_id: 0,
        event_type: 2,
        schema_ver: 1,
        payload: pay,
        producer_id: 1048576,
        producer_epoch: req.epoch,
    };
    cqrs_outbox_build_s1_batch(row, 1700000000000)
}
EOF

    cat > "$dst/ledger_app/caiman.toml" <<'EOF'
package = "ledger_app"
layer = 7
depends = ["std", "decimal", "ledger_domain", "ledger_ports", "ledger_application", "ledger_adapters"]
exposes = ["*"]

[limits]
max_exposed = 200
EOF

    cat > "$dst/ledger_app/main.cm" <<'EOF'
import std.decimal.decimal;
import ledger_domain.domain;
import ledger_ports.ports;
import ledger_application.service;
import ledger_adapters.outbox_adapter;

pub fn main() {
    let req = TransferRequest {
        account_id: 101,
        gross_minor: 1234567,
        ccy: 840,
        places: 2,
        epoch: 4,
    };
    let ok_settle = match app_run_settlement(req) {
        Ok(v) => v,
        Err(_) => false,
    };
    let kyc = domain_make_kyc(101, "DE893704004405320130009988");
    let masked = domain_masked_iban(kyc);
    let batch = adapter_build_outbox_batch(req, 7);
    let batch_ok = bytes_len(batch) > 61
        && widen(bytes_get_i64(batch, 43)) == 1048576
        && widen(bytes_get_i16(batch, 51)) == 4
        && widen(bytes_get_i32(batch, 53)) == 7;
    print(ok_settle, masked, batch_ok);
}
EOF
}

CAIMAN_BIN="$(find_compiler)"
if [ ! -x "$CAIMAN_BIN" ]; then
    echo "error: caiman-proto binary not found at $CAIMAN_BIN" >&2
    exit 1
fi

if [ "$SELF_TEST" -eq 1 ]; then
    APP_DIR="$TMP_ROOT/caiman-ledger-cqrs"
    generate_self_test_app "$APP_DIR"
elif [ -n "${LEDGER_CQRS_DIR:-}" ]; then
    APP_DIR="$LEDGER_CQRS_DIR"
    if [ ! -d "$APP_DIR" ]; then
        echo "error: LEDGER_CQRS_DIR does not exist: $APP_DIR" >&2
        exit 1
    fi
else
    APP_DIR="$TMP_ROOT/caiman-ledger-cqrs"
    REPO_URL="${LEDGER_CQRS_REPO:-https://github.com/sosalejandro/caiman-ledger-cqrs.git}"
    REPO_REF="${LEDGER_CQRS_REF:-main}"
    git clone --depth 1 --branch "$REPO_REF" "$REPO_URL" "$APP_DIR"
fi

# 1. Assert ZERO symlinks in the external app workspace (O7=B-CI).
SYMLINKS="$(find "$APP_DIR" -type l)"
if [ -n "$SYMLINKS" ]; then
    echo "error: symlinks forbidden in external ledger workspace:" >&2
    echo "$SYMLINKS" >&2
    exit 1
fi

ENTRY="${LEDGER_CQRS_ENTRY:-$APP_DIR/ledger_app/main.cm}"
if [ ! -f "$ENTRY" ] && [ -f "$APP_DIR/app/main.cm" ]; then
    ENTRY="$APP_DIR/app/main.cm"
fi
if [ ! -f "$ENTRY" ]; then
    echo "error: entry file not found: $ENTRY" >&2
    exit 1
fi

# 2. Validate --emit-contexts covers all 5 app layers + std layers.
CTX_OUT="$("$CAIMAN_BIN" --emit-contexts "$ENTRY")"
for expected in \
    "package ledger_domain: layer 3" \
    "package ledger_ports: layer 4" \
    "package ledger_application: layer 5" \
    "package ledger_adapters: layer 6" \
    "package ledger_app: layer 7" \
    "package std: layer 1" \
    "package decimal: layer 2" \
    "package cqrs: layer 2" \
    "package postgres: layer 3" \
    "package cqrs_pg: layer 4"; do
    if ! printf '%s\n' "$CTX_OUT" | grep -Fq "$expected"; then
        echo "error: --emit-contexts missing expected package layer: $expected" >&2
        printf '%s\n' "$CTX_OUT" >&2
        exit 1
    fi
done

# 3. Validate --lint-report --lint-deny and --emit-c --lint-deny.
CM_FILES=()
while IFS= read -r f; do
    CM_FILES+=("$f")
done < <(find "$APP_DIR" -name '*.cm' | sort)
"$CAIMAN_BIN" --lint-report --lint-deny "${CM_FILES[@]}" > "$TMP_ROOT/lint.out"
"$CAIMAN_BIN" --emit-c --lint-deny "$ENTRY" -o "$TMP_ROOT/app_check.c"

# 4. Negative E1504 (layer violation) probe.
PORTS_FILE="$(find "$APP_DIR/ledger_ports" -maxdepth 1 -name '*.cm' ! -name '*_test.cm' | sort | head -n 1)"
PORTS_MOD="$(basename "$PORTS_FILE" .cm)"
PROBE_E1504="$TMP_ROOT/probe_e1504"
mkdir -p "$PROBE_E1504/bad_layer"
cp -R "$APP_DIR/ledger_domain" "$PROBE_E1504/ledger_domain"
cp -R "$APP_DIR/ledger_ports" "$PROBE_E1504/ledger_ports"
cat > "$PROBE_E1504/bad_layer/caiman.toml" <<'EOF'
package = "bad_layer"
layer = 3
depends = ["std", "decimal", "ledger_ports"]
EOF
cat > "$PROBE_E1504/bad_layer/main.cm" <<EOF
import ledger_ports.${PORTS_MOD};
pub fn main() { print(1); }
EOF
if E1504_OUT="$("$CAIMAN_BIN" "$PROBE_E1504/bad_layer/main.cm" 2>&1)"; then
    echo "error: E1504 probe unexpectedly succeeded" >&2
    exit 1
fi
if ! printf '%s\n' "$E1504_OUT" | grep -Fq "E1504"; then
    echo "error: E1504 probe failed without E1504 diagnostic:" >&2
    printf '%s\n' "$E1504_OUT" >&2
    exit 1
fi

# 5. Negative E0706 (opaque/aggregates violation) probe.
DOMAIN_FILE="$(find "$APP_DIR/ledger_domain" -maxdepth 1 -name '*.cm' ! -name '*_test.cm' | sort | head -n 1)"
DOMAIN_MOD="$(basename "$DOMAIN_FILE" .cm)"
PROBE_E0706="$TMP_ROOT/probe_e0706"
mkdir -p "$PROBE_E0706/bad_opaque"
cp -R "$APP_DIR/ledger_domain" "$PROBE_E0706/ledger_domain"
cat > "$PROBE_E0706/bad_opaque/caiman.toml" <<'EOF'
package = "bad_opaque"
layer = 4
depends = ["std", "decimal", "ledger_domain"]
EOF
cat > "$PROBE_E0706/bad_opaque/main.cm" <<EOF
import ledger_domain.${DOMAIN_MOD};
fn peek_forbidden(st: borrow AccountState): Int { st.version }
pub fn main() { print(1); }
EOF
if E0706_OUT="$("$CAIMAN_BIN" "$PROBE_E0706/bad_opaque/main.cm" 2>&1)"; then
    echo "error: E0706 probe unexpectedly succeeded" >&2
    exit 1
fi
if ! printf '%s\n' "$E0706_OUT" | grep -Fq "E0706"; then
    echo "error: E0706 probe failed without E0706 diagnostic:" >&2
    printf '%s\n' "$E0706_OUT" >&2
    exit 1
fi

# 6. Run 5-layer app via interpreter.
INTERP_OUT="$("$CAIMAN_BIN" "$ENTRY")"

# 7. Run 5-layer app via sanitized C (ASan+UBSan+LSan) and assert 0 user leaks (live=6).
SAN_STDOUT="$TMP_ROOT/san.stdout"
SAN_STDERR="$TMP_ROOT/san.stderr"
CAIMAN_STATS=1 \
ASAN_OPTIONS=detect_leaks=1 \
CAIMAN_CFLAGS="-O0 -g -ffp-contract=off -fsanitize=address,undefined -fno-sanitize-recover=undefined -Wall -Werror" \
    "$CAIMAN_BIN" --run-c "$ENTRY" > "$SAN_STDOUT" 2> "$SAN_STDERR"

if grep -Eq "AddressSanitizer|LeakSanitizer|runtime error:|UndefinedBehaviorSanitizer|detect_leaks is not supported" "$SAN_STDERR"; then
    echo "error: sanitized run reported findings:" >&2
    cat "$SAN_STDERR" >&2
    exit 1
fi

if ! grep -Eq '^stats: .* live=6 ' "$SAN_STDERR"; then
    echo "error: sanitized run did not end with live=6 (0 leaked user blocks):" >&2
    cat "$SAN_STDERR" >&2
    exit 1
fi

SAN_OUT="$(cat "$SAN_STDOUT")"
if [ "$INTERP_OUT" != "$SAN_OUT" ]; then
    echo "error: interpreter vs sanitized C stdout mismatch:" >&2
    echo "interp: $INTERP_OUT" >&2
    echo "san_c:  $SAN_OUT" >&2
    exit 1
fi

echo "LEDGER_CQRS_HARNESS: PASS (0 symlinks, 5 layers, E1504, E0706, interp==sanitized_c, live=6)"
