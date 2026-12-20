//! Blind tests for `SchedUsage`, written from issue #142 and the public
//! doc comments only.

use oakdb_bench::net::SchedUsage;
use std::time::{Duration, Instant};

fn spin(d: Duration) {
    let start = Instant::now();
    let mut x: u64 = 0;
    while start.elapsed() < d {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
        std::hint::black_box(x);
    }
}

#[test]
fn now_is_some_on_macos_and_linux() {
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        assert!(SchedUsage::now().is_some());
    }
}

#[test]
fn since_saturates_at_zero_when_the_later_reading_is_smaller() {
    let before = SchedUsage {
        cpu_ns: 100,
        runnable_ns: 3_580_875,
        pcore_cpu_ns: Some(50),
    };
    let after = SchedUsage {
        cpu_ns: 40,
        runnable_ns: 3_076_917,
        pcore_cpu_ns: Some(10),
    };
    let d = after.since(&before);
    assert_eq!(d.runnable_ns, 0);
    assert_eq!(d.cpu_ns, 0);
    assert_eq!(d.pcore_cpu_ns.unwrap_or(0), 0);
}

#[test]
fn since_gives_the_growth_when_values_go_up() {
    let before = SchedUsage {
        cpu_ns: 100,
        runnable_ns: 200,
        pcore_cpu_ns: Some(10),
    };
    let after = SchedUsage {
        cpu_ns: 350,
        runnable_ns: 260,
        pcore_cpu_ns: Some(30),
    };
    let d = after.since(&before);
    assert_eq!(d.cpu_ns, 250);
    assert_eq!(d.runnable_ns, 60);
    assert_eq!(d.pcore_cpu_ns, Some(20));
}

#[test]
fn since_handles_extremes_without_panicking() {
    let zero = SchedUsage {
        cpu_ns: 0,
        runnable_ns: 0,
        pcore_cpu_ns: None,
    };
    let max = SchedUsage {
        cpu_ns: u64::MAX,
        runnable_ns: u64::MAX,
        pcore_cpu_ns: Some(u64::MAX),
    };
    let d = zero.since(&max);
    assert_eq!((d.cpu_ns, d.runnable_ns), (0, 0));
    let d = max.since(&zero);
    assert_eq!((d.cpu_ns, d.runnable_ns), (u64::MAX, u64::MAX));
    let d = zero.since(&zero);
    assert_eq!((d.cpu_ns, d.runnable_ns), (0, 0));
}

#[test]
fn cpu_time_grows_while_this_thread_spins() {
    let Some(before) = SchedUsage::now() else {
        return;
    };
    spin(Duration::from_millis(20));
    let after = SchedUsage::now().expect("second reading");
    let d = after.since(&before);
    // At least 5 ms of the 20 ms spin should show as CPU time, even loaded.
    assert!(d.cpu_ns >= 5_000_000, "cpu grew only {} ns", d.cpu_ns);
    assert!(after.cpu_ns >= before.cpu_ns);
}

#[test]
fn readings_while_threads_start_and_end_never_panic() {
    if SchedUsage::now().is_none() {
        return;
    }
    let mut prev = SchedUsage::now().unwrap();
    for _ in 0..20 {
        let handles: Vec<_> = (0..4)
            .map(|_| std::thread::spawn(|| spin(Duration::from_millis(2))))
            .collect();
        let mid = SchedUsage::now().expect("reading while threads run");
        let _ = mid.since(&prev);
        for h in handles {
            h.join().unwrap();
        }
        let now = SchedUsage::now().expect("reading after threads end");
        // runnable_ns is not a running count (issue #142): no order asserted.
        // since() must not panic and must be a saturating difference.
        let d = now.since(&prev);
        assert_eq!(
            d.runnable_ns,
            now.runnable_ns.saturating_sub(prev.runnable_ns)
        );
        let back = prev.since(&now);
        assert_eq!(
            back.runnable_ns,
            prev.runnable_ns.saturating_sub(now.runnable_ns)
        );
        let _ = SchedUsage::fields(Some(&d), "load_");
        prev = now;
    }
    let _ = SchedUsage::fields(None, "load_");
}
