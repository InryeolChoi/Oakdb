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
