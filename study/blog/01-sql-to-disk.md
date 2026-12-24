# [OakDB 개발 후 공부하기 #1] SQL 한 줄이 디스크에 저장되기까지

## 1. 데이터베이스를 만들었으니 이제 데이터베이스를 공부해 보자

OakDB는 Rust로 만든 작은 데이터베이스다. B+Tree 저장 엔진 위에 단순한 SQL과 네트워크 서버를 얹었다. 코드는 대부분 AI가 썼다. 그래서 v1을 마친 지금, 나는 내 저장소에 있는 코드를 아직 다 설명하지 못한다.

나는 42서울에서 C/C++를 공부했고 지금은 Java를 주력으로 공부한다. Rust는 낯설다. 작년에 *Database System Concepts*(7판)를 14장까지 봤지만, 확실히 기억하는 것은 셋 정도였다.

- 기본 SQL을 쓸 수 있다.
- 데이터베이스는 B+Tree를 쓴다.
- 트랜잭션은 작업의 묶음이고 커밋과 롤백이 된다.

공부 방식은 이렇게 정했다. 궁금한 것을 AI에게 묻고, 그림으로 먼저 이해하고, OakDB 코드에서 확인하고, 교재의 해당 절로 보충한다. 가능한 것은 직접 실행해 본다.

첫날의 질문은 결국 하나로 이어졌다. **`INSERT` 한 줄은 어디를 거쳐 어디에 저장되는가?**

## 2. 100만 개의 데이터에서 하나를 찾는 방법

### 첫 질문

파일에 데이터를 그냥 적으면 왜 곤란한지부터 봤다. 그중 "찾기가 느리다"에서 바로 걸렸다.

> 원하는 줄을 찾는 게 왜 느려져? 자료구조는 뭐가 되는 거야? 해시맵은?

설명을 듣는 것보다 재 보는 편이 낫겠다 싶었다. 처음에는 C++로 하려다가 Rust로 바꿨다.

### 실험 코드

같은 데이터를 섞어서 `Vec`, `HashMap`, `BTreeMap`에 담고, 번호 하나를 찾는 시간과 10~20번을 찾는 시간을 쟀다.

```rust
use std::collections::{HashMap, BTreeMap};
use std::time::Instant;
use std::hint::black_box;

const FRUITS: [&str; 5] = [
    "Apple",
    "Banana",
    "Orange",
    "Grape",
    "Peach",
];

fn shuffle(numbers: &mut [usize]) {
    let mut seed: u64 = 42;

    for i in (1..numbers.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;

        let j = (seed % (i as u64 + 1)) as usize;

        numbers.swap(i, j);
    }
}

fn experiment(n: usize, range_test: bool) {
    println!("\n===== 데이터 {}개 =====", n);

    // 1. 번호 생성 및 무작위 섞기
    let mut numbers: Vec<usize> = (1..=n).collect();
    shuffle(&mut numbers);
    
    // 2. 자료구조 생성
    let mut vector: Vec<(usize, &str)> =
        Vec::with_capacity(n);

    let mut hash_map: HashMap<usize, &str> =
        HashMap::with_capacity(n);

    let mut btree_map: BTreeMap<usize, &str> =
        BTreeMap::new();

    // 3. 동일한 데이터 삽입
    for &id in &numbers {
        let fruit = FRUITS[id % FRUITS.len()];

        vector.push((id, fruit));
        hash_map.insert(id, fruit);
        btree_map.insert(id, fruit);
    }

    drop(numbers);

    let target = 777_777;
    let repeat = 100;

    // 4. 단일 번호 탐색
    println!("\n[단일 탐색: {}]", target);

    // Vec
    let start = Instant::now();

    for _ in 0..repeat {
        let result = vector.iter()
            .find(|(id, _)| *id == black_box(target));

        black_box(result);
    }

    println!("Vec      : {:?}", start.elapsed() / repeat);

    // HashMap
    let start = Instant::now();

    for _ in 0..repeat {
        let result = hash_map.get(&black_box(target));

        black_box(result);
    }

    println!("HashMap  : {:?}", start.elapsed() / repeat);

    // BTreeMap
    let start = Instant::now();

    for _ in 0..repeat {
        let result = btree_map.get(&black_box(target));

        black_box(result);
    }

    println!("BTreeMap : {:?}", start.elapsed() / repeat);

    // 5. 범위 탐색
    if range_test {
        println!("\n[범위 탐색: 10~20]");

        // Vec
        let start = Instant::now();

        for _ in 0..repeat {
            let mut result: Vec<_> = vector.iter()
                .filter(|(id, _)| (10..=20).contains(id))
                .copied()
                .collect();

            result.sort_by_key(|(id, _)| *id);

            black_box(result);
        }

        println!("Vec      : {:?}", start.elapsed() / repeat);

        // HashMap
        let start = Instant::now();

        for _ in 0..repeat {
            let mut result: Vec<_> = hash_map.iter()
                .filter(|(id, _)| (10..=20).contains(*id))
                .map(|(&id, &fruit)| (id, fruit))
                .collect();

            result.sort_by_key(|(id, _)| *id);

            black_box(result);
        }

        println!("HashMap  : {:?}", start.elapsed() / repeat);

        // BTreeMap
        let start = Instant::now();

        for _ in 0..repeat {
            let result: Vec<_> = btree_map
                .range(10..=20)
                .map(|(&id, &fruit)| (id, fruit))
                .collect();

            black_box(result);
        }

        println!("BTreeMap : {:?}", start.elapsed() / repeat);
    }
}

fn main() {
    experiment(1_000_000, true);
    experiment(10_000_000, false);
}
```

### 결과

환경은 Apple M3, macOS 27.0.1, rustc 1.99.0이다.

```text
❯ rustc -O search.rs
❯ ./search

===== 데이터 1000000개 =====

[단일 탐색: 777777]
Vec      : 90.335µs
HashMap  : 12ns
BTreeMap : 40ns

[범위 탐색: 10~20]
Vec      : 326.442µs
HashMap  : 2.05524ms
BTreeMap : 218ns

===== 데이터 10000000개 =====

[단일 탐색: 777777]
Vec      : 2.805575ms
HashMap  : 12ns
BTreeMap : 42ns
```

| 100만 개 | 하나 찾기 | 10~20 찾기 |
|---|---:|---:|
| Vec | 90.335µs | 326.442µs |
| HashMap | **12ns** | 2.05524ms |
| BTreeMap | 40ns | **218ns** |

하나를 찾을 때는 `HashMap`이 가장 빨랐다. 범위를 찾을 때는 `HashMap`이 `Vec`보다도 느렸다.

`HashMap`에는 순서가 없다. 위 코드처럼 범위를 찾으면 전부 훑고, 걸러낸 뒤, 다시 정렬해야 한다. `BTreeMap`은 정렬된 상태라 10을 찾아 거기서부터 차례로 읽으면 된다.

```text
HashMap   [734][12][90001][3][15] …     10~20은 어디에? → 전부 확인
BTreeMap  … [9][10][11][12] … [20][21]  10을 찾고 → 옆으로 20까지
```

이 숫자를 읽을 때 조심할 점이 있다.

- 한 번 실행한 결과이고, 같은 키를 100번 반복해 쟀다.
- 메모리 안의 실험이다. 디스크를 읽는 데이터베이스의 성능이 아니다.
- 100만에서 1000만으로 갈 때 `Vec`이 31배 느려진 것은 찾는 값이 섞인 목록의 어디에 놓였는지의 영향일 수 있다.
- 키가 연속한 정수라면 `HashMap`에서 11번 `get`하는 방법도 있다. 재 보지 않았다.
- Rust의 `BTreeMap`은 B+Tree가 아니라 **B-Tree**다. OakDB의 트리와는 다른 코드다.

### 그래서 B+Tree

그 뒤에 교재를 펴고 물었다.

> 인덱스 순차 파일 구조가 Vec이나 hashmap으로 봐도 되겠지?

`HashMap`은 아니었다. 인덱스 순차 파일은 **검색 키 순서로 정렬한 파일에 목차를 붙인 것**이라 순서가 핵심이다. 내 실험의 `Vec`은 섞여 있었으니 그것도 아니고, 정렬한 `Vec`에 목차를 더한 모양에 가깝다. 다만 가운데에 계속 끼워 넣으면 구조가 흐트러진다.

데이터베이스는 하나 찾기와 범위 찾기를 모두 해야 하고, 삽입이 계속되어도 구조가 유지되어야 한다. B+Tree는 이 조건에 맞는 구조다.

## 3. 생각보다 낮고 넓은 B+Tree

### 범위는 누가 정하는가

B+Tree 그림을 보면 위쪽 노드에 "30 미만은 왼쪽" 같은 기준이 적혀 있다. 나는 물었다.

> 탐색용 노드에 해당하는 부분은 어떻게 만든 거야? 저 범위를 자르는 기준이 뭔지

나는 위의 범위를 먼저 정하고 아래를 거기에 맞추는 줄 알았다. 반대였다. **리프가 꽉 차서 둘로 나뉠 때 기준이 생긴다.** 리프에 3개까지만 들어간다고 가정하면 이렇다.

```text
1, 2, 3 넣기      [1 2 3]                 리프 한 장, 안내 노드 없음

4 넣기: 넘침            [3]               ← 오른쪽 첫 키가 올라감
                      /     \
                  [1 2] → [3 4]

5, 6 넣기              [3 | 5]            ← 오른쪽이 또 넘침
                     /    |    \
                [1 2] → [3 4] → [5 6]
```

> 아... 데이터를 임의로 잘라서 위를 만들고, 그거에 맞춰서 아래를 만드는 게 아니구나

안내 노드도 차면 다시 나뉘고, 루트가 나뉘면 높이가 하나 늘어난다. 트리는 **아래에서 위로** 자란다. 그래서 모든 리프의 깊이가 같다. 여기까지는 일반적인 B+Tree 이론이다.

OakDB는 "개수의 절반"이 아니라 **바이트 크기가 가장 고르게** 나뉘는 곳을 자른다.

```rust
// crates/oakdb/src/page.rs (split_leaf 중)
for (i, entry) in entries[..entries.len() - 1].iter().enumerate() {
    left += size(entry);
    if left.max(total - left) < fuller {
        (mid, fuller) = (i + 1, left.max(total - left));
    }
}
// ...
let separator = entries[mid].0.to_vec();
```

**왜 개수가 아니라 바이트인가.** 항목마다 크기가 다르기 때문이다. 개수로 반을 나누면 큰 항목이 한쪽에 몰릴 수 있다.

```text
항목 크기(바이트)   [1000 1000 1000 400 400 400]   합 4200 > 4056 → 분할

개수로 반          왼쪽 3000 / 오른쪽 1200     ← 한쪽으로 치우친다
바이트로 고르게     [1000 1000] / [1000 400 400 400]  →  2000 / 2200
```

더 심하면 한쪽이 4056바이트를 넘어 페이지에 아예 안 들어간다. OakDB는 리프에 남는 항목 하나를 페이지의 4분의 1 이하로 제한하고(슬롯까지 최대 1014바이트) 바이트 기준으로 나눠서, 둘로 나누면 항상 들어가게 했다(설계 0003).

교재와 다른 점도 있다. OakDB는 삭제 뒤에 노드를 합치거나 빌려 오지 않고, **완전히 빈 리프만** 뗀다(`tree.rs`의 `delete`).

**왜 합치지 않는가.** 설계 0004에는 "빈 리프만 뺀다"는 결정은 있지만 **이유는 적혀 있지 않았다.** 아래는 일반적인 득실이고, 그때의 판단 근거는 아니다.

| 합치지 않으면 얻는 것 | 잃는 것 |
|---|---|
| 삭제 코드가 단순하다. 고치는 페이지가 적다 | 거의 빈 리프가 남아 공간이 낭비되고, 범위 조회가 더 많은 페이지를 지난다 |

### 안내 노드에는 무엇이 들어 있나

안내 노드의 한 칸도 리프처럼 슬롯, 셀 헤더, 키, 값으로 되어 있다는 말을 듣고 물었다.

> 그럼 중복 저장 아니야?

내가 말한 것은 "안내 노드의 값에 리프의 값이 또 들어 있으면 중복 아닌가"였다. 그렇지 않았다. 자리 모양은 같지만 **안내 노드의 값 자리에는 자식 페이지 번호**가 들어간다.

```text
리프 셀    [ 셀 헤더 | 키 3 | 값: 손님 이름, 등급, 도시 … ]
안내 셀    [ 셀 헤더 | 키 3 | 값: 자식 페이지 번호      ]
           (각 셀의 위치를 적은 슬롯은 페이지 앞쪽에 따로 모여 있다)
```

겹치는 것은 키뿐이다. 이 중복은 의도한 것이다. 안내 노드에 데이터가 없어서 칸이 작고, 한 페이지에 갈림길을 많이 담을 수 있다. 안내 노드에도 데이터를 두는 구조는 B-Tree다.

| 칸 | 크기 | 역할 |
|---|---:|---|
| 슬롯 | 4바이트 | 셀이 페이지의 어디에 있는지 |
| 셀 헤더 | 4바이트 | 키와 값의 길이 |
| 키 | 가변 | 정렬과 비교의 기준 |
| 값 (리프) | 가변 | 데이터 |
| 값 (안내) | 8바이트 | 자식 페이지 번호 |

키가 N개면 갈림길은 N+1개다. 마지막 하나는 셀이 아니라 페이지 머리의 `rightmost_child`에 적는다.

```text
OakDB 페이지 (4096바이트)

[머리 40][슬롯 →          빈 공간          ← 셀]
```

### 높이를 계산해 보기

리프 하나에 몇 개가 들어가는지는 누가 정해 두는 값이 아니었다. **페이지 크기(4096바이트)가 정해져 있고, 개수는 항목 크기를 따른다.**

키 4바이트, 값 100바이트이고 페이지가 꽉 찬다고 가정했다.

```text
쓸 수 있는 공간   4096 - 40 = 4056
리프 한 칸        4 + 4 + 4 + 100 = 112   → 36개
안내 한 칸        4 + 4 + 4 + 8   = 20    → 키 202개, 갈림길 203개

1,000,000 ÷ 36   → 리프 27,778장
   27,778 ÷ 203  → 안내 137장
      137 ÷ 203  → 루트 1장                높이 3
```

여기서 "4바이트 키"는 설명용 가정이다. **OakDB의 정수 기본 키 행은 키가 13바이트**라서 같은 계산을 다시 해야 한다.

| 가정 (100만 건, 페이지가 꽉 참) | 리프당 | 갈림길 | 높이 |
|---|---:|---:|---:|
| 키 4, 값 100 (설명용) | 36 | 203 | 3 |
| 키 13, 값 100 | 33 | 140 | **4** |
| 키 13, 값 19 (`(1, 'apple')` 크기) | 101 | 140 | 3 |

모두 **페이지가 꽉 찼다고 가정한** 계산값이다. 실제로는 꽉 차지 않는다. id를 순서대로 넣으면 나뉘고 남은 왼쪽 페이지가 다시 채워지지 않아 절반 안팎만 찬다. 그래서 높이도 늘 수 있다. PR 검증을 맡은 AI가 엔진에 100만 건을 오름차순으로 넣어 보니 위 세 조합 모두 **높이 4**였다(내가 직접 돌린 것은 아니다).

### 왜 몇 장만 보면 되는가

처음에 나는 "반에 반에 반"을 떠올렸다. 방향은 맞았다. 다만 층을 하나 내려갈 때 2갈래가 아니라 **백 갈래 이상**으로 좁혀진다. 그래서 100만 건이어도 루트에서 리프까지 4장 안팎이다.

한 페이지 안에서는 어떻게 찾는지도 물었다. "안에서 for문 돌리나?" OakDB는 키가 정렬되어 있다는 점을 써서 이진 탐색을 한다.

```rust
// crates/oakdb/src/page.rs
fn search(&self, key: &[u8]) -> std::result::Result<usize, usize> {
    let (mut low, mut high) = (0, self.cell_count());
    while low < high {
        let mid = low + (high - low) / 2;
        match self.key_at(mid).cmp(key) {
            std::cmp::Ordering::Less => low = mid + 1,
            std::cmp::Ordering::Greater => high = mid,
            std::cmp::Ordering::Equal => return Ok(mid),
        }
    }
    Err(low)
}
```

**페이지 방문 횟수는 디스크 I/O 횟수가 아니다.** 버퍼 풀을 쓰는 일반적인 데이터베이스는 자주 쓰는 페이지(특히 루트)를 메모리에 두므로 디스크 읽기가 더 적을 수 있다. OakDB는 아예 열 때 모든 페이지를 메모리에 올려서, 조회 중에는 디스크를 읽지 않는다.

## 4. SQL의 한 줄이 Key-Value로 변환되는 과정

### 표와 트리는 무슨 상관인가

> 우리가 db 하면 생각나는 그 엑셀 모양의 릴레이션과 저 모양이 무슨 상관?

표는 우리가 보는 모양이고, B+Tree는 그것을 담아 두는 방법이었다. 표의 한 줄이 리프의 한 칸이 된다.

표마다 트리가 따로 있는지도 물었다. 데이터베이스마다 다르다. 예를 들어 MySQL의 InnoDB와 SQLite는 표마다 트리를 두고, PostgreSQL은 줄을 힙 파일에 두고 인덱스를 따로 만든다. **OakDB는 모든 표를 B+Tree 하나에 담는다.**

### 역할 분리

```text
INSERT INTO fruit VALUES (1, 'apple')
   │
① 서버        글자를 받는다                  oakdb-server
② SQL 층      해석하고 "줄"을 "키와 값"으로     oakdb-sql
③ 트랜잭션     쓸 것을 모아 두고 충돌 검사       oakdb
④ B+Tree      트리 사본에 적용 (분할도 여기서)
⑤ WAL         바뀐 페이지를 디스크에 적고 확정
⑥ 공개         새 트리를 모두에게 보여 줌
```

저장 엔진은 SQL도 표도 모른다. 바이트로 된 키와 값만 받는다. 번역은 SQL 층의 몫이다.

### 키와 값

처음에 바이트 나열을 보고 "이게 구체적으로 뭘 말하는 거야"라고 물었다. 바이트를 빼면 이런 뜻이다.

```text
표의 줄      | id=1 | name='apple' |

키(이름표)   "1번 표의 1번 줄"        ← 찾고 정렬하는 기준
값(내용물)   "숫자 1, 글자 apple"     ← 꺼내 갈 것
```

`fruit`가 첫 번째 표라고 할 때, 코드의 규칙대로 만들면 이렇게 된다(파일을 열어 확인한 것은 아니다).

```text
키 13바이트
  01       | 00 00 00 01 | 80 00 00 00 00 00 00 01
  행 표시    표 번호 1      id = 1

값 19바이트
  01 | 00 00 00 00 00 00 00 01 | 02 | 00 00 00 05 | 61 70 70 6c 65
  정수   1                       글자   길이 5        a  p  p  l  e
```

이 번역을 하는 코드를 한 줄씩 읽어 봤다. 예시는 계속 `(1, 'apple')`이다.

코드는 핵심만 남겨 옮겼고, 한글 주석과 ①②③은 설명하려고 붙였다.

### 키 만들기: `row_key`

```rust
// crates/oakdb-sql/src/encoding.rs
pub(crate) fn row_key(table_id: u32, key: &Value) -> Vec<u8> {
    let mut out = vec![ROW_PREFIX];                  // ①
    out.extend_from_slice(&table_id.to_be_bytes());  // ②
    encode_key(key, &mut out);                       // ③
    out
}
```

입력은 "몇 번 표인가"와 "기본 키 값"이고, 출력 `Vec<u8>`은 바이트 목록이다. 빈 상자에 바이트를 세 번 이어 붙인다.

| 줄 | 하는 일 | 지금까지의 `out` |
|---|---|---|
| ① | "이건 표의 줄"이라는 표시 1바이트로 시작 | `01` |
| ② | 표 번호를 4바이트로 붙임 | `01 · 00 00 00 01` |
| ③ | 기본 키를 순서가 유지되는 모양으로 붙임 | `01 · 00 00 00 01 · 80 00 00 00 00 00 00 01` |

②의 `to_be_bytes`는 큰 자리부터 적는 방식(big-endian)이다. 종이에 숫자를 쓰는 순서와 같아서, 앞 바이트부터 비교해도 숫자의 크기 순서가 나온다. ③의 `&mut out`은 만들던 상자를 빌려줘서 뒤에 이어 적게 한다는 뜻이다.

붙이는 순서가 곧 **정렬 순서**다. 트리는 키를 앞에서부터 비교하므로, 먼저 줄인지 표 정보인지로 갈리고, 다음에 표 번호, 마지막에 기본 키로 정렬된다. 그래서 같은 표의 줄이 한 구역에 모이고 그 안에서는 id 순서가 된다.

### 값 만들기: `encode_row`

```rust
for value in values {                                    // 열 순서대로
    match value {                                        // 값의 종류에 따라
        Value::Null => out.push(TAG_NULL),               // 00
        Value::Integer(i) => {
            out.push(TAG_INTEGER);                       // 01
            out.extend_from_slice(&i.to_be_bytes());     // 8바이트
        }
        Value::Text(text) => {
            out.push(TAG_TEXT);                          // 02
            put_bytes(text.as_bytes(), &mut out)?;       // 길이 4바이트 + 내용
        }
        // Value::Blob은 03, 모양은 Text와 같다
    }
}
```

`(1, 'apple')`은 열이 두 개이므로 반복이 두 번 돈다.

```text
첫 번째 열 (1)         01 · 00 00 00 00 00 00 00 01
두 번째 열 ('apple')   02 · 00 00 00 05 · 61 70 70 6c 65
                      종류   길이 5         a  p  p  l  e
```

바이트만 늘어놓으면 어디서 한 열이 끝나는지 알 수 없다. 그래서 **종류**를 먼저 적고, 글자처럼 길이가 제각각인 것은 **길이**도 적는다. 정수는 항상 8바이트라 길이가 필요 없다. `put_bytes(...)?`의 `?`는 실패하면(길이가 4바이트에 담기지 않으면) 여기서 오류를 돌려주고 끝낸다는 Rust 문법이다.

읽을 때는 `decode_row`가 거꾸로 한다. 종류 1바이트를 읽고, `01`이면 8바이트를 더 읽고, `02`이면 길이 4바이트를 읽은 뒤 그만큼 읽는다. 남은 바이트가 없을 때까지 반복한다.

기본 키는 키에도 있고 값에도 있다. 값만 읽어도 줄 전체를 되살리려는 선택이다. 안내 노드의 경우와 달리 이것은 데이터의 중복이다.

### 최상위 비트를 뒤집는 한 줄

```rust
// encode_key 중
Value::Integer(i) => out.extend_from_slice(&(*i as u64 ^ (1 << 63)).to_be_bytes()),
```

한 줄에 네 가지 일이 있다. 안쪽부터 읽는다.

| 조각 | 뜻 |
|---|---|
| `*i as u64` | 부호 있는 정수의 비트를 그대로 두고, 부호 없는 수로 취급 |
| `1 << 63` | 맨 앞 비트만 1인 수 (`80 00 00 00 00 00 00 00`) |
| `^` | XOR. 위에서 1인 자리, 즉 **맨 앞 비트만 뒤집음** |
| `to_be_bytes()` | 큰 자리부터 8바이트로 |

왜 필요한가. 컴퓨터는 음수를 2의 보수로 저장해서 음수의 맨 앞 비트가 1이다. 트리는 그것이 부호인지 모르고 바이트 크기만 비교하므로, 그대로 넣으면 음수가 양수보다 뒤로 간다.

| 숫자 | 그대로 적으면 | 맨 앞 비트를 뒤집으면 |
|---:|---|---|
| -2 | `FF … FE` | `7F … FE` |
| -1 | `FF … FF` | `7F … FF` |
| 0 | `00 … 00` | `80 … 00` |
| 1 | `00 … 01` | `80 … 01` |
| 2 | `00 … 02` | `80 … 02` |

가운데 열은 바이트 순서로 세우면 `0, 1, 2, -2, -1`이 된다. 오른쪽 열은 `-2, -1, 0, 1, 2`로 숫자 순서와 같다. 덕분에 `WHERE id > -2` 같은 범위 조회를 트리에서 "그 키부터 옆으로 읽기"로 처리할 수 있다.

값 쪽의 정수는 트리가 비교하지 않으므로 뒤집지 않는다. 위 `encode_row`의 `1`이 `00 … 01`인 이유다.

### 바로 트리에 넣지 않는다

만든 키와 값은 곧바로 트리에 들어가지 않는다. 트랜잭션이 `BTreeMap`에 모아 둔다(`db.rs`의 `Writes`). `ROLLBACK`이면 버리고, `COMMIT`이면 충돌을 검사하고, 트리 사본에 적용한 뒤, 바뀐 페이지를 WAL에 적고 나서 공개한다. `BEGIN` 없이 쓴 `INSERT`는 그 한 문장이 트랜잭션 하나다.

여기서 "그게 원자성이었나?"라고 되물었다. 맞다. 전부 되거나 전부 안 되는 것이 원자성이고, 남이 중간 상태를 보지 못하는 것은 격리성이다.

## 5. 데이터베이스 서버를 강제로 종료해 보았다

### INSERT하면 어느 파일이 커지는가

OakDB의 데이터 폴더에는 `oakdb.data`와 `oakdb.wal`이 있다. 서버를 켜고 문장을 하나씩 실행하면서 크기를 쟀다.

```sql
CREATE TABLE fruit (id INTEGER PRIMARY KEY, name TEXT);
INSERT INTO fruit VALUES (1, 'apple');
SELECT * FROM fruit WHERE id = 1;
```

`CREATE TABLE` 뒤:

```text
❯ ls -l study/labs/d1/db
total 24
-rw-r--r--@ 1 user  staff     0 12월 25 00:03 oakdb.data
-rw-r--r--@ 1 user  staff  8328 12월 25 00:03 oakdb.wal
```

`INSERT` 뒤 (`SELECT` 뒤에도 같았다):

```text
❯ ls -l study/labs/d1/db
total 32
-rw-r--r--@ 1 user  staff      0 12월 25 00:03 oakdb.data
-rw-r--r--@ 1 user  staff  12474 12월 25 00:04 oakdb.wal
```

Ctrl-C로 서버를 끈 뒤:

```text
❯ ls -l study/labs/d1/db
total 32
-rw-r--r--@ 1 user  staff  12288 12월 25 00:04 oakdb.data
-rw-r--r--@ 1 user  staff     36 12월 25 00:04 oakdb.wal
```

`apple` 한 줄을 넣었는데 WAL이 4146바이트 늘었다. 코드를 보면 바뀐 줄이 아니라 **바뀐 페이지 전체**를 적기 때문이다.

```text
페이지 기록   종류 1 + 페이지 번호 8 + 페이지 4096 + CRC 4 = 4109
커밋 기록     종류 1 + 트리 정보 32        + CRC 4         =   37
합계                                                         4146
```

끈 뒤의 12288은 4096 × 3이다. 앞의 두 페이지는 트리의 루트 위치 등을 적는 표지(meta) 페이지이고, 나머지 하나는 트리 페이지로 보인다(파일을 열어 확인하지는 않았다). WAL에 남은 36바이트는 머리말이다. 평소에는 WAL에만 적고, 나중에 `data`로 옮긴 뒤 WAL을 비우는 작업이 **체크포인트**다.

나는 이 결과를 보고 이렇게 물었다.

> 중간에 전원이 꺼지거나 문제가 생겼을 때 데이터를 확정짓지 않으려고?

절반만 맞았다. `data`를 바로 고치지 않는 것은 원본을 망가뜨리지 않기 위해서다. 하지만 **확정은 이미 끝나 있다.** WAL에 적고 디스크에 동기화한 순간이 확정이고, `data`로 옮기는 것은 나중의 정리다.

### kill -9

그렇다면 `data`가 0인 채로 서버를 죽여도 데이터가 남아야 한다. 앞의 폴더는 이미 `data`로 옮겨졌으므로 새 폴더를 썼다.

```sh
./target/release/oakdb serve --data study/labs/d1/kill     # 터미널 1
./target/release/oakdb cli                                  # 터미널 2에서 CREATE, INSERT
pkill -9 -f 'oakdb serve --data study/labs/d1/kill'
```

다시 접속하려다 이런 오류를 만났다.

```text
oakdb: cannot connect to 127.0.0.1:7878: Connection refused (os error 61)
```

TCP 문제냐고 물었는데, 그보다는 죽인 서버를 다시 켜지 않아 **그 포트에서 기다리는 프로세스가 없었던 것**이다. 서버를 켜기 전의 폴더는 이랬다(AI가 `ls`로 확인했다).

```text
oakdb.data       0
oakdb.wal    12474
```

서버를 다시 켜고 조회했다.

```sql
SELECT * FROM fruit WHERE id = 1;
```

**`apple`이 나왔다.** (이때의 화면 출력은 저장하지 않았다.)

### 어떻게 살아났나

```text
INSERT → WAL에 덧붙임 → sync → "성공"
                                  │
                               kill -9          data는 여전히 0
                                  │
다시 켬 → WAL을 읽어 커밋이 완성된 묶음을 반영 → SELECT: apple
```

```rust
// crates/oakdb/src/wal.rs
let (bytes, crc) = encode_commit(self.tail.crc, pages, meta);
self.file.write_all_at(&bytes, self.tail.end)?;
self.file.sync_data()?;
```

한 묶음의 끝에는 커밋 기록이 있다. 다시 켤 때 커밋 기록까지 온전한 묶음은 반영하고, 그렇지 않은 꼬리는 반영하지 않는다. OakDB는 그 꼬리를 WAL에서 잘라 내되 지우지 않고 `oakdb.wal.cut` 파일에 보존한다(설계 0043). 이 부분은 코드로 읽었을 뿐 이번에 실험하지 않았다.

### 확인한 것과 확인하지 못한 것

| 확인했다 | 확인하지 못했다 |
|---|---|
| `INSERT` 직후 `data`는 0이고 WAL만 커진다 | 전원이 꺼져도 남는지 |
| 정상 종료하면 `data`로 옮겨지고 WAL이 줄어든다 | 쓰는 도중에 끊긴 기록이 버려지는지 |
| 서버 프로세스를 강제 종료해도 다시 켜면 조회된다 | 체크포인트 도중에 죽어도 괜찮은지 |

**`kill -9` 실험은 정전에서의 지속성을 증명하지 않는다.** 프로세스만 죽었고 운영체제는 살아 있었다. 디스크 동기화가 없었더라도 운영체제의 캐시 덕에 남았을 수 있다.

## 6. 오늘 공부를 마치며

| 처음 생각 | 지금 이해 |
|---|---|
| B+Tree는 위의 범위를 먼저 정하고 아래를 채운다 | 아래가 넘쳐 나뉘면서 위의 기준이 생긴다 |
| 안내 노드의 값에도 리프의 값이 들어 있을 수 있다 | 값 자리에는 자식 페이지 번호가 있다. 겹치는 것은 키다 |
| `data`에 늦게 쓰는 것은 확정을 미루는 것이다 | 확정은 WAL에서 끝났고 `data` 반영은 나중의 정리다 |
| 표와 트리는 따로 노는 이야기다 | 표의 한 줄은 키와 값이 되어 리프의 한 칸에 들어간다 |

하루 동안 그린 지도는 이렇다.

```text
SQL 글자 → 서버 → SQL 층(줄 → 키·값) → 트랜잭션(모으기, 충돌 검사)
        → 트리 사본에 적용 → WAL(기록, sync) → 공개 → (나중에) data 파일
```

아직 모르는 것이 더 많다.

- 지도는 설명으로 들었고, `INSERT`와 `SELECT` 코드를 처음부터 끝까지 직접 따라가지는 못했다.
- B+Tree의 삭제와 범위 조회를 추적해 보지 않았다.
- 페이지 안의 슬롯 구조를 직접 구현해 보지 않았다.
- 동시에 여러 트랜잭션이 같은 데이터를 고칠 때 무슨 일이 생기는지 보지 않았다.

다음에는 페이지 한 장을 더 자세히 본다. 4096바이트 안에서 슬롯과 셀이 어떻게 자리를 잡는지 직접 작게 만들어 볼 생각이다.
