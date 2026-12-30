#!/usr/bin/env bash
# Build a wheel that bundles the Flats library: sdk/python/dist/flats-*.whl.
#
#   sdk/python/build_wheel.sh
#
# The wheel is tagged for this platform (linux_x86_64, say). For PyPI, run it
# through `auditwheel repair` on a manylinux image so it installs on other
# Linux systems; that tool is not needed to build or test locally.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
cargo build --release -p flats-c --manifest-path "$root/Cargo.toml"
case "$(uname -s)" in
  Darwin) lib=libflats_c.dylib ;;
  MINGW* | MSYS* | CYGWIN*) lib=flats_c.dll ;;
  *) lib=libflats_c.so ;;
esac
cp "$root/target/release/$lib" "$here/flats/$lib"
trap 'rm -f "$here/flats/$lib"' EXIT
rm -rf "$here/build" "$here/dist" "$here"/*.egg-info
(cd "$here" && "${PYTHON:-python3}" setup.py -q bdist_wheel)
rm -rf "$here/build" "$here"/*.egg-info
ls "$here"/dist/*.whl
