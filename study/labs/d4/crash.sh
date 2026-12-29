#!/bin/sh
# 커밋하는 도중에 프로세스를 죽이고, 그 뒤에 무슨 일이 생기는지 본다.
cd "$(dirname "$0")" || exit 1
c++ -std=c++17 -Wall -Wextra -o wal wal.cpp ../d2/page.cpp || exit 1
rm -f wal.log

echo "== 1) 천천히 커밋하는 중에 kill -9 =="
SLOW=1 ./wal write > /dev/null &
pid=$!
sleep 1.5
kill -9 "$pid"
wait "$pid" 2> /dev/null
echo "장부 크기: $(wc -c < wal.log) 바이트  (커밋 1개 258 + 도장 없는 꼬리 257)"

echo
echo "== 2) 다시 켜서 복구 =="
./wal

echo
echo "== 3) 꼬리를 안 지운 채, 커밋 2번을 '성공' =="
./wal write
echo "장부 크기: $(wc -c < wal.log) 바이트"

echo
echo "== 4) 또 켜 보면? =="
./wal
