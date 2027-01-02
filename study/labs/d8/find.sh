#!/bin/sh
# 같은 줄을 id로 찾을 때와 name으로 찾을 때의 시간을 잰다.
# 사용법: 서버를 켠 뒤  ./find.sh <줄 수>
cd "$(dirname "$0")/../../.." || exit 1
DB=./target/release/oakdb
N=${1:-10000}
T="people$N"

{
  echo "CREATE TABLE $T (id INTEGER PRIMARY KEY, name TEXT);"
  echo "BEGIN;"
  awk -v n="$N" -v t="$T" 'BEGIN { for (i = 1; i <= n; i++) printf "INSERT INTO %s VALUES (%d, '\''user%d'\'');\n", t, i, i }'
  echo "COMMIT;"
} | $DB cli > /dev/null || exit 1

run() { # $1 = WHERE 조건. 100번 반복
  i=0
  while [ $i -lt 100 ]; do echo "SELECT * FROM $T WHERE $1;"; i=$((i + 1)); done | $DB cli > /dev/null
}

echo "== ${N}줄, 각각 100번 찾기 =="
for cond in "id = $N" "name = 'user$N'"; do
  start=$(perl -MTime::HiRes=time -e 'print time')
  run "$cond"
  end=$(perl -MTime::HiRes=time -e 'print time')
  perl -e 'printf "WHERE %-22s 한 번에 %.3f ms\n", $ARGV[0], ($ARGV[2]-$ARGV[1])*10' "$cond" "$start" "$end"
done
