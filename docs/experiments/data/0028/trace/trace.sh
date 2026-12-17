#!/bin/zsh
# usage: trace.sh <name> [ENV=VAL ...]   one 2000-client W1 round on the async server with OAKDB_TOKIO_TRACE=1
cd /Users/inchoi/OakDB/.claude/worktrees/agent-a333782a408622270
OUT=docs/experiments/data/0028/trace
mkdir -p $OUT
name=$1; shift
while (( $(sysctl -n vm.loadavg | awk '{print $2}' | cut -d. -f1) >= 3 )) || (( $(netstat -an -p tcp | grep -c TIME_WAIT) >= 2000 )); do sleep 5; done
echo "start $(date +%T) load=$(sysctl -n vm.loadavg) power=$(pmset -g batt | head -1)" > $OUT/$name.txt
D=$(mktemp -d)
( sleep 45; echo stop ) | env OAKDB_TOKIO_TRACE=1 "$@" target/release/net_server --server async --async-workers 8 --system oak --fs disk --port 0 --max-connections 2100 --preload 10000 --hot 16 --data $D > $OUT/$name.server.out 2> $OUT/$name.server.log &
sleep 2
PORT=$(head -1 $OUT/$name.server.out | sed 's/port=//')
target/release/net_load --port $PORT --workload n2 --clients 2000 --warmup 5 --preload 10000 --hot 16 --seed 1 --driver async --workers 8 --window 30 > $OUT/$name.load.out
wait
rm -rf $D
grep -o "per_second=[0-9.]* \|p50_us=[0-9.]* \|p99_us=[0-9.]* " $OUT/$name.load.out | head -3 | tr -d '\n' >> $OUT/$name.txt; echo >> $OUT/$name.txt
