#!/bin/bash
# Experiment 0022: the thread server past the system's thread limit, before and after #97.
# T holds bin-before/net_server and bin-after/net_server (and bin-nopause/), and the output.
T=${T:?set T to a scratch directory}
# net_load with --driver async (PR #91).
LOAD=${LOAD:?set LOAD to net_load}
OUT=$T/${OUT:-runs.csv}
ROUNDS=${ROUNDS:-1 2 3}
# The two builds of a pair, in the order odd rounds run them; even rounds swap.
PAIR=${PAIR:-before after}
set -- $PAIR; FIRST=$1; SECOND=$2
echo "round,build,clients,took_s,finished,connect_failures,rejected,connect_retries,per_second,no_thread_logs,refused_logs,orphans_at_60s,load1" > $OUT
for r in $ROUNDS; do
  for build in $([ $((r%2)) = 1 ] && echo "$FIRST $SECOND" || echo "$SECOND $FIRST"); do
    D=$(mktemp -d $T/x.XXXX)
    ( sleep 200; echo stop ) | $T/bin-$build/net_server --server threads --system oak --fs disk --port 0 --max-connections 11000 --preload 1000 --hot 100 --data $D > $T/s.out 2> $T/s.err &
    sleep 2; PORT=$(head -1 $T/s.out | sed 's/port=//'); SPID=$(pgrep -n net_server)
    start=$(date +%s); $LOAD --port $PORT --workload n1 --clients 10000 --warmup 1 --window 3 --preload 1000 --hot 100 --seed $r --driver async --workers 8 > $T/l.out 2>&1 & LP=$!
    orphans=""; fin=no
    while true; do
      now=$(($(date +%s)-start))
      if ! kill -0 $LP 2>/dev/null; then fin=yes; break; fi
      if [ $now -ge 60 ] && [ -z "$orphans" ]; then
        LPID=$(pgrep -n net_load)
        lsof -nP -p $SPID 2>/dev/null | grep -oE "127.0.0.1:[0-9]+->127.0.0.1:[0-9]+" | awk -F'->' '{print $2}' | sed 's/.*://' | sort > $T/sp
        lsof -nP -p $LPID 2>/dev/null | grep -oE "127.0.0.1:[0-9]+->127.0.0.1:$PORT" | awk -F'->' '{split($1,a,":");print a[2]}' | sort > $T/lp
        orphans=$(comm -23 $T/lp $T/sp | wc -l | tr -d ' ')
      fi
      [ $now -ge 120 ] && { kill $LP; break; }
      sleep 1
    done
    wait $LP 2>/dev/null; took=$(($(date +%s)-start))
    f() { grep -oE "(^| )$1=[^ ]*" $T/l.out | head -1 | cut -d= -f2; }
    echo "$r,$build,10000,$took,$fin,$(f connect_failures),$(f rejected),$(f connect_retries),$(f per_second),$(grep -c 'no thread' $T/s.err),$(grep -c 'refused' $T/s.err),${orphans:-0},$(sysctl -n vm.loadavg | awk '{print $2}')" | tee -a $OUT
    kill $SPID 2>/dev/null; sleep 20; rm -rf $D
  done
done
