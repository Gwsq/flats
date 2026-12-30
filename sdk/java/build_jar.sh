#!/usr/bin/env bash
# Build and test a jar that bundles libflats_c.so: sdk/java/target/flats-*.jar.
#
#   sdk/java/build_jar.sh
#
# The library inside is for this machine's architecture and needs a glibc at
# least as new as this machine's, so build releases on an old distribution.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
cargo build --release --locked -p flats-c --manifest-path "$root/Cargo.toml"
mvn -q -B -f "$here/pom.xml" clean package
ls "$here"/target/flats-*.jar
