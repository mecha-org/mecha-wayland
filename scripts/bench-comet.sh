#!/usr/bin/env bash
# Cross-build the `app` resource bench for aarch64, run it on the Comet
# pinned to core 3, print the results, remove the binary.
#
# Env:
#   SYSROOT    aarch64 sysroot for clang + lld (required)
#   COMET      host to run on (default comet.local)
#   COMET_USER ssh user (default mecha)
#   SSH_OPTS   ssh options (default -o HostKeyAlias=192.168.1.11)
#   LOCK       if set, wrap the cargo build in `flock $LOCK`
# Args: an optional criterion filter, e.g. `read_same`.
set -euo pipefail

: "${SYSROOT:?set SYSROOT to an aarch64 sysroot}"
COMET="${COMET:-comet.local}"
COMET_USER="${COMET_USER:-mecha}"
read -r -a ssh_opts <<<"${SSH_OPTS:--o HostKeyAlias=192.168.1.11}"
target=aarch64-unknown-linux-gnu
host_sysroot="$(rustc --print sysroot)"
gcc_dir="$(ls -d "$SYSROOT"/usr/lib/gcc/aarch64-*/* | sort -V | tail -n1)"

export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=clang
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="\
-C link-arg=--target=aarch64-redhat-linux-gnu \
-C link-arg=--sysroot=$SYSROOT \
-C link-arg=-fuse-ld=lld \
-C link-arg=-B$host_sysroot/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld \
-C link-arg=-L$gcc_dir \
-C target-cpu=cortex-a53"

build=(cargo bench -p app --bench resources --no-run --target "$target" --message-format=json)
if [[ -n "${LOCK:-}" ]]; then
    build=(flock "$LOCK" "${build[@]}")
fi
bin="$("${build[@]}" | python3 -c '
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if m.get("reason") == "compiler-artifact" and m["target"]["name"] == "resources" and m.get("executable"):
        print(m["executable"])
')"
[[ -x "$bin" ]] || { echo "bench binary not found" >&2; exit 1; }
echo "built $bin"

ssh=(ssh "${ssh_opts[@]}" "$COMET_USER@$COMET")
# One remote dir for the binary and criterion's output; removed on exit.
remote="/tmp/resources-bench.$$"

# Refuse on a dark screen, a busy CPU, or another bench running.
"${ssh[@]}" 'sh -s' <<'CHECK'
set -e
dpms="$(cat /sys/class/drm/card*-DSI-*/dpms 2>/dev/null | head -n1)"
if [ "$dpms" != "On" ]; then echo "screen is not on (dpms: ${dpms:-none})" >&2; exit 1; fi
if pgrep -a bench >&2; then echo "another bench is running" >&2; exit 1; fi
a="$(head -n1 /proc/stat)"; sleep 2; b="$(head -n1 /proc/stat)"
busy="$(printf '%s\n%s\n' "$a" "$b" | awk '
  { idle[NR] = $5 + $6; total[NR] = 0; for (i = 2; i <= NF; i++) total[NR] += $i }
  END { dt = total[2] - total[1]; printf "%d", dt ? 100 * (dt - (idle[2] - idle[1])) / dt : 100 }')"
echo "cpu busy: ${busy}%"
if [ "$busy" -ge 10 ]; then echo "cpu is ${busy}% busy, refusing" >&2; exit 1; fi
CHECK

"${ssh[@]}" mkdir "$remote"
trap '"${ssh[@]}" rm -rf "$remote"' EXIT
scp "${ssh_opts[@]}" -q "$bin" "$COMET_USER@$COMET:$remote/resources"
"${ssh[@]}" "cd $remote && CRITERION_HOME=$remote/criterion taskset -c 3 ./resources --bench --noplot ${1:+$(printf %q "$1")}"
