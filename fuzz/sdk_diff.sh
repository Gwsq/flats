#!/usr/bin/env bash
# Random workloads through every SDK: do they all give the C API's answers?
#
#   fuzz/sdk_diff.sh              # 10 workloads of 300 operations
#   fuzz/sdk_diff.sh 200 400      # 200 of 400
#   SDKS="python node" fuzz/sdk_diff.sh
#   FLATS_SIM_SEED_BASE=1234 fuzz/sdk_diff.sh 1 300   # replay seed 1234
#
# sdk/c/tests/random_workloads.rs makes the workloads and holds the C API to the
# Rust one; the conformance runner of each SDK (sdk/conformance) replays them.
# They stay in target/sdk-workloads. A failure names the file and the line.
set -euo pipefail
cd "$(dirname "$0")/.."
export FLATS_SDK_SEEDS=${1:-10} FLATS_SDK_OPS=${2:-300}
export FLATS_SDK_OUT=$PWD/target/sdk-workloads
rm -rf "$FLATS_SDK_OUT"
cargo test -q --release --locked -p flats-c --test random_workloads
cargo build -q --release --locked -p flats-c -p flats-node

export FLATS_CONFORMANCE=$FLATS_SDK_OUT
status=0
for sdk in ${SDKS:-c python node java}; do
  echo "== $sdk"
  case $sdk in
    c) cargo test -q --release --locked -p flats-c --test conformance ;;
    python) (cd sdk/python && python3 -m unittest tests.test_conformance) ;;
    node) node --test --test-reporter=dot sdk/node/test/conformance.test.js ;;
    java) mvn -B -q -f sdk/java/pom.xml package -Dtest=ConformanceTest ;;
    *) echo "no SDK called $sdk" >&2; exit 2 ;;
  esac || { status=1; echo "!! $sdk disagrees with the C API"; }
done
exit $status
