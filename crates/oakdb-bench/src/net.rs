//! The network benchmark (issue #39, design 0029): a load generator that
//! speaks Oakdb's protocol to any server behind it.

use std::net::SocketAddr;
use std::time::Duration;

use oakdb::fs::Fs;
use oakdb::Db;

/// Latencies in microseconds, counted in buckets (design 0029 Q10).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Histogram {
    counts: Vec<u64>,
    sum: u128,
}

impl Histogram {
    pub fn new() -> Self {
        todo!()
    }
    pub fn bucket_of(_v: u64) -> usize {
        todo!()
    }
    pub fn bucket_low(_b: usize) -> u64 {
        todo!()
    }
    pub fn record(&mut self, _v: u64) {
        todo!()
    }
    pub fn count(&self) -> u64 {
        todo!()
    }
    pub fn mean(&self) -> f64 {
        todo!()
    }
    pub fn quantile(&self, _q: f64) -> f64 {
        todo!()
    }
    pub fn merge(&mut self, _other: &Histogram) {
        todo!()
    }
    pub fn encode(&self) -> String {
        todo!()
    }
    pub fn decode(_s: &str) -> Option<Histogram> {
        todo!()
    }
}

/// What each request does (design 0029 Q3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetWorkload {
    N1,
    N2,
    N3,
    N4,
    N5,
}

/// How the load is put on (Q4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    Closed,
    Open { rate: f64 },
    Connect,
    Idle { hold: Duration },
}

/// One run of the load generator.
#[derive(Debug, Clone)]
pub struct LoadConfig {
    pub addr: SocketAddr,
    pub workload: NetWorkload,
    pub clients: usize,
    pub mode: Mode,
    pub warmup: Duration,
    pub window: Duration,
    pub preload: usize,
    pub hot: usize,
    pub seed: u64,
    pub extra_clients: usize,
}

impl LoadConfig {
    pub fn new(_addr: SocketAddr, _workload: NetWorkload, _clients: usize) -> Self {
        todo!()
    }
}

/// What one run measured.
#[derive(Debug, Clone)]
pub struct LoadOutcome {
    pub commits: u64,
    pub total_commits: u64,
    pub errors: u64,
    pub retries: u64,
    pub unanswered: u64,
    pub latency: Histogram,
    pub late: Histogram,
    pub thread_min: u64,
    pub thread_max: u64,
    pub rejected: u64,
    pub hot_sum: Option<u64>,
    pub little: Option<f64>,
}

impl LoadOutcome {
    pub fn per_second(&self) -> f64 {
        todo!()
    }
    pub fn line(&self) -> String {
        todo!()
    }
}

pub fn preload_oak<F: Fs>(_db: &Db<F>, _rows: usize, _hot: usize) {
    todo!()
}
pub fn run_load(_config: &LoadConfig) -> LoadOutcome {
    todo!()
}
