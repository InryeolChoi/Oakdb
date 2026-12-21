# 0045. v1에서 구현과 검증의 범위를 함께 기록하기

v1 마감에서 문서에 약속을 적는 일과 그 약속을 어느 환경에서 확인했는지를 따로 정리했다. 이 회고는 이미 병합된 결정과 검증을 대조한 기록이다. [v1 스펙 #12](https://github.com/InryeolChoi/Oakdb/issues/12) · [문서 마감 PR #159](https://github.com/InryeolChoi/Oakdb/pull/159)

## 데이터 파일 형식

파일 형식의 근거가 설계 문서와 코드 주석에 흩어져 있었다. ADR 0012는 메타 슬롯, 리틀 엔디언, 버전과 슬롯의 길이 필드를 한곳에 모았고, 리뷰에서는 버전 변경 이력을 실제 커밋과 맞췄다. 이전 버전은 열 때 거절하는 정책까지 적으니, 실제 사용자 데이터가 생기면 변환이나 호환 읽기를 별도로 결정해야 한다는 점이 드러났다. 이 PR은 형식을 설명했으며 파일 형식 자체는 변경하지 않았다. [ADR 0012](../adr/0012-data-file-format.md) · [PR #152](https://github.com/InryeolChoi/Oakdb/pull/152)

## 재시작 시간 목표

체크포인트로 WAL 재생량을 줄여도, 열기는 데이터 파일을 전부 읽는다. 그래서 크기에 무관한 복구 시간을 약속하는 대신 Mac에서 벤치마크 0020 방식으로 4 GiB를 5초 안에 다시 여는지 보기로 했다. 조각 트리 적용 후 같은 부팅에서 잰 12회의 중앙값은 3.56초, 범위는 2.99~4.07초였다. 파일 캐시가 있는 조건의 결과이며, 콜드 부팅과 Linux 4 GiB는 재지 않았다. 이 조건을 적어야 목표를 다시 확인할 때 같은 것을 재고 있는지 알 수 있다. [ADR 0011](../adr/0011-whole-database-in-memory.md) · [벤치마크 0021](../benchmarks/0021-chunked-tree.md) · [PR #155](https://github.com/InryeolChoi/Oakdb/pull/155)

## ARM64 Linux CI

x86-64 Linux와 ARM64 macOS를 검사해도 ARM64 Linux의 파일 입출력 경로는 직접 검사되지 않는다. ARM64 Linux를 전체 테스트와 loom 매트릭스에 추가했고, 러너 로그에서 실제 호스트를 확인했다. 세 환경의 전체 테스트와 각 26개의 파일 계약 테스트, 각 5개의 loom 테스트를 통과했다. 파일 계약과 제한된 동시성 모형이 보인 범위는 해당 테스트까지이며, 실제 전원 차단과 더 큰 스레드 모형의 근거는 각각 별도 실험에 있다. [ADR 0003](../adr/0003-support-macos-and-linux.md) · [PR #158](https://github.com/InryeolChoi/Oakdb/pull/158) · [CI 로그](https://github.com/InryeolChoi/Oakdb/actions/runs/50643716468)

## 한영 README와 마감 기록

정상 CI가 문서의 예제까지 검사해 주지는 않았다. 최초 검증에서 빌드 뒤 경로 없이 쓴 명령이 실패했고, 루프백 항목만 허용한 경우의 바인딩 설명도 실제와 달랐다. 두 언어 문서를 함께 고친 뒤 라이브러리, 서버·CLI, 허용 목록, WAL 꼬리 예제를 다시 실행했다. 마감에서는 스토리별 근거를 스펙에 붙이고, 기능별 설계·실험·벤치마크·회고는 문서 지도에서 연결했다. 문서를 읽는 사람은 실패율과 처리량, 기능 검증과 성능 A/B 비해당을 각 근거에서 구분해 볼 수 있다. [PR #157](https://github.com/InryeolChoi/Oakdb/pull/157) · [PR #159](https://github.com/InryeolChoi/Oakdb/pull/159) · [v1 문서 지도](../README.md)
