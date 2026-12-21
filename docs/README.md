# Oakdb v1 문서 지도

기능마다 설계 결정과 검증 결과, 그때 배운 점을 함께 읽을 수 있게 모았다. 사용자 스토리별 테스트는 [v1 스펙 #12](https://github.com/InryeolChoi/Oakdb/issues/12)에 연결했다. 용어와 통신 형식은 [용어집](../CONTEXT.md)과 [통신 규칙](protocol.md)에서 확인할 수 있다.

**측정과 A/B** 열은 정식 성능 비교, 참고 수치, 성능 A/B가 비해당인 이유를 출처와 함께 보여 준다. 장애 실험의 전후 결과는 해당 장애에서 확인한 동작의 근거다. 표의 `—`는 그 기능에 연결할 별도 문서를 확인하지 못한 칸이다. 모든 기록을 종류별로 보려면 [ADR](adr/), [설계](design/), [장애 실험](experiments/), [벤치마크](benchmarks/), [회고](retros/)로 들어가면 된다.

## 기반과 저장 엔진

| 기능 | 설계·ADR | 실험 | 벤치마크 | 회고 | 측정과 A/B |
|---|---|---|---|---|---|
| 한 페이지 저장과 디스크 기록 | [설계 0001](design/0001-single-page-storage.md) | [실험 0001](experiments/0001-single-page-storage.md) · [실험 0002](experiments/0002-ab-commit-sync.md) | [측정 0001](benchmarks/0001-single-page-baseline.md) | [회고 0001](retros/0001-single-page-storage.md) | sync 방식 비교 [PR #40][p40] · Linux 측정 [PR #42][p42] |
| 삭제와 덮어쓰기 | [설계 0002](design/0002-delete-and-overwrite.md) | [실험 0003](experiments/0003-deleted-bytes-on-disk.md) | [측정 0002](benchmarks/0002-delete-and-overwrite.md) | [회고 0002](retros/0002-delete-and-overwrite.md) | 전후 비교 [PR #44][p44] |
| 첫 분할과 2층 트리 | [설계 0003](design/0003-first-split.md) | [실험 0004](experiments/0004-crash-in-a-multi-page-commit.md) | [측정 0003](benchmarks/0003-two-level-tree.md) | [회고 0003](retros/0003-first-split.md) | 전후 비교 [PR #46][p46] |
| 여러 층 트리와 메모리 모델 비교 | [설계 0004](design/0004-multi-level-tree.md) | [실험 0004](experiments/0004-crash-in-a-multi-page-commit.md) | — | [회고 0004](retros/0004-multi-level-tree.md) | 비해당 · 모델 정확성 검증에 성능 주장 없음 [PR #47][p47] |
| 범위 조회 | [설계 0005](design/0005-range-scan.md) | — | [측정 0005](benchmarks/0005-range-scan.md) | [회고 0005](retros/0005-range-scan.md) | 성능 주장 없이 조회 경로의 비용을 비교 [PR #48][p48] |
| 큰 값과 빈 페이지 재사용 | [설계 0006](design/0006-overflow.md) | [실험 0005](experiments/0005-crash-with-overflow-pages.md) | [측정 0006](benchmarks/0006-long-values.md) | [회고 0006](retros/0006-overflow.md) | 성능 주장 없이 구조 변경 비용을 비교 [PR #50][p50] |
| 페이지 체크섬 | [설계 0007](design/0007-page-checksum.md) | [실험 0006](experiments/0006-damaged-pages.md) | [측정 0007](benchmarks/0007-page-checksum.md) | [회고 0007](retros/0007-page-checksum.md) | 체크섬 비용 비교 [PR #51][p51] |
| 가짜 파일시스템 | [설계 0008](design/0008-sim-fs.md) | [실험 0007](experiments/0007-missing-syncs.md) | — | [회고 0008](retros/0008-sim-fs.md) | 비해당 · 장애 모형과 파일시스템 계약 검증 [PR #52][p52] |

## 정전과 복구

| 기능 | 설계·ADR | 실험 | 벤치마크 | 회고 | 측정과 A/B |
|---|---|---|---|---|---|
| 시드로 재현하는 정전 | [설계 0009](design/0009-crash-experiment.md) | [실험 0008](experiments/0008-power-cuts.md) | — | [회고 0009](retros/0009-crash-experiment.md) | 비해당 · 정전 뒤 상태의 정확성 검증 [PR #53][p53] |
| WAL 쓰기와 재생 | [설계 0010](design/0010-wal.md) | [실험 0009](experiments/0009-power-cuts-with-the-wal.md) | — | [회고 0010](retros/0010-wal.md) | 커밋 시간 비교는 실험 0009와 [PR #54][p54] |
| 체크포인트와 교대 메타 슬롯 | [설계 0011](design/0011-checkpoint.md) | [실험 0010](experiments/0010-power-cuts-with-checkpoints.md) | — | [회고 0011](retros/0011-checkpoint.md) | 재시작과 커밋 비교는 실험 0010과 [PR #55][p55] |
| 디스크 기록 실패 | [설계 0012](design/0012-disk-failure.md) | [실험 0011](experiments/0011-disk-failure.md) | — | [회고 0012](retros/0012-disk-failure.md) | 성능 주장 없이 커밋 시간 전후를 비교 [PR #57][p57] |
| 길이만 남는 쓰기 | [설계 0013](design/0013-length-only-writes.md) | [실험 0012](experiments/0012-length-only-writes.md) | — | [회고 0013](retros/0013-length-only-writes.md) | 비해당 · 실패 모형 확장 [PR #58][p58] |
| 같은 부팅에서 다시 열기 | [설계 0014](design/0014-same-boot-cache.md) | [실험 0013](experiments/0013-same-boot-cache.md) | — | [회고 0014](retros/0014-same-boot-cache.md) | 다시 열기 시간 비교 [PR #60][p60] |
| WAL 꼬리와 옛 블록 | [설계 0039](design/0039-stale-wal-tail.md) | [실험 0031](experiments/0031-stale-wal-tail.md) | — | [회고 0037](retros/0037-wal-salt.md) | 비해당 · 장애 모형과 재현 [PR #135][p135]. 후속 수정은 회고 0037 |
| WAL의 DB id와 소금 | [설계 0040](design/0040-wal-salt.md) | [실험 0031](experiments/0031-stale-wal-tail.md) | — | [회고 0037](retros/0037-wal-salt.md) | 비해당 · 복구 정확성 검증. 실험 0031의 마지막 7절에 수정 후 재검증 [PR #144][p144] |
| 지운 짧은 값 덮기 | [설계 0042](design/0042-zero-deleted-cells.md) | [실험 0003](experiments/0003-deleted-bytes-on-disk.md) | [측정 0022](benchmarks/0022-zero-deleted-cells.md) | [회고 0039](retros/0039-zero-deleted-cells.md) | 0 덮기의 CPU 비용 비교 [PR #151][p151]. 실험 0003은 앞선 배경 |
| WAL cut 조각 머리말 | [설계 0043](design/0043-wal-cut-header.md) | [실험 0032](experiments/0032-wal-cut-crash.md) | — | [회고 0040](retros/0040-wal-cut-header.md) | 비해당 · 정전·손상 뒤 열기 경로, 성능 주장 없음 [PR #150][p150] |

## 트랜잭션과 메모리

| 기능 | 설계·ADR | 실험 | 벤치마크 | 회고 | 측정과 A/B |
|---|---|---|---|---|---|
| 스냅샷 읽기 | [설계 0015](design/0015-snapshot-reads.md) | — | — | [회고 0015](retros/0015-snapshot-reads.md) | 비해당 · 스냅샷 자체는 성능 주장 없음 [PR #61][p61] |
| 같은 키의 쓰기 충돌 | [설계 0016](design/0016-write-conflicts.md) | — | — | [회고 0016](retros/0016-write-conflicts.md) | 충돌 기록 관리 비용 비교 [PR #63][p63] |
| 커밋 스레드와 병렬 실행 | [설계 0018](design/0018-commit-thread.md) | — | — | [회고 0018](retros/0018-commit-thread.md) | 경합 중 조회와 커밋 시간 비교는 회고 0018 |
| 그룹 커밋 | [설계 0021](design/0021-group-commit.md) | [실험 0015](experiments/0015-group-commit.md) | [측정 0010](benchmarks/0010-concurrent-writes.md) | [회고 0021](retros/0021-group-commit.md) | 초기 A/B와 A/A는 실험 0015, 켬·끔 비교는 벤치마크 0010 |
| 이력 검사기와 loom | [설계 0024](design/0024-concurrency-verification.md) | [실험 0016](experiments/0016-history-checker.md) · [실험 0017](experiments/0017-loom.md) | — | [회고 0024](retros/0024-concurrency-verification.md) | 비해당 · 이상 이력과 대기열 정확성 검증, 처리량은 별도 측정 [PR #79][p79] |
| SQLite 대비 동시 쓰기 | [설계 0026](design/0026-concurrent-write-benchmark.md) | — | [측정 0010](benchmarks/0010-concurrent-writes.md) | [회고 0026](retros/0026-concurrent-write-benchmark.md) | 동시 쓰기 비교와 A/A는 벤치마크 0010 |
| 그룹 커밋 묶음 상한 | [ADR 0007](adr/0007-redo-only-page-image-wal.md) | — | [측정 0019](benchmarks/0019-max-batch.md) | [회고 0044](retros/0044-group-commit-batch-limit.md) | 상한별 처리량 비교와 A/A [PR #136][p136] |
| 트리 복제 비용과 조각 벡터 | [ADR 0011](adr/0011-whole-database-in-memory.md) · [설계 0041](design/0041-chunked-tree.md) | — | [측정 0020](benchmarks/0020-tree-clone-cost.md) · [측정 0021](benchmarks/0021-chunked-tree.md) | [회고 0038](retros/0038-chunked-tree.md) | 0020은 크기별 관측 [PR #137][p137]. 작은 DB의 A/B와 A/A는 0021 |

## SQL

| 기능 | 설계·ADR | 실험 | 벤치마크 | 회고 | 측정과 A/B |
|---|---|---|---|---|---|
| SQL 첫 구현과 행 인코딩 | [설계 0017](design/0017-sql-first-pass.md) | — | — | [회고 0017](retros/0017-sql-first-pass.md) | 비해당 · 문법과 인코딩 구현에 성능 주장 없음 [PR #62][p62] |
| WHERE와 기본 키 범위 | [설계 0019](design/0019-where-and-range-scan.md) | [실험 0014](experiments/0014-ab-point-lookup-as-range-scan.md) | — | [회고 0019](retros/0019-where-and-range-scan.md) | 점 조회와 한 점 범위 조회 비교는 실험 0014 |
| UPDATE와 DELETE | [설계 0022](design/0022-update-and-delete.md) | — | — | [회고 0022](retros/0022-update-and-delete.md) | 비해당 · 문장 동작 검증, 성능 주장 없음 [PR #73][p73] |
| SQL 트랜잭션과 두 단계 INSERT | [설계 0023](design/0023-sql-transactions.md) | [실험 0018](experiments/0018-sql-transactions.md) | [측정 0008](benchmarks/0008-two-phase-insert.md) | [회고 0023](retros/0023-sql-transactions.md) | 성능 주장 없이 대형 INSERT 전후를 참고로 측정 [PR #78][p78] |
| 타입 검사와 오류 코드 | [설계 0027](design/0027-type-checks-and-errors.md) | [실험 0020](experiments/0020-error-bomb.md) | [측정 0011](benchmarks/0011-type-checks-and-errors.md) | [회고 0027](retros/0027-type-checks-and-errors.md) | 성능 주장 없이 조회·INSERT 전후를 참고로 측정 [PR #85][p85] |

## 서버와 클라이언트

| 기능 | 설계·ADR | 실험 | 벤치마크 | 회고 | 측정과 A/B |
|---|---|---|---|---|---|
| 통신 규칙과 CLI | [설계 0020](design/0020-server-first-pass.md) | — | — | [회고 0020](retros/0020-server-first-pass.md) | 비해당 · 첫 연결과 CLI 기능 검증, 처리량은 별도 측정 [PR #68][p68] |
| 접속별 트랜잭션 | [설계 0025](design/0025-multi-client-transactions.md) | [실험 0019](experiments/0019-multi-client-transactions.md) | [측정 0009](benchmarks/0009-session-autocommit-roundtrip.md) | [회고 0025](retros/0025-multi-client-transactions.md) | 비해당 · 세션 격리 검증. 자동 커밋 왕복은 참고 수치 [PR #82][p82] |
| 정상 종료와 시그널 | [설계 0028](design/0028-graceful-shutdown.md) | [실험 0021](experiments/0021-graceful-shutdown.md) | [측정 0012](benchmarks/0012-graceful-shutdown.md) | [회고 0028](retros/0028-graceful-shutdown.md) | 비해당 · 종료 계약 검증. CPU와 재시작은 참고 수치 [PR #84][p84] |
| 네트워크 다중 클라이언트 | [설계 0029](design/0029-network-benchmark.md) | — | [측정 0013](benchmarks/0013-network-clients.md) | [회고 0029](retros/0029-network-benchmark.md) | SQLite와의 비교와 A/A는 벤치마크 0013 |
| 스레드 서버와 async 서버 | [설계 0030](design/0030-async-server-ab.md) | [실험 0023](experiments/0023-async-server-faults.md) | [측정 0014](benchmarks/0014-async-server-ab.md) | [회고 0030](retros/0030-async-server-ab.md) · [회고 0032](retros/0032-slow-clients.md) | 서버 방식 비교와 A/A는 벤치마크 0014. 장애 실험 PR의 성능 A/B는 비해당 [PR #102][p102] |
| 스레드 생성 거절 | [설계 0031](design/0031-thread-spawn-refusal.md) | [실험 0022](experiments/0022-thread-limit.md) | — | [회고 0031](retros/0031-thread-spawn-refusal.md) | 고갈에서 완료 여부를 전후 비교 [PR #98][p98] |
| 느린 클라이언트 | [설계 0032](design/0032-slow-clients.md) | [실험 0024](experiments/0024-slow-clients.md) | — | [회고 0032](retros/0032-slow-clients.md) | 비해당 · 인사·쓰기 시간 제한의 동작 검증 [PR #104][p104] |
| 큰 SELECT와 Linux 비교 | [설계 0033](design/0033-big-select-and-linux-ab.md) | — | [측정 0014](benchmarks/0014-async-server-ab.md) | [회고 0033](retros/0033-big-select-and-linux.md) | 큰 SELECT 옆 점 조회 A/B와 Linux 결과 [PR #107][p107] |
| 큰 문장 분리와 점 조회 | [설계 0034](design/0034-async-offload.md) | [실험 0026](experiments/0026-async-offload-faults.md) | [측정 0015](benchmarks/0015-async-offload.md) · [측정 0016](benchmarks/0016-one-key-without-a-transaction.md) | [회고 0034](retros/0034-async-offload.md) | 지연과 처리량 비교는 벤치마크 0015·0016 |
| 쓰기 진전과 시간 제한 | [설계 0035](design/0035-write-progress.md) | [실험 0027](experiments/0027-write-progress.md) | [측정 0018](benchmarks/0018-write-progress.md) | [회고 0036](retros/0036-write-progress.md) | 점 조회 비교와 A/A는 벤치마크 0018 |
| 큰 결과의 메모리 | [설계 0036](design/0036-big-result-memory.md) | [실험 0025](experiments/0025-big-result-memory.md) | [측정 0017](benchmarks/0017-big-result-memory.md) | [회고 0042](retros/0042-big-result-memory.md) | 메모리 비교와 계측 방법은 벤치마크 0017 |
| macOS async 꼬리 지연 조사 | [설계 0037](design/0037-async-tail-latency.md) | [실험 0028](experiments/0028-async-tail-macos.md) | [측정 0014](benchmarks/0014-async-server-ab.md) | [회고 0035](retros/0035-async-tail.md) | 대조군과 단계별 진단 결과는 실험 0028 |
| 300개 접속 테스트의 대기열 | [설계 0020](design/0020-server-first-pass.md) | [실험 0029](experiments/0029-flaky-300-clients.md) | — | [회고 0043](retros/0043-concurrent-client-test-backlog.md) | 성능 A/B는 비해당 · 흔들리는 테스트의 실패율은 전후 비교 [PR #133][p133] |
| 종료 중 임시 포트 고갈 | [설계 0038](design/0038-shutdown-wake.md) | [실험 0030](experiments/0030-shutdown-wake-port-exhaustion.md) | — | [회고 0041](retros/0041-shutdown-wake-port-exhaustion.md) | 비해당 · 종료 가능 여부를 검증했고 평상시 성능 주장은 없음 [PR #134][p134] |

## 형식·지원 환경과 v1 문서

| 기능 | 설계·ADR | 실험 | 벤치마크 | 회고 | 측정과 A/B |
|---|---|---|---|---|---|
| 데이터 파일 형식 | [ADR 0012](adr/0012-data-file-format.md) | — | — | [회고 0045](retros/0045-v1-evidence-closeout.md#데이터-파일-형식) | 비해당 · 파일 형식 결정 정리 [PR #152][p152] |
| 재시작 4 GiB 목표 | [ADR 0011](adr/0011-whole-database-in-memory.md) | — | [측정 0020](benchmarks/0020-tree-clone-cost.md) · [측정 0021](benchmarks/0021-chunked-tree.md) | [회고 0045](retros/0045-v1-evidence-closeout.md#재시작-시간-목표) | 비해당 · 기존 실측을 바탕으로 목표 문서화 [PR #155][p155] |
| ARM64 Linux CI | [ADR 0003](adr/0003-support-macos-and-linux.md) | — | — | [회고 0045](retros/0045-v1-evidence-closeout.md#arm64-linux-ci) | 비해당 · 테스트 환경 추가 [PR #158][p158] |
| 한·영 README와 마감 기록 | [ADR 0004](adr/0004-btree-kv-engine-with-simple-relational-layer.md) | — | — | [회고 0045](retros/0045-v1-evidence-closeout.md#한영-readme와-마감-기록) | 비해당 · 예제와 기존 측정 정리 [PR #157][p157] |

[p40]: https://github.com/InryeolChoi/Oakdb/pull/40
[p42]: https://github.com/InryeolChoi/Oakdb/pull/42
[p44]: https://github.com/InryeolChoi/Oakdb/pull/44
[p46]: https://github.com/InryeolChoi/Oakdb/pull/46
[p47]: https://github.com/InryeolChoi/Oakdb/pull/47
[p48]: https://github.com/InryeolChoi/Oakdb/pull/48
[p50]: https://github.com/InryeolChoi/Oakdb/pull/50
[p51]: https://github.com/InryeolChoi/Oakdb/pull/51
[p52]: https://github.com/InryeolChoi/Oakdb/pull/52
[p53]: https://github.com/InryeolChoi/Oakdb/pull/53
[p54]: https://github.com/InryeolChoi/Oakdb/pull/54
[p55]: https://github.com/InryeolChoi/Oakdb/pull/55
[p57]: https://github.com/InryeolChoi/Oakdb/pull/57
[p58]: https://github.com/InryeolChoi/Oakdb/pull/58
[p60]: https://github.com/InryeolChoi/Oakdb/pull/60
[p61]: https://github.com/InryeolChoi/Oakdb/pull/61
[p62]: https://github.com/InryeolChoi/Oakdb/pull/62
[p63]: https://github.com/InryeolChoi/Oakdb/pull/63
[p68]: https://github.com/InryeolChoi/Oakdb/pull/68
[p73]: https://github.com/InryeolChoi/Oakdb/pull/73
[p78]: https://github.com/InryeolChoi/Oakdb/pull/78
[p79]: https://github.com/InryeolChoi/Oakdb/pull/79
[p82]: https://github.com/InryeolChoi/Oakdb/pull/82
[p84]: https://github.com/InryeolChoi/Oakdb/pull/84
[p85]: https://github.com/InryeolChoi/Oakdb/pull/85
[p98]: https://github.com/InryeolChoi/Oakdb/pull/98
[p102]: https://github.com/InryeolChoi/Oakdb/pull/102
[p104]: https://github.com/InryeolChoi/Oakdb/pull/104
[p107]: https://github.com/InryeolChoi/Oakdb/pull/107
[p133]: https://github.com/InryeolChoi/Oakdb/pull/133
[p134]: https://github.com/InryeolChoi/Oakdb/pull/134
[p135]: https://github.com/InryeolChoi/Oakdb/pull/135
[p136]: https://github.com/InryeolChoi/Oakdb/pull/136
[p137]: https://github.com/InryeolChoi/Oakdb/pull/137
[p144]: https://github.com/InryeolChoi/Oakdb/pull/144
[p150]: https://github.com/InryeolChoi/Oakdb/pull/150
[p151]: https://github.com/InryeolChoi/Oakdb/pull/151
[p152]: https://github.com/InryeolChoi/Oakdb/pull/152
[p155]: https://github.com/InryeolChoi/Oakdb/pull/155
[p157]: https://github.com/InryeolChoi/Oakdb/pull/157
[p158]: https://github.com/InryeolChoi/Oakdb/pull/158
