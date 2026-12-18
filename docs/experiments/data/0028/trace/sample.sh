#!/bin/zsh
cd /Users/inchoi/OakDB/.claude/worktrees/agent-a333782a408622270
OUT=docs/experiments/data/0028/trace
while (( $(sysctl -n vm.loadavg | awk '{print $2}' | cut -d. -f1) >= 3 )) || (( $(netstat -an -p tcp | grep -c TIME_WAIT) >= 2000 )); do sleep 5; done
D=$(mktemp -d)
( sleep 45; echo stop ) | target/release/net_server --server async --async-workers 8 --system oak --fs disk --port 0 --max-connections 2100 --preload 10000 --hot 16 --data $D > /tmp/ptest/s.out 2>/dev/null &
sleep 2
PORT=$(head -1 /tmp/ptest/s.out | sed 's/port=//')
target/release/net_load --port $PORT --workload n2 --clients 2000 --warmup 5 --preload 10000 --hot 16 --seed 1 --driver async --workers 8 --window 30 > /tmp/ptest/s.load &
sleep 20
sample $(pgrep -x net_server) 5 -mayDie -file $1 >/dev/null 2>&1
wait
rm -rf $D
