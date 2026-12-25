# OakDB 코드베이스 분석

- 기준: `main` `9777b79` (2026-12-24에 읽음). 줄 번호는 이 커밋 기준이다.
- 경로의 `oakdb/`, `oakdb-sql/`, `oakdb-server/`는 `crates/` 아래를 뜻한다.
- 코드를 읽고 쓴 것이다. 이번 분석에서는 테스트나 실험을 실행하지 않았다.
- 테스트 코드는 구성과 일부만 확인했다. 각 테스트 파일은 해당 학습 단계에서 읽는다.

## 0. 한 장 비유

OakDB는 **계산대가 하나인 가게**인데, 손님은 여럿이 동시에 장을 본다.

| 가게 | OakDB | 코드 |
|---|---|---|
| 손님이 들어온 순간의 진열대 사진 | 스냅샷 | `oakdb/src/db.rs:1160` `TxnOn::begin` |
| 장바구니 | 트랜잭션의 개인 버퍼 | `db.rs:253` `Writes` |
| 계산대 앞 줄 | 커밋 대기열 | `oakdb/src/commit_queue.rs:27` |
| 혼자 일하는 계산원 | 커밋 스레드 | `db.rs:795` `commit_batch` |
| 여러 손님을 한 번에 기록 | 그룹 커밋 | `commit_queue.rs:119` `serve` |
| 영수증 두루마리 | WAL | `oakdb/src/wal.rs:237` `append` |
| 저녁에 장부에 옮겨 적기 | 체크포인트 | `oakdb/src/checkpoint.rs:32` |

## 1. 전체 아키텍처와 모듈별 책임

```text
CLI / Client ──TCP(자체 바이너리 규칙)──> oakdb-server
                                             │ 접속마다 Session 하나
                                             ▼
                                          oakdb-sql   lexer → parser → planner → executor
                                             │ get / put / delete / scan / commit
                                             ▼
                                          oakdb       Txn ─(커밋 요청)→ 커밋 스레드
                                                       │                    │
                                                  메모리의 B+Tree      WAL → 데이터 파일
                                                       └────── Fs 트레이트 (StdFs / SimFs)
```

### 크레이트

| 크레이트 | 책임 |
|---|---|
| `oakdb` | 저장 엔진: B+Tree, WAL, 체크포인트, 트랜잭션, 그룹 커밋 |
| `oakdb-sql` | SQL 문자열을 키-값 호출로 바꾸기 |
| `oakdb-server` | TCP 서버, 통신 규칙, CLI (실행 파일 `oakdb`) |
| `oakdb-history` | 트랜잭션 기록에서 스냅샷 격리 위반 찾기 |
| `oakdb-bench` | 벤치마크 도구와 SQLite 비교 |

### 엔진 모듈

| 파일 | 책임 | 핵심 |
|---|---|---|
| `page.rs` | 4KB 페이지의 바이트 배치 | `put_value:602`, `search:718`, `split_leaf:520` |
| `pages.rs` | 페이지 목록을 조각(chunk)으로 공유 | `Pages:23` |
| `tree.rs` | B+Tree 알고리즘, 빈 페이지 목록, 구조 검사 | `put:137`, `delete:162`, `split:262`, `check:374` |
| `db.rs` | 공개 API, 열기와 복구, 커밋 스레드 | `open_planted:323`, `commit_batch:795` |
| `conflict.rs` | 쓰기 충돌 판정 | `RecentWrites:20` |
| `commit_queue.rs` | 커밋 대기열 | `Queue:27`, `serve:119` |
| `ticket.rs` | 커밋 응답 (블로킹 `wait`와 `.await`) | `wait:150`, `poll:174` |
| `wal.rs` | WAL 형식, 덧붙이기, 재생 | `append:237`, `replay:402` |
| `checkpoint.rs` | WAL의 페이지를 데이터 파일로 | `write:39` |
| `meta.rs` | 메타 슬롯 형식 | `Meta:41`, `Slot:51` |
| `checksum.rs` | 페이지 번호를 섞은 CRC-32C | `seal:34`, `verify:40` |
| `fs.rs`, `fs/sim.rs` | 파일 접근 통로, 가짜 디스크 | `Fs:18`, `FsFile:67` |
| `cut.rs` | 잘라 낸 WAL 꼬리 보관 형식 | `piece:80`, `parts:138` |
| `error.rs`, `planted.rs`, `sync.rs` | 오류, 일부러 심는 버그, loom 전환 | |

## 2. 모듈 간 의존 관계

크레이트 (`Cargo.toml` 기준, 일반 의존성):

```text
oakdb  ◄── oakdb-sql  ◄── oakdb-server  ◄── oakdb-bench (셋 모두 의존)
oakdb-history : 다른 크레이트에 의존하지 않음. oakdb·oakdb-server의 테스트에서만 사용
```

엔진 내부:

```text
db ─► tree ─► pages ─► page
 ├──► wal ─► checksum, fs, meta
 ├──► checkpoint ─► wal, tree, meta, fs
 ├──► commit_queue, conflict, ticket
 └──► cut, fs
```

- 아래층은 위층을 모른다. 엔진에는 SQL 개념(표, 열)이 없다.
- 작은 예외: `checkpoint.rs:19`가 `db::page_offset`을 가져다 쓴다(아래 → 위 참조).

## 3. 실행 흐름

예시: `CREATE TABLE fruit (id INTEGER PRIMARY KEY, name TEXT)` 뒤의 문장들. 첫 표의 번호는 1이다(`oakdb-sql/src/catalog.rs:186`).

### 3-1. 삽입: `INSERT INTO fruit VALUES (1, 'apple')`

| # | 하는 일 | 코드 |
|---|---|---|
| 1 | 프레임을 읽어 SQL 문자열을 얻음 | `oakdb-server/src/protocol.rs:238`, `server.rs:1133` |
| 2 | 토큰 → 명령 | `lexer.rs:42`, `parser.rs:80` |
| 3 | 트랜잭션 밖이면 새 트랜잭션 | `session.rs:231-236`, `executor.rs:31` |
| 4 | 카탈로그에서 표 정보 읽기 | `catalog.rs:172`, `executor.rs:170` |
| 5 | 열 수·타입 검사, 행 키와 행 값 만들기 | `encoding.rs:63`, `encoding.rs:138` |
| 6 | 중복 키 확인 뒤 **모든 행을 검사한 다음** 버퍼에 `put` | `executor.rs:170-229`, `db.rs:1239` |
| 7 | 커밋 요청을 대기열에 넣음 | `db.rs:1293` `submit` |
| 8 | 커밋 스레드: 묶음 → 충돌 판정 → 트리 사본 수정 | `db.rs:879` `judge`, `db.rs:1042` `apply` |
| 9 | 바뀐 페이지 전체 + COMMIT 레코드를 쓰고 sync 1회 | `db.rs:1472`, `wal.rs:237` |
| 10 | 새 트리 공개, 응답 | `db.rs:967` `publish`, `db.rs:855` |

행 키 바이트: `01`(행) `00 00 00 01`(표 번호) `80 00 00 00 00 00 00 01`(정수 1, 부호 비트 뒤집음).

### 3-2. 점 조회: `SELECT * FROM fruit WHERE id = 1`

`executor.rs:242` `select` → `planner.rs:40` `plan`(범위 `[1, 1]`) → `executor.rs:439` `each_matching` → `db.rs:1209` `scan` → `tree.rs:205` `seek` → `tree.rs:241` `descend` → `page.rs:718` 이진 탐색.

- SQL의 점 조회도 `get`이 아니라 **한 점짜리 범위 조회**로 돈다.
- 조회는 트랜잭션의 스냅샷(`Arc<Tree>`)을 읽으므로 트리 잠금을 쥐지 않는다(`db.rs:1194`).

### 3-3. 범위 조회: `... WHERE id BETWEEN 10 AND 20 AND name = 'apple'`

| # | 하는 일 | 코드 |
|---|---|---|
| 1 | `AND`를 따라가며 기본 키 범위를 좁힘 | `planner.rs:283` `narrow` |
| 2 | 시작 키의 리프와 칸을 찾음 | `tree.rs:205` `seek` |
| 3 | 리프 끝이면 `right_sibling`으로 이동 | `tree.rs:225` `next_entry` |
| 4 | 커밋된 값과 내 버퍼를 정렬 순서로 병합 | `db.rs:1411-1439` |
| 5 | 행마다 WHERE 전체를 다시 확인 | `planner.rs:14-35`, `executor.rs:439` |

`name`은 인덱스가 없으므로 5번에서만 걸러진다.

### 3-4. 삭제: `DELETE FROM fruit WHERE id = 1`

1. 범위를 계획하고 맞는 행을 **먼저 모두 모은 뒤** 버퍼에 삭제 표시(`None`)를 남긴다: `executor.rs:396-408`.
2. 커밋 때 `tree.rs:162` `delete`: 리프에서 셀을 지우고 그 바이트를 0으로 덮는다(`page.rs:687`).
3. 리프가 비면 트리에서 떼어 빈 페이지 목록에 넣는다(`tree.rs:291`, `tree.rs:348`).
4. **덜 찬 리프를 합치거나 재분배하지 않는다.** 완전히 빈 리프만 제거한다(`tree.rs:172`).

## 4. 자료구조와 알고리즘

| 자료구조·알고리즘 | 쓰는 곳 | 코드 |
|---|---|---|
| B+Tree (리프에 값, 리프끼리 연결) | 저장 | `tree.rs:26` |
| Slotted page (목차는 앞, 내용은 뒤에서) | 페이지 | `page.rs:20-36` |
| 이진 탐색 | 페이지 안 검색 | `page.rs:718` |
| 바이트 크기가 가장 고르게 되는 분할점 찾기 | 분할 | `page.rs:529-540` |
| 연결 리스트 | overflow 사슬, 빈 페이지 목록 | `tree.rs:128`, `tree.rs:336` |
| Copy-on-write (`Arc`, 256장 조각) | 스냅샷 | `pages.rs:12-72` |
| 해시맵 + 큐 + 정렬 맵 | 충돌 판정과 오래된 기록 정리 | `conflict.rs:20-93` |
| 정렬 맵 (`BTreeMap`) | 개인 버퍼 | `db.rs:253` |
| 두 정렬 스트림 병합 | 범위 조회 | `db.rs:1411` |
| 생산자-소비자 큐 (`Mutex` + `Condvar`) | 커밋 대기열 | `commit_queue.rs:27-94` |
| CRC-32C, 사슬 체크섬 | 페이지, WAL | `checksum.rs`, `wal.rs:326` |
| 순서 보존 키 인코딩 | SQL 기본 키 | `encoding.rs:35-57` |
| 재귀 하강 + 우선순위 올라타기 | 파서 | `parser.rs:727` `climb` |
| 3값 논리 (참/거짓/모름) | `NULL` 비교 | `expr.rs:183` `Truth` |
| 의존 그래프의 사이클 분류 | 이력 검사기 | `oakdb-history/src/check.rs:597-744` |

## 5. 메모리와 디스크 관리

### 메모리

- **DB 전체가 메모리에 있다.** 열 때 모든 페이지를 올린다(`db.rs:1558` `load`, `tree.rs:57`). 버퍼 풀, 페이지 교체(LRU 등), dirty page 내쫓기는 **없다**(ADR 0011).
- 커밋 묶음마다 트리를 복제한다. 조각 포인터만 복사하고, 바뀐 조각과 페이지만 새로 만든다(`db.rs:920`, `pages.rs:51-65`).
- 옛 스냅샷은 마지막 `Arc`가 사라질 때 해제된다.
- `scan`은 항목마다 키와 값을 복사해 내준다(`db.rs:1398`).

### 디스크

| 파일 | 내용 | 언제 씀 |
|---|---|---|
| `oakdb.data` | 페이지 0·1 = 메타 슬롯, 2번부터 트리·overflow·빈 페이지 | 체크포인트 (열 때 메타 슬롯을 다시 쓰는 경우도 있음, `db.rs:415`) |
| `oakdb.wal` | 머리말 36바이트 + 페이지 전체 사본 + COMMIT 레코드 | 커밋마다(묶음 단위), 열 때 다시 씀 |
| `oakdb.wal.cut` | 복구가 잘라 낸 꼬리 | 정전·손상 뒤 열 때 |

- WAL이 4MiB를 넘으면 묶음 뒤에 체크포인트(`db.rs:75`, `db.rs:1003`).
- 체크포인트 순서: 페이지 쓰기 → sync → 메타 슬롯 → sync → WAL 비우기 → sync (`checkpoint.rs:39-66`, `wal.rs:214`).
- 새 페이지는 빈 페이지 목록을 먼저 쓰고 없으면 파일 끝에 붙인다(`tree.rs:336`). 파일은 줄어들지 않는다.
- 페이지 머리의 `page_lsn` 칸은 예약만 되어 있고 0이다(`page.rs:23`).

## 6. 정합성·영속성·동시성 구현 현황

| 항목 | 상태 | 근거 |
|---|---|---|
| 원자성 | 묶음 = COMMIT 레코드 1개. 그 레코드까지 온전해야 재생 | `wal.rs:402`, `db.rs:937` |
| 영속성 | sync 뒤에 응답. macOS `F_FULLFSYNC`, Linux `fdatasync`/`fsync` | `wal.rs:243-244`, `fs.rs:175-199` |
| 격리 | 스냅샷 격리, 먼저 커밋한 쪽 승리. **write skew 허용** | `conflict.rs:57`, `db.rs:865-915` |
| 정합성(C) | 기본 키 유일, 타입, 키 NULL 금지. 외래 키·CHECK·UNIQUE 없음 | `executor.rs:170`, `catalog.rs:67` |
| 문장 원자성 | INSERT·UPDATE는 전부 검사한 뒤 버퍼에 씀 | `executor.rs:224`, `executor.rs:308-332` |
| 손상 감지 | 페이지 CRC, 셀 배치 검사, 트리 전체 구조 검사 | `page.rs:260`, `tree.rs:374` |
| 복구 | 메타 슬롯 선택 → WAL 재생 (redo만) | `db.rs:1496`, `db.rs:323-477` |
| 디스크 실패 | 재시도 없이 엔진 정지, `OutcomeUnknown` | `db.rs:950-958`, `db.rs:177` |
| 중복 실행 방지 | 데이터 파일 잠금 | `db.rs:326` |
| 병렬 읽기 | 스냅샷을 잠금 없이 읽음 | `db.rs:1194` |
| 병렬 쓰기 | 트랜잭션 **실행**은 병렬, **커밋과 체크포인트**는 스레드 하나 | `db.rs:498-502` |
| 자동 재시도 | 없음. 자동 커밋 문장이 충돌하면 오류가 그대로 감 | `executor.rs:21-40` |

검증 도구: proptest 모형 테스트, `SimFs` 정전·디스크 실패, loom(`commit_queue.rs`), 이력 검사기 + 심은 버그, `kill -9` 실험(실험 0019).

## 7. Rust 특성을 활용한 부분

| 특성 | 무엇이 좋아지나 | 코드 |
|---|---|---|
| 소유권 (`self`를 가져가는 `commit`) | 커밋한 트랜잭션을 다시 쓰면 컴파일 오류 | `db.rs:1281`, `1315` |
| 수명 (`Scan<'txn>`, `Value<'a>`) | 조회 중 버퍼를 바꾸거나 페이지보다 참조가 오래 사는 것을 막음 | `db.rs:1355`, `page.rs:165` |
| `Cow` | 페이지 안 값은 빌리고, overflow 값만 모아서 소유 | `tree.rs:110` |
| `Arc::make_mut` | 공유 중일 때만 복사 | `pages.rs:45`, `58`, `64` |
| 트레이트 + 제네릭 | 실제 디스크와 가짜 디스크 교체 | `fs.rs:18`, `67` |
| `DbHandle` | `&Db`와 `Arc<Db>`를 같은 코드로 | `db.rs:1087-1117` |
| `Drop` (RAII) | 버린 트랜잭션 자동 롤백, 커밋 스레드 join | `db.rs:629`, `1318` |
| `enum` + `match` | 상태와 경우를 빠짐없이 처리 | `db.rs:744`, `ticket.rs:33` |
| `Future` 직접 구현 | 커밋 응답을 `.await` | `ticket.rs:168` |
| `Mutex`/`Condvar`/원자 타입/`OnceLock` | 스레드 사이 공유 | `db.rs:163-202`, `commit_queue.rs` |
| 컴파일 시점 `assert!` | "분할하면 반드시 들어간다"를 빌드에서 확인 | `page.rs:106-112` |
| `catch_unwind` | 커밋 스레드 panic을 엔진 정지로 바꿈 | `db.rs:773` |
| `cfg(loom)`, feature | 검증용 빌드 전환 | `sync.rs:12-15` |

`unsafe`는 libc 호출 주변에 있다(`fs.rs:179`, `oakdb-server`의 `signal.rs`·`rlimit.rs`·`progress.rs`, `oakdb-bench`의 `net.rs`). 페이지·트리 코드에는 없다.

## 8. 상용 DB와의 차이와 한계

| 영역 | OakDB | PostgreSQL / MySQL(InnoDB) / SQLite의 일반적인 방식 |
|---|---|---|
| 메모리 | 전체 적재, RAM 크기가 상한 | 버퍼 풀 / 페이지 캐시 |
| 동시 쓰기 | 커밋 스레드 1개 | PG·InnoDB는 페이지 래치와 행 잠금 (SQLite는 쓰기 1개) |
| 격리 | 스냅샷 격리 하나 | 여러 수준 선택, PG는 SSI로 직렬화 가능 |
| 버전 관리 | 메모리의 트리 사본 | PG는 튜플 버전 + VACUUM, InnoDB는 undo 로그 |
| 로그 | 커밋마다 페이지 전체, redo만 | PG는 레코드 단위 + full page write, ARIES 계열은 redo+undo |
| 체크포인트 | 커밋 스레드에서 실행해 그동안 커밋이 기다림 | 백그라운드에서 분산 처리 |
| 삭제 | 빈 리프만 제거, 파일 축소 없음 | 재조직 도구(VACUUM, OPTIMIZE 등) |
| SQL | 표 하나, `CREATE TABLE`/`INSERT`/`SELECT`/`UPDATE`/`DELETE` | JOIN, 집계, 정렬, 서브쿼리, DDL 전반 |
| 인덱스 | 기본 키뿐 | 보조 인덱스, 복합 인덱스 |
| 최적화기 | 기본 키 범위 좁히기뿐, 통계·비용 모델 없음 | 비용 기반 최적화 |
| 보안 | IP 허용 목록(인증 아님), 암호화 없음 | 계정, 권한, TLS |
| 가용성 | 단일 노드 | 복제, 장애 조치, 시점 복구, 백업 도구 |

`ORDER BY`, `LIMIT`, `JOIN`, `GROUP BY`, `DROP`, `ALTER`, 보조 인덱스는 **구현되어 있지 않다**(`parser.rs:148-215`, `parser.rs:16-52`).

함께 알아 둘 한계:

- WAL 중간이 손상되면 그 뒤의 **응답한 커밋도** 재생되지 않는다. 바이트는 cut 파일에 남는다(ADR 0007 #22 메모).
- 정전 시험은 가짜 디스크(`SimFs`)로 했다. 실제 전원 차단 시험 기록은 확인하지 못했다.
- 전체 WAL을 메모리로 읽어 재생한다(`db.rs:330`).
