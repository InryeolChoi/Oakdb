#!/bin/bash
# Experiment 0029 (ticket 28-12, issue #128): how often does
# blind28_async::<io>::three_hundred_clients_at_once fail, and how?
#
#   BIN=target/debug/deps/blind28_async-<hash> LABEL=before N=100 \
#     COND=alone OUT=runs.csv docs/experiments/scripts/flaky_300.sh
#
# COND=alone  runs only that test, one at a time.
# COND=load   runs the whole blind28_async binary (but its cli_ tests, see
#             below) at the same moment, with libtest's default threads.
# Column load_300_fail (COND=load only) counts the load binary's failed
# 300-client tests, thread and async variants together.
# Runs are GAP seconds apart (default 1) so that the client ports left in
# TIME_WAIT (30 s on macOS) never run out: 301 connections a run.
set -u
: "${BIN:?path to the blind28_async test binary}"
LABEL=${LABEL:-run}
N=${N:-100}
COND=${COND:-alone}
GAP=${GAP:-1}
OUT=${OUT:-runs.csv}
LOGS=${LOGS:-/tmp/flaky_300_logs}
mkdir -p "$LOGS"
[ -f "$OUT" ] || echo "label,cond,io,run,ok,failed_clients,connect_reset,read_closed,addr_not_avail,other,hung,load_300_fail" >"$OUT"

for io in io_thread io_async; do
  for i in $(seq 1 "$N"); do
    log="$LOGS/$LABEL-$COND-$io-$i.log"
    if [ "$COND" = load ]; then
      # Not the cli_ tests: a background job ignores SIGINT, and so does
      # the server they start, which then never stops on their signal.
      "$BIN" --skip cli_ >"$log.load" 2>&1 &
      load=$!
    fi
    # A run that hangs (it did once, see the experiment) is killed after
    # 60 s and written down as ok=0 with `hung` in the log.
    if perl -e 'alarm 60; exec @ARGV' "$BIN" --exact "$io::three_hundred_clients_at_once" >"$log" 2>&1; then
      ok=1
    else
      [ $? -eq 142 ] && echo hung >>"$log"
      ok=0
    fi
    lf=0
    if [ "$COND" = load ]; then
      wait "$load"
      # The load binary's own two 300-client tests count too, both in one
      # number: load_300_fail is how many of io_thread's and io_async's
      # three_hundred_clients_at_once failed in that load run (0-2). It
      # does not say which; the result lines in "$log.load" do.
      lf=$(grep -c 'three_hundred_clients_at_once \.\.\. FAILED' "$log.load")
    fi
    failed=$(grep -o '[0-9]* of 300 failed' "$log" | head -1 | cut -d' ' -f1)
    failed=${failed:-0}
    # Each client that failed panicked once; count the panics by kind.
    # The summary line repeats the first three errors: leave it out. So
    # does the test's own final assertion, one panic more.
    body=$(grep -v 'of 300 failed' "$log")
    reset=$(grep -c 'kind: ConnectionReset' <<<"$body")
    closed=$(grep -c '^  left: None' <<<"$body")
    addr=$(grep -c 'kind: AddrNotAvailable' <<<"$body")
    panics=$(grep -c 'panicked at' <<<"$body")
    other=$((panics - reset - closed - addr - (failed > 0 ? 1 : 0)))
    [ "$ok" = 1 ] && other=0
    echo "$LABEL,$COND,$io,$i,$ok,$failed,$reset,$closed,$addr,$other,$(grep -c "^hung$" "$log"),$lf" >>"$OUT"
    sleep "$GAP"
  done
done
