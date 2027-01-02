# OakDB 학습 노트

OakDB v1을 교재로 데이터베이스와 CS를 배운다. 목표는 프로젝트를 고치는 것이 아니라 이해하는 것이다.

| 파일 | 내용 |
|---|---|
| [analysis.md](analysis.md) | 코드베이스 분석 8항목 |
| [curriculum.md](curriculum.md) | 8일 커리큘럼 (교재 절, 시간 배분, 완료 기준) |
| [log.md](log.md) | 진도, 내 답변, 피드백 |
| [blog-notes.md](blog-notes.md) | 블로그 글감 |
| `labs/` | 실험 코드와 결과 (필요할 때 만듦) |
| [notebook.html](notebook.html) | 학습 노트: 다룬 개념과 내가 물은 것 |
| [blog/01-sql-to-disk.md](blog/01-sql-to-disk.md) | 블로그 1편 초안 |
| [blog/02-inside-a-page.md](blog/02-inside-a-page.md) | 블로그 2편 초안: 페이지 안, Rust 문법 |
| [blog/03-btree-and-my-page.md](blog/03-btree-and-my-page.md) | 블로그 3편 초안: 범위 조회, 삭제, 직접 만든 페이지 |
| [blog/04-wal-commit-recover.md](blog/04-wal-commit-recover.md) | 블로그 4편: WAL, commit과 recover 직접 만들기 |
| [blog/05-transactions-isolation.md](blog/05-transactions-isolation.md) | 블로그 5편 초안: 스냅샷 격리, write skew, PostgreSQL 비교 |
| [blog/06-group-commit.md](blog/06-group-commit.md) | 블로그 6편 초안: 그룹 커밋 |
| [labs/d8/find.sh](labs/d8/find.sh) | `id`로 찾기와 `name`으로 찾기의 시간 비교 |
| [blog/07-find-and-retrospective.md](blog/07-find-and-retrospective.md) | 블로그 7편 초안: 찾기 시간, 없는 기능, 회고 |
| [images/](images/) | 블로그에 넣은 실험 화면 |
| [labs/d2/page.cpp](labs/d2/page.cpp) | 직접 작성한 256바이트 slotted page (선언 `page.hpp`, 실행 `main.cpp`) |
| [labs/d4/wal.cpp](labs/d4/wal.cpp) | 직접 작성한 `commit`·`recover` |
| [labs/d4/crash.sh](labs/d4/crash.sh) | 커밋 중에 `kill -9`를 보내는 실험 |
| [serve.rs](serve.rs) | 학습 노트(/)와 그림책(/guide)을 localhost로 띄우기 |

## 학습 지도 (12/24 ~ 12/31, 약 21시간)

```text
D1 지도
 └─ 저장    D2 페이지 ─► D3 B+Tree
 └─ 내구성  D4 WAL ─► D5 체크포인트·복구
 └─ 동시성  D6 트랜잭션·격리 ─► D7 그룹 커밋
 └─ 바깥층  D8 SQL·서버
 └─ 정리    D9 설명·면접·블로그·회고
```

아래층부터 쌓는다. WAL은 페이지를 통째로 담고, 스냅샷은 트리 위에서 동작한다. 날짜별 내용은 [curriculum.md](curriculum.md)에 있다.

## 학습자

42서울 C/C++, Java 주력, Rust는 초보. Database System Concepts 7판을 작년에 14장까지 공부했다.

**지금 확실히 기억하는 것은 셋뿐이다:** 기본 SQL 작성, DB가 B+Tree를 쓴다는 사실, 트랜잭션은 연산 묶음이고 커밋·롤백이 된다는 사실. 읽은 장이라고 해서 안다고 가정하지 않는다.

잘 맞았던 방식: 운영체제 공룡책 스터디를 프로그래밍 과제와 엮어 공부한 것.

## 개념 하나를 배우는 순서

| # | 단계 | 하는 일 |
|---|---|---|
| 1 | 문제 | 이 기술이 없으면 무엇이 곤란한가, 왜 나왔나 |
| 2 | 그림 | 그림책과 일상 비유 |
| 3 | 쉬운 이론 | 비유 다음에 용어 |
| 4 | OakDB | 실제 코드에서 확인 |
| 5 | 손으로 | 예상 → 실험. 도움이 될 때만 작은 구현 |
| 6 | 교재 | 빈 곳을 메우고 일반 DB와 비교 |
| 7 | 설명 | 내 말로 답하고 피드백 |

이론과 실습을 따로 몰아서 하지 않는다. 필요한 단계를 한 개념 안에서 잇는다. 7번 설명은 하고 싶을 때 한다.

## 학습 방식: 대화는 CLI, 자료는 그림책

```sh
rustc -O study/serve.rs -o study/serve && ./study/serve     # http://127.0.0.1:8765
```

| 곳 | 담는 것 |
|---|---|
| CLI | 짧은 설명과 질의응답. 한 번에 개념 하나, 5~15줄 |
| 학습 노트 (`study/notebook.html`) | 이론, 그림, 데이터 흐름, 코드 설명, 비교표, OakDB와의 연결, 실험 절차와 결과, 교재 절, 새로 이해한 것 |

- 학습 노트는 진도와 질문에 맞춰 조금씩 채운다. 기존 그림책은 읽기만 한다. 파일이 바뀌면 열린 화면이 스스로 갱신된다.
- 전문 용어보다 배경과 풀려는 문제를 먼저 설명한다.
- 퀴즈를 먼저 내거나 진도를 강제하지 않는다. 궁금한 것을 자유롭게 묻는다.
- 커리큘럼의 완료 기준은 스스로 확인하는 목록이다. 다음으로 넘어갈지는 내가 정한다.
- 별도의 자료 개발 프로젝트는 하지 않는다. 그림책의 기존 모양을 그대로 쓴다.

## 원칙

1. 파일, 함수, 줄 번호를 근거로 대고, 구체적인 값으로 설명한다.
2. 구현되지 않은 것은 "없다"고 말한다.
3. 모자란 CS 지식과 Rust 문법은 그 자리에서 보충한다.
4. OakDB 소스는 고치지 않는다. `study/`만 고친다.
5. 실습 코드는 내가 쓴다. AI는 명세와 리뷰를 맡는다.
6. 계획한 시간을 넘기지 않는다. 밀리면 선택 내용부터 뺀다.
