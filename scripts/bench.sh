#!/usr/bin/env bash
# Reproduces the whole-file measurements of docs/PERFORMANCE_PLAN.md.
#
#   scripts/bench.sh FILE [FILE...]
#
# Each command runs in a fresh process and prints wall time, throughput, and
# peak resident memory. Run twice for warm-cache numbers; for cold-cache
# numbers run `sudo purge` (macOS) or `echo 3 | sudo tee /proc/sys/vm/drop_caches`
# (Linux) before each command, or use a file larger than RAM.
set -euo pipefail

if [ "$#" -eq 0 ]; then
    echo "usage: $0 FILE [FILE...]" >&2
    exit 2
fi

root="$(cd "$(dirname "$0")/.." && pwd)"
cargo build --release --quiet --manifest-path "$root/Cargo.toml" -p hspice-bench
bench="$root/target/release/hspice-bench"

for file in "$@"; do
    echo "== $file ($(du -h "$file" | cut -f1))"
    for command in open rows read signal window stream stream1; do
        "$bench" "$command" "$file" || echo "$command failed"
    done
    "$bench" read "$file" --threads 1
    "$bench" read "$file" --f64
done
