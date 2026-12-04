#!/usr/bin/env bash
# Run the official A2A TCK (a2aproject/a2a-tck) against the `serve` example with a scripted model.
#
#   scripts/a2a-tck.sh [must|should|may]    # default: must
#
# Needs git, curl and uv. Reports land in target/a2a-tck/reports.
set -euo pipefail

level="${1:-must}"
root="$(cd "$(dirname "$0")/.." && pwd)"
work="$root/target/a2a-tck"
port="${A2A_PORT:-9999}"
rm -rf "$work" && mkdir -p "$work/home" "$work/data" "$work/cwd"

cargo build -q -p ed-a2a --example serve
cargo build -q -p ed-acp-testkit --example mock_llm
bin="$root/target/debug"

"$bin/examples/mock_llm" > "$work/mock.url" &
mock=$!
trap 'kill $mock ${agent:-} 2>/dev/null || true' EXIT
for _ in $(seq 50); do [ -s "$work/mock.url" ] && break; sleep 0.1; done
url="$(head -1 "$work/mock.url")"

(cd "$work/cwd" && env -i HOME="$work/home" PATH="$PATH" \
  A2ADEMO_DATA_DIR="$work/data" A2ADEMO_BASE_URL="$url" A2ADEMO_MODEL=scripted-test-model \
  ONDE_API_KEY=test-app:test-secret \
  "$bin/examples/serve" "$port") &
agent=$!
for _ in $(seq 100); do
  curl -fs "http://127.0.0.1:$port/.well-known/agent-card.json" >/dev/null && break
  sleep 0.1
done

# The TCK is third-party code: it gets its own empty directory, away from this script.
git clone -q --depth 1 https://github.com/a2aproject/a2a-tck "$work/tck"
cd "$work/tck"
uv venv -q && uv pip install -q -e .
set +e
./run_tck.py --sut-host "http://127.0.0.1:$port" --transport jsonrpc --level "$level"
status=$?
set -e
mkdir -p "$work/reports" && cp -R reports/. "$work/reports/" 2>/dev/null || true
exit $status
