# [OakDB 개발 후 공부하기 #5] 의사 둘이 동시에 퇴근하면? 스냅샷 격리의 빈틈

## 1. 오늘 한 것

[지난 글](04-wal-commit-recover.md)에서 `commit()`을 만들었다. 오늘은 **커밋하려는 사람이 둘일 때**를 실험해보았다.

1. OakDB에서 두 사람이 같은 줄을 고치기
2. 다른 줄을 고치는데도 문제가 생기는 상황 만들기
3. 같은 상황을 PostgreSQL에서 막아보기

설명과 실험 순서는 AI에게 받았고, 명령은 내가 직접 쳤다.

## 2. BEGIN은 사진 찍기

`BEGIN`을 하면 그 순간의 DB를 사진으로 찍는다고 생각하면 쉽다. 트랜잭션이 끝날 때까지 그 사진을 보고, 고치는 것도 사진 위의 낙서다. `COMMIT`을 해야 진짜 DB에 옮겨진다.

```text
oakdb>    BEGIN 밖. 한 줄 치면 바로 커밋 (autocommit)
oakdb*>   BEGIN 안. 아직 나만 보는 메모
```

처음에는 `BEGIN`을 빼먹고 `COMMIT`을 쳤다가 `no transaction is open`이 나왔다. 이미 치자마자 커밋이 된 상태였다.

## 3. 같은 줄을 고치면: 나중 커밋이 거절된다

잔액 100을 A는 150으로, B는 130으로 고쳤다. A가 먼저 커밋한 뒤 B가 커밋하면,

```text
oakdb*> COMMIT;
ERROR 0x20 conflict: another transaction changed the same data first, so the whole transaction was rolled back; run it again from BEGIN
```

B는 통째로 취소된다. 그냥 저장해 줬다면 A의 150이 소리 없이 130으로 덮였을 것이다. 이것이 **lost update**다.

## 4. 다른 줄을 고치면: 둘 다 통과한다

규칙은 "당직 의사는 최소 1명"이다. 김 의사(1번)와 이 의사(2번)가 모두 당직이다.

```text
A: BEGIN;
B: BEGIN;
A: UPDATE doctor SET oncall = 0 WHERE id = 1;
B: UPDATE doctor SET oncall = 0 WHERE id = 2;
A: COMMIT;   → OK
B: COMMIT;   → OK
```

거절되어야 할 것 같았는데 **둘 다 통과**했다.

```text
 id | oncall
----+--------
  1 |      0
  2 |      0
```

당직 의사가 아무도 없다. 각자 "상대가 있네"라고 옳게 판단했는데, 합치니 틀렸다. DB는 **같은 줄**을 둘이 고쳤는지만 본다. 이것을 **write skew**라고 하고, 스냅샷 격리라는 방식의 원래 빈틈이다.

### 빈틈 막기: 같이 고치는 줄 만들기

"다른 사람이 들어오면 뮤텍스처럼 막아야 하는 것 아닌가?" 하고 생각했다. DB 전체를 잠그면 한 사람이 트랜잭션을 열어둔 채 딴짓을 할 때 모두가 기다려야 한다. OakDB는 미리 막지 않고 커밋할 때 검사하는 방식이다.

대신 **반드시 같이 고치는 줄**을 하나 두면 된다. 당직표에 도장 칸을 만들었다.

```sql
CREATE TABLE board (id INTEGER PRIMARY KEY, stamp INTEGER);
```

퇴근할 때 A는 `stamp = 1`, B는 `stamp = 2`를 함께 쓰게 했더니, B의 커밋이 거절되고 의사 한 명이 남았다.

다만 이건 DB가 해주는 것이 아니라 **개발자가 챙겨야** 하는 일이다. 누가 도장 쓰기를 빼먹으면 빈틈이 다시 열린다.

## 5. PostgreSQL에서는

도커로 PostgreSQL 17을 띄워서 같은 당직 문제를 해보았다.

### FOR UPDATE: 읽으면서 찜하기

A가 먼저 `SELECT ... FOR UPDATE`를 하고, B가 똑같이 치면 **B는 멈춘다.** 에러가 아니라 기다리는 것이다.

A가 퇴근 처리하고 `COMMIT`하는 순간 B에게 결과가 나오는데, **한 줄**이다.

![FOR UPDATE: B는 기다렸다가 한 줄만 본다](../images/d6-postgres-for-update.png)

B는 옛 사진이 아니라 바뀐 현실을 보고 "당직이 나 혼자네"를 알 수 있다. DB가 퇴근을 막은 것은 아니고, 퇴근할지 말지는 프로그램이 판단한다.

### SERIALIZABLE: DB가 알아서 거절하기

이번에는 `FOR UPDATE` 없이 시작만 바꿨다.

```sql
BEGIN ISOLATION LEVEL SERIALIZABLE;
```

둘 다 안 멈추고 두 줄이 보인다.

![SERIALIZABLE: 둘 다 두 줄을 본다](../images/d6-postgres-serializable-1-read.png)

각자 자기 줄을 고치고 A부터 커밋하면, B의 커밋이 거절된다.

![SERIALIZABLE: B의 커밋이 거절된다](../images/d6-postgres-serializable-2-rejected.png)

```text
ERROR:  could not serialize access due to read/write dependencies among transactions
HINT:  The transaction might succeed if retried.
```

고친 줄이 다른데도, **읽고 판단한 것**이 바뀌었다는 것까지 보고 잡았다.

자바로 치면 `FOR UPDATE`는 `synchronized`처럼 문 앞에서 기다리게 하는 것이고, `SERIALIZABLE`은 `compareAndSet`처럼 일단 해보고 실패하면 다시 하는 쪽에 가깝다. 그래서 거절되면 처음부터 다시 도는 코드가 있어야 한다.

## 6. 정리

| 실험 | 늦게 온 사람에게 생긴 일 | 당직 의사 |
|---|---|---|
| OakDB | 그냥 통과 | **0명** |
| OakDB + 도장 줄 | 커밋에서 거절 | 1명 |
| PostgreSQL `FOR UPDATE` | 읽을 때 대기 | 바뀐 것을 보고 판단 |
| PostgreSQL `SERIALIZABLE` | 커밋에서 거절 | 1명 |

방법은 달라도 목적은 같다. **둘이 옛 정보를 보고 동시에 결정하지 못하게** 하는 것이다.

## 7. 아직 모르는 것, 안 한 것

- `SERIALIZABLE`이 "누가 무엇을 읽었는지"를 어떻게 기록하는지는 아직 모른다.
- PostgreSQL의 기본 단계(read committed)에서 아무 잠금 없이 당직 문제를 터뜨리는 것은 해보지 않았다.
- OakDB에 `FOR UPDATE`와 비슷한 것을 넣어보는 것은 나중에 해보고 싶다.
- 교재(7판) 18.8 Snapshot Isolation을 읽고 비교해야 한다.
