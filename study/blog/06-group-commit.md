# [OakDB 개발 후 공부하기 #6] 기다리지 않는데 왜 묶일까: 그룹 커밋

## 1. 오늘 한 것

[4편](04-wal-commit-recover.md)에서 만든 `commit()`은 커밋 한 번에 `fsync` 한 번이었다. 그런데 `fsync`는 느리다. 100명이 커밋하면 100번 기다려야 할까?

오늘은 OakDB가 여러 커밋을 어떻게 묶는지 코드와 실험으로 확인했다. 설명은 AI에게 받았고, 실험은 내가 돌렸다.

## 2. 왜 그룹 커밋을 하나

### 받는 대로 하나씩 커밋하면 안 되나

안 되는 것은 아니다. 틀리지 않고 안전하다. 다만 **느리다.** 커밋 담당이 한 명이고, 커밋 한 번에 `fsync` 한 번을 해야 하는데, macOS의 `F_FULLFSYNC`는 한 번에 약 3ms다. 그러면 손님이 아무리 많아도 **초당 약 330건이 한계**다.

```text
한 명씩   [A 적기][fsync 3ms][B 적기][fsync 3ms][C 적기][fsync 3ms]
모아서    [A B C 적기][fsync 3ms]  → 셋 다 "성공!"
```

버스로 치면, 손님 한 명만 태우고 3ms짜리 왕복을 다녀오는 것과 같다. 그동안 정류장에는 줄이 생긴다. 그룹 커밋은 버스가 돌아왔을 때 **줄 선 사람을 다 태우고** 출발하는 것이다.

### 일정 시간 기다렸다가 모아서 커밋하면 안 되나

처음에 나도 "시간을 정해서 끊으면 되지 않나?"라고 생각했다. 구조는 이렇게 된다.

```text
첫 요청 도착 → 1ms 동안 더 받는다 → 문 닫기 → 적고 fsync → "성공!" → 다음 요청 받기
```

안 되는 것이 아니다. 묶음이 더 커질 수 있고, 그만큼 `fsync` 횟수가 준다. 실제로 그렇게 할 수 있는 DB가 있다.

| DB | 설정 | 기본값 |
|---|---|---|
| PostgreSQL | `commit_delay`: 대장이 내보내기 전에 설정한 마이크로초만큼 잠든다. 그동안 따라오는 커밋이 줄을 선다 ([문서](https://www.postgresql.org/docs/current/wal-configuration.html)) | 0 (꺼짐) |
| MySQL | `binlog_group_commit_sync_delay`: binlog를 `fsync`하기 전에 기다린다 | 0 (꺼짐) |

둘 다 **켜야만** 기다린다. 필요한 환경에서 관리자가 값을 맞춰 쓰는 조정 장치인 셈이다.

Cassandra의 `periodic` 방식도 시간으로 끊지만 성격이 다르다. **먼저 "성공"이라고 답하고** 정해진 간격(기본 10초)마다 `fsync`를 한다. 빠르지만 갑자기 꺼지면 그 사이의 것을 잃을 수 있다. ([문서](https://cassandra.apache.org/doc/latest/cassandra/architecture/storage-engine.html)) OakDB는 "성공이라고 답한 커밋은 정전에도 남는다"를 약속하므로 이 방식은 쓸 수 없다.

### PostgreSQL과 MySQL은 하는데, OakDB는 왜 안 했나

정확히는 **PostgreSQL과 MySQL도 기본으로는 기다리지 않는다.** 둘 다 기본값이 0이다. 기본 동작은 OakDB와 같고, 다른 점은 "**기다리게 하는 설정을 만들어 두었는가**"이다. OakDB는 그 설정을 만들지 않았다.

**1. 기본 방식만으로 목표가 채워졌다.** 담당이 `fsync`를 하는 3ms 동안 다른 요청이 저절로 줄에 쌓인다. 내 Mac에서 16스레드일 때 `fsync` 한 번에 평균 12개가 묶였다.

```text
담당   [A fsync ━━━━━━][B C D fsync ━━━━━━][E F fsync ━━━━━━]
손님   A  B C D           E F
```

**2. 설정은 맞춰 줄 사람이 있어야 쓸모가 있다.** 기다리는 시간의 알맞은 값은 디스크와 손님 수에 따라 다르다. PostgreSQL과 MySQL은 다양한 서버를 운영하는 관리자가 재 보고 켜는 조정 장치로 둔다. OakDB는 학습용으로 작게 만든 DB라, 값 하나를 더 두면 설명하고 시험할 것만 늘어난다.

**3. 잘못 켜면 손해다.** `fsync`가 3ms라고 하고 단순 계산하면, 손님이 혼자일 때 1ms를 기다리면 커밋 하나가 3ms에서 4ms가 된다(초당 약 330건 → 250건). 재 본 값이 아니라 계산이다.

**4. 시험하기 쉽다.** 시간 대기가 없으면 "어떤 커밋들이 묶이는지"를 테스트가 정할 수 있고, 벤치마크도 덜 흔들린다.

**대신 놓친 것이 있을 수 있다.** 손님이 뜸하게 계속 오는 상황에서는 조금 기다리는 쪽이 `fsync`를 더 아낄 수도 있다. OakDB는 **기다리는 방식을 만들어 비교 측정해 보지는 않았다.** 설계 단계에서 따져 보고 정한 것이다(설계 문서 0021). 묶음의 최대 개수만 두었고, 처음 128개에서 측정 뒤 512개로 늘렸다.

## 3. 작동 원리

```text
받는 배열(VecDeque) → 대기 배열(Batch) → WAL 기록 + fsync()
```

fsync()를 담당하는 직원 스레드가 놀고 있으면 받는 배열에서 요청을 하나씩 꺼낸다.

- C(Commit) → Batch에 추가하고 계속 담는다.
- P(Checkpoint) → next에 따로 보관하고 담기를 중단한다.

그리고 다음 세 가지 조건 중 하나라도 충족하면 Batch 수집을 끊는다.

1. VecDeque가 비면
2. Batch의 길이가 max_batch에 도달하면
3. P를 만나서 next에 보관하면

이후 직원은 Batch를 처리하고 fsync()를 실행한다. 그동안 새로운 요청들은 VecDeque에 계속 쌓인다.

fsync()가 끝난 뒤에야 각 요청에 "성공"을 답한다.

`commit_queue.rs`의 코드는 이렇다(한글 주석은 설명용).

```rust
let mut batch = vec![first];
while batch.len() < max_batch {
    match queue.try_recv() {                     // 있으면 가져오고, 없으면 None
        Some(Request::Commit(commit)) => batch.push(commit),
        Some(other) => {                         // 체크포인트 요청
            next = Some(other);
            break;
        }
        None => break,                           // 줄이 비면 바로 출발
    }
}
handler.commit(batch);
```

## 4. 직접 재 보기

```text
❯ cargo run --release -p oakdb --example group_commit_stats -- /tmp/oak-gc
threads  commits/s  commits  batches  wal_syncs  mean batch  largest
      1        337      300      300        300        1.00        1
      2        395      600      527        527        1.14        2
      4        755     1200      530        530        2.26        4
      8       1708     2400      463        463        5.18        8
     16       3650     4800      399        399       12.03       16
```

16명일 때 커밋 4800번을 `fsync` 399번으로 끝냈다. 다만 내 Mac에서 한 번 잰 값이다. 저장소의 정식 측정(벤치마크 0010)은 16스레드에서 그룹 커밋을 켠 것이 끈 것의 약 8.4배, SQLite의 6.91배다(같은 Mac). Linux에서는 SQLite 대비 약 3.3배였고, 1스레드에서는 SQLite가 2.3배 빨랐다.

## 5. 같이 묶이면 충돌은? 실패는?

**충돌 검사는 묶지 않는다.** 직원이 줄 선 순서대로 하나씩 검사하고, 같은 묶음의 앞사람이 고친 줄을 또 고쳤으면 거절한다.

"바로 거절해야 하는 것 아닌가?" 싶었는데, 같은 묶음 안에서 진 사람에게는 `fsync` 뒤에 답한다. 바로 답하면 다시 `BEGIN`했을 때 이긴 쪽의 값이 아직 안 보여서 또 거절되기 때문이다.

**장부 쓰기나 `fsync`가 실패하면** 묶음 전원이 "남았는지 모른다"는 답을 받고 DB가 멈춘다. 묶음은 도장 하나를 같이 쓰므로, 다시 켜면 **전부 있거나 전부 없다.**

## 6. 다른 DB는

- **PostgreSQL**: 대장(leader) 프로세스가 따라오는 것까지 모아 내보낸다. `commit_delay`로 일부러 기다리게 할 수도 있다. ([문서](https://www.postgresql.org/docs/current/wal-configuration.html))
- **Redis**: `appendfsync always`면 여러 손님의 명령을 처리한 뒤 `write` 한 번, `fsync` 한 번 하고 답한다. ([문서](https://redis.io/docs/latest/operate/oss_and_stack/management/persistence/))

묶어서 `fsync`한다는 생각은 같고, 전담 직원이 모으느냐 먼저 온 사람이 모으느냐가 다르다.

## 7. 아직 모르는 것, 안 한 것

- `max_batch`가 실제로 닿는 상황은 만들어 보지 않았다.
- `fsync` 실패를 직접 일으켜 보지 않았다.
- 교재(7판) 19.5를 읽고 비교해야 한다.
