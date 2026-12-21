# Oakdb

English version: [README.en.md](README.en.md)

[![CI](https://github.com/InryeolChoi/Oakdb/actions/workflows/ci.yml/badge.svg)](https://github.com/InryeolChoi/Oakdb/actions/workflows/ci.yml)

Oakdb는 Rust로 만든 작은 데이터베이스다. SQLite처럼 **B+Tree 키-값 엔진 위에 단순한 SQL 층**을 얹었고, SQLite가 하지 않는 두 가지를 더했다. **여러 트랜잭션이 동시에 쓸 수 있고**, **네트워크 너머의 클라이언트가 붙는 서버**로 돈다. DBMS 내부(저장 엔진, 장애 복구, 동시성, 트랜잭션)를 직접 만들며 배우려고 시작한 프로젝트이고, 설계부터 회고까지 모든 과정을 [`docs/`](docs/)에 한국어로 남겼다.

**비유**: SQLite는 계산대가 하나인 가게다. 한 손님이 계산을 마칠 때까지 다음 손님이 기다린다. Oakdb는 손님마다 장바구니를 따로 채우게 하고, 계산대 앞에 모인 손님을 한 번에 계산한다(그룹 커밋). 같은 물건을 두 사람이 동시에 집었으면 먼저 계산한 사람이 가져간다.

## SQLite와 무엇이 다른가

| | SQLite | Oakdb |
|---|---|---|
| 저장 구조 | B+Tree, 4KB 페이지 | 같음. 페이지 형식도 SQLite를 따르되 페이지마다 CRC-32C 체크섬을 더함 ([ADR 0008](docs/adr/0008-follow-sqlite-page-format.md)). 파일 호환은 없음 |
| 동시 쓰기 | 쓰기 트랜잭션은 한 번에 하나 | 트랜잭션은 동시에 돌고 커밋만 한 줄로. 같은 키를 쓰면 **먼저 커밋한 쪽이 이김**(first-committer-wins), 격리 수준은 **스냅샷 격리** ([ADR 0006](docs/adr/0006-parallel-transactions-serialized-commit.md)) |
| 디스크 기록 | 커밋마다 sync | 줄 선 커밋을 모아 sync 한 번 (그룹 커밋, [ADR 0007](docs/adr/0007-redo-only-page-image-wal.md)) |
| 쓰는 방법 | 프로그램에 넣는 라이브러리 | 라이브러리 + **네트워크 서버**(자체 바이너리 통신 규칙 [`docs/protocol.md`](docs/protocol.md))와 CLI ([ADR 0005](docs/adr/0005-differentiators-concurrent-writers-and-network-server.md)) |
| SQL | 거의 전부 | 표 하나 단위의 기본 문장만 (아래 "알려진 한계") |

## 크레이트

| 크레이트 | 하는 일 |
|---|---|
| [`oakdb`](crates/oakdb) | 저장 엔진: B+Tree, WAL, 체크포인트, 트랜잭션, 그룹 커밋 |
| [`oakdb-sql`](crates/oakdb-sql) | SQL을 엔진의 키·값 호출로 바꾸는 층 |
| [`oakdb-server`](crates/oakdb-server) | 서버, 통신 규칙, CLI. 실행 파일 이름은 `oakdb` |
| [`oakdb-history`](crates/oakdb-history) | 트랜잭션 이력에서 스냅샷 격리 위반을 찾는 검사기 |
| [`oakdb-bench`](crates/oakdb-bench) | 벤치마크 도구 (SQLite 비교 포함) |

## 빌드와 테스트

Rust 1.89 이상. macOS와 Linux에서 돈다(Windows는 범위 밖).

| 하는 일 | 명령 |
|---|---|
| 빌드 (서버 실행 파일 포함) | `cargo build --release` |
| 워크스페이스 테스트 | `cargo test --all` |
| 기본 서식·린트 검사 | `cargo fmt --all --check` 그리고 `cargo clippy --all-targets -- -D warnings` |
| 심은 버그를 검사기가 찾는지 | `cargo test -p oakdb --features planted-bugs --test planted_bugs` |

GitHub Actions는 push와 PR마다 x86-64 Linux, ARM64 Linux, ARM64 macOS에서 서식 검사, clippy, 워크스페이스·심은 버그 테스트, 심을 버그 패턴 검사, 네트워크 벤치마크 스모크 테스트를 돌린다. 같은 환경에서 loom으로 클라이언트 2개와 스레드 선점 최대 2회의 커밋 대기열 모형을 검증한다. [CI 워크플로](.github/workflows/ci.yml)

## 엔진을 라이브러리로 쓰기

crates.io에는 올리지 않았다. 저장소를 받아 경로로 의존한다: `oakdb = { path = "<Oakdb 저장소>/crates/oakdb" }`.

```rust
use oakdb::{Db, Error};

fn main() -> oakdb::Result<()> {
    // 디렉터리가 없으면 빈 DB를 만든다.
    let db = Db::open("/tmp/oakdb-example")?;

    // 쓰기: 트랜잭션 안에 모았다가 commit 한 번에 반영한다.
    let mut txn = db.begin();
    txn.put(b"apple", b"red")?;
    txn.put(b"banana", b"yellow")?;
    txn.commit()?; // Ok가 돌아오면 정전이 나도 남는다

    // 읽기: 시작 순간의 스냅샷을 본다.
    let txn = db.begin();
    assert_eq!(txn.get(b"apple")?, Some(b"red".to_vec()));
    for entry in txn.scan("a".."c") {
        let (key, value) = entry?;
        println!("{} = {}", String::from_utf8_lossy(&key), String::from_utf8_lossy(&value));
    }
    txn.rollback();

    // 같은 키를 동시에 쓰면 먼저 커밋한 쪽이 이긴다.
    let mut a = db.begin();
    let mut b = db.begin();
    a.put(b"apple", b"green")?;
    b.put(b"apple", b"blue")?;
    a.commit()?;
    assert!(matches!(b.commit(), Err(Error::Conflict { .. })));

    db.close()
}
```

출력은 `apple = red`, `banana = yellow` 두 줄이다. `Db`는 여러 스레드가 나눠 쓸 수 있고, `.await` 너머나 다른 스레드로 트랜잭션을 옮기려면 `Arc<Db>`에서 `begin_owned()`를 쓴다.

## 서버와 CLI

```sh
# 서버: 데이터 디렉터리는 없으면 만든다. 기본 포트 7878, 127.0.0.1에서만 받는다.
target/release/oakdb serve --data ./mydb

# 다른 터미널에서 CLI로 접속. 문장은 `;`로 끝나고 `\q`로 나간다.
target/release/oakdb cli
```

```text
CREATE TABLE fruit (id INTEGER PRIMARY KEY, name TEXT);
OK
INSERT INTO fruit VALUES (1, 'apple'), (2, 'banana');
INSERT 2
SELECT * FROM fruit WHERE id >= 1;
 id | name
----+--------
  1 | apple
  2 | banana
(2 rows)
```

자주 쓰는 옵션은 아래 표에 있다. 전체 목록은 `target/release/oakdb --help`로 확인한다.

| 옵션 | 뜻 | 기본값 |
|---|---|---|
| `--data <dir>` | DB 디렉터리 (필수) | — |
| `--port <n>` | TCP 포트, 0이면 빈 포트 아무거나 | 7878 |
| `--allow <ip 또는 cidr>` | 이 IPv4 주소·대역의 접속을 받음. 여러 번 쓸 수 있고 루프백은 항상 허용. 루프백 밖 항목이 있으면 `0.0.0.0`에서 듣고, 그 외에는 `127.0.0.1`에서 들음 | 없음 (루프백만) |
| `--allow-file <file>` | 위와 같은 목록을 파일에서, 한 줄에 하나 | — |
| `--io thread\|async` | 접속마다 스레드 하나, 또는 tokio 일꾼 몇 개가 작업으로 처리 | `thread` |
| `--async-workers <n>` | `--io async`의 일꾼 스레드 수 | CPU 코어 수 |
| `--max-connections <n>` | 동시에 받는 접속 수 | 512 |
| `--idle-in-transaction-timeout <s>` | 트랜잭션 안에서 다음 문장을 이만큼 기다리면 롤백하고 끊음 | 60 |
| `--shutdown-grace <s>` | 종료 때 열린 트랜잭션에 주는 시간 | 10 |
| `cli --host <host> --port <n>` | CLI가 붙을 서버 | 127.0.0.1, 7878 |

- **종료**: SIGINT(Ctrl-C)나 SIGTERM을 받으면 새 접속을 막고, 돌던 문장에 답하고, 체크포인트를 한 뒤 끝난다. 두 번 보내면 바로 멈춘다.
- 예를 들어 `target/release/oakdb serve --data ./mydb --port 7979 --io async --allow 192.168.0.0/24`는 `0.0.0.0:7979`에서 듣고, 루프백과 `192.168.0.x`만 받는다.

## 보장

| 약속 | 쉬운 말 | 근거 |
|---|---|---|
| **스냅샷 격리** | 트랜잭션은 시작 순간의 DB 사진을 읽는다. 같은 키를 동시에 쓰면 늦게 커밋한 쪽이 `Conflict`로 실패하고 아무것도 쓰지 않는다. **write skew는 허용한다**: 서로 다른 키를 읽고 써서 규칙("당직은 한 명 이상")이 깨지는 것은 막지 않는다. 직렬화 가능(serializable) 격리가 아니다 | [ADR 0006](docs/adr/0006-parallel-transactions-serialized-commit.md), [`CONTEXT.md`](CONTEXT.md) |
| **응답한 커밋은 정전에도 남는다** | `commit()`이 `Ok`를 돌려준 뒤에는 전원이 나가도 사라지지 않는다. 응답 전의 커밋은 통째로 있거나 통째로 없다 | [ADR 0007](docs/adr/0007-redo-only-page-image-wal.md) (그룹 커밋, redo 전용 WAL) |
| **macOS와 Linux에서 같은 약속** | 디스크에 확실히 쓰는 방법(macOS `F_FULLFSYNC`, Linux `fsync`/`fdatasync`)만 파일 I/O 한곳에서 갈린다. CI가 두 OS에서 같은 테스트를 돌린다 | [ADR 0003](docs/adr/0003-support-macos-and-linux.md) |
| **sync가 실패하면 엔진이 멈춘다** | 디스크가 "못 썼다"고 답하면 재시도하지 않는다. 그 커밋은 `OutcomeUnknown`, 그 뒤 모든 요청은 `Stopped`. 다시 열면 풀리고, 그 커밋은 통째로 있거나 통째로 없다 | [ADR 0007](docs/adr/0007-redo-only-page-image-wal.md), [실험 0011](docs/experiments/0011-disk-failure.md) |
| **허용 목록은 인증이 아니다** | `--allow`는 "어디서 왔나"만 본다. 같은 네트워크에서는 주소를 흉내 낼 수 있고, 통신은 암호화되지 않으며, 허용된 클라이언트는 모든 표를 읽고 고칠 수 있다. 믿을 수 있는 네트워크에만 연다 | [`docs/protocol.md`](docs/protocol.md) 7절 |

## 알려진 한계

| 한계 | 무엇 | 근거 |
|---|---|---|
| **DB는 RAM에 들어가야 한다** | 열 때 데이터 파일의 모든 페이지를 메모리에 올리고, 닫을 때까지 디스크에서 다시 읽지 않는다. 페이지 캐시가 없다 | [ADR 0011](docs/adr/0011-whole-database-in-memory.md) |
| **DB가 클수록 다시 열기 시간이 늘어난다** | 열기가 데이터 파일 전체를 읽는다. Mac M3에서 10MiB 36ms, 1GiB 318ms, 4GiB 2.6초, Linux 러너 1GiB 550ms ([벤치마크 0020](docs/benchmarks/0020-tree-clone-cost.md) H5). 목표는 **Mac에서 벤치마크 0020 방식으로 4GiB를 5초 안에** 다시 여는 것이다. 조각 트리 적용 후 같은 부팅에서 파일 캐시의 도움을 받아 잰 12회 중앙값은 3.56초(2.99~4.07초)다. 이 조건에서 5초를 넘으면 페이지 캐시 설계를 시작한다 | [#154](https://github.com/InryeolChoi/Oakdb/issues/154), [ADR 0011](docs/adr/0011-whole-database-in-memory.md) |
| **SQL 범위** | 표 하나 단위의 `CREATE TABLE`(기본 키 필수), `INSERT`, `SELECT ... WHERE`(기본 키 조회·범위·단순 조건), `UPDATE`, `DELETE`, `BEGIN`/`COMMIT`/`ROLLBACK`. 열 타입은 `INTEGER`, `TEXT`, `BLOB`이고 값은 `NULL`일 수 있다. 지원하지 않는 SQL은 분명한 오류를 낸다 | 스펙 [#12](https://github.com/InryeolChoi/Oakdb/issues/12) |
| **범위 밖** | JOIN, 보조 인덱스, 집계 함수, 서브쿼리, 직렬화 가능 격리, 복제·분산, PostgreSQL 통신 규칙 호환, 사용자 인증과 권한, document·vector 모델, Windows | 스펙 #12 |

## 숫자로 본 Oakdb

모든 숫자는 근거 문서에서 그대로 옮겼다. "Mac M3"는 Apple M3 8코어, macOS 27.0.1, 내장 SSD(APFS, `F_FULLFSYNC`)이고, "러너"는 GitHub Actions의 공유 기계다(방향만 본다).

### 벤치마크

| 무엇 | 결과 | 기계 | 근거 |
|---|---|---|---|
| 16스레드 동시 쓰기, Oakdb ÷ SQLite (스레드마다 연결, WAL + `synchronous=FULL`, `fullfsync=1`, `checkpoint_fullfsync=1`) | **6.91배** (448.6 → 3,100.5 커밋/초, 95% CI [6.65, 7.33]) | Mac M3 | [0010](docs/benchmarks/0010-concurrent-writes.md) H1 |
| 같은 비교, SQLite 연결 하나를 `Mutex`로 나눠 씀 | **7.06배** (437.9 → 3,089.5, CI [6.70, 7.40]) | Mac M3 | 0010 H1 |
| 그룹 커밋 켬 ÷ 끔, 16스레드 | **8.39배** (385.5 → 3,234.7, CI [8.18, 9.28]) | Mac M3 | 0010 H2 |
| 같은 두 비교, 16스레드 | Oakdb ÷ SQLite **3.2배**, 켬 ÷ 끔 **6.6배** | Ubuntu 러너 | 0010 |
| 네트워크 64클라이언트 자동 커밋 INSERT, Oakdb ÷ SQLite (같은 서버 뒤) | **21.1배** (474 → 10,005 요청/초, CI [20.5, 21.8]) | Mac M3 | [0013](docs/benchmarks/0013-network-clients.md) H4 |
| 네트워크에서 그룹 커밋: 1명 → 64명 | **26.2배** (416 → 10,890 요청/초) | Mac M3 | 0013 H2 |
| 접속 64 → 512에서 읽기 처리량 | **0.969배** (196,884 → 190,839/초). 512 접속까지 스레드가 병목이 아님 | Mac M3 | 0013 H3 |
| 조각 벡터 트리 뒤 초당 커밋, 1GiB DB 1스레드 | 282 → **5,129** (러너가 달라 sync도 322 → 141µs로 줄었음) | Linux 러너 | [0021](docs/benchmarks/0021-chunked-tree.md) |
| 같은 변경, 4GiB DB 1스레드 | 135 → **332** (2.5배) | Mac M3 | 0021 |

1스레드에서는 Linux 러너의 SQLite가 2.3배 빠르다(커밋 스레드로 넘기는 왕복 비용, 0010). 그룹 커밋은 기다리는 사람이 있어야 이득이다.

### 장애 실험

정전 실험은 가짜 디스크(`SimFs`)로 sync 안 된 쓰기를 시드에 따라 잃거나 찢어서 낸다. OS와 무관하고, 회귀 테스트는 CI에서 두 OS 모두 돈다.

| 실험 | 결과 | 근거 |
|---|---|---|
| WAL 뒤 무작위 정전 (release, 시드 10,000~109,999) | **100,000 / 100,000** 약속 지킴. 응답한 커밋 사라짐 0 | [0009](docs/experiments/0009-power-cuts-with-the-wal.md) |
| 체크포인트를 섞은 정전 (시드 0~99,999) + 모든 정전 시점 훑기 | **100,000 / 100,000**, 깨지는 시점 **0** | [0010](docs/experiments/0010-power-cuts-with-checkpoints.md) |
| 전원은 켜진 채 디스크 실패 (커밋·체크포인트·열기의 모든 디스크 연산에서 한 번씩) | 약속 깨짐 **0** | [0011](docs/experiments/0011-disk-failure.md) |
| 이력 검사기: 정상 엔진 / 일부러 심은 버그 | 위반 **0** (write skew는 매번 수백 개, 허용) / 버그 모두 정해진 이름으로 잡힘 | [0016](docs/experiments/0016-history-checker.md) |
| 트랜잭션 중 서버 `kill -9` (실제 디스크, 20라운드) | 응답받은 커밋 25,596개 모두 남음, 반쪽 트랜잭션 **0** | [0019](docs/experiments/0019-multi-client-transactions.md) (Mac M3) |
| `oakdb.wal.cut`에 붙이다 정전 (14곳 × 시드 2,000) | 28,000번 중 조각을 잃은 적 **0**, 찢긴 조각을 온전하다고 읽은 적 **0** | [0032](docs/experiments/0032-wal-cut-crash.md) |

## 운영 메모: `oakdb.wal.cut`

DB 디렉터리에는 `oakdb.data`(데이터 파일), `oakdb.wal`(WAL), 그리고 가끔 `oakdb.wal.cut`이 있다. cut 파일은 **분실물 상자**다. 열 때 WAL을 다시 적용하다 체크섬이 깨진 곳에서 멈추는데, 그 뒤의 바이트를 버리지 않고 여기에 덧붙여 둔다.

| 질문 | 답 |
|---|---|
| 무엇이 들었나 | 열기가 WAL에서 잘라 낸 꼬리. 조각마다 64바이트 머리말(붙인 시각, 잘라 낸 WAL의 회차·소금, 위치, 길이, crc)이 붙는다. 엔진은 이 파일을 **읽지 않고** 덧붙이기만 한다 |
| 언제 자라나 | **정전이나 WAL 손상 뒤 열 때만.** 평소의 닫기·열기에서는 자라지 않는다. 정전이면 열기 한 번에 많아야 묶음 하나 + 64바이트(응답한 커밋 없음). WAL 중간 손상이면 그 뒤 전부, 많으면 4MiB + 묶음 하나 + 64바이트(응답한 커밋이 들 수 있음). 같은 꼬리가 두 번 붙을 수도 있다 |
| 지워도 되나 | **DB가 닫혀 있으면 언제든.** 열려 있는 동안에는 지우지 않는다 |
| 지운 값 | 지운 키의 값 바이트가 남을 수 있다. "지운 바이트를 0으로 덮기" 약속은 이 파일에 미치지 않는다 |
| 크기 상한 | 없다. 계속 커지면 정전이나 디스크 손상이 잦다는 신호이니 디스크를 먼저 본다 |

조각을 보려면 (DB가 열려 있어도 읽기만 하니 안전하다):

```sh
cargo run -p oakdb --example cut_pieces -- ./mydb
```

```text
./mydb/oakdb.wal.cut: 412 bytes
at	kind	time	checkpoint	salt	wal_offset	bytes
0	unlabelled	-	-	-	-	50
50	torn	1800000000	0	0x0000000000001234	4182	40 of 100
154	piece	1800000000	0	0x0000000000001234	4182	100
318	piece	1800000060	2	0x0000000000005678	36	30
(each piece and torn piece also has a 64-byte header)
```

`piece`는 온전한 조각, `torn`은 붙이다 정전이 난 조각, `unlabelled`는 머리말이 없는 바이트(머리말 도입 전의 옛 꼬리 등)다. 위 출력은 [`cut_encode.py`](docs/experiments/scripts/cut_encode.py)로 만든 예시 파일이다. 자세한 것은 [설계 0043](docs/design/0043-wal-cut-header.md)과 ADR 0007의 #124 구현 메모.

## 문서 지도

기능별 설계·실험·벤치마크·회고와 A/B 근거는 [v1 문서 지도](docs/README.md)에서 찾아볼 수 있다.

| 어디 | 무엇 |
|---|---|
| [`CONTEXT.md`](CONTEXT.md) | 용어집. 문서·코드·이슈가 같은 개념을 같은 말로 부르도록 |
| [`docs/adr/`](docs/adr/) | 되돌리기 어려운 결정과 그 이유 (언어, 범위, 동시성, WAL, 메모리 등) |
| [`docs/design/`](docs/design/) | 기능마다 선택지와 trade-off, 고른 것 |
| [`docs/experiments/`](docs/experiments/) | 장애 실험(정전, 디스크 실패, 서버 죽이기)과 A/B 실험 |
| [`docs/benchmarks/`](docs/benchmarks/) | 벤치마크 결과, 원자료(`data/`), 그림(`img/`) |
| [`docs/retros/`](docs/retros/) | 기능마다 배운 것 |
| [`docs/learning/`](docs/learning/) | 개념 설명 (B-tree와 LSM, Rust와 페이지, DB 그림책) |
| [`docs/research/`](docs/research/) | 시작 전 조사 (엔진 trade-off, SQLite의 빈틈, 동시 쓰기, 복구) |
| [`docs/protocol.md`](docs/protocol.md) | 서버와 클라이언트의 바이너리 통신 규칙 |

**만드는 방식**: 기능마다 네 단계를 거친다. ① 설계: 선택지와 trade-off를 쉬운 말로 펼치고 사람이 고른다(되돌리기 어려우면 ADR). ② 구현: AI가 테스트부터 쓴다. ③ 검증: 코드 리뷰, 장애 실험, 벤치마크(성능 주장은 A/A 대조군을 둔 A/B 검정). ④ 회고. 티켓마다 브랜치와 PR을 따로 두고, 두 OS의 CI가 통과해야 머지한다.
