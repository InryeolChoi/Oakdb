#!/usr/bin/env python3
"""A/B of the group commit's batch cap, MAX_BATCH (issue #122, benchmark
0019). Standard library only. Run from the repository root:

    python3 docs/experiments/scripts/bench_max_batch.py run    <csv> [rounds]
    python3 docs/experiments/scripts/bench_max_batch.py report <csv>...

`run` builds `concurrent_write` once (--release) and, for each thread
count of THREADS, measures every arm of ARMS `rounds` times (12). The arms
take turns inside a round in an order that turns by one and flips every
round, so no arm always goes first or last. `128` is the control and
`128b` the same cap again: the A/A. Each run is W1 of benchmark 0010 (a new
random key a transaction, 100-byte values, 10 000 rows first), 0.5 s of
warm-up and a 3 s window, on a fresh database under $TMPDIR.

Before each run it waits until the 1-minute load average is under
LOAD_GATE (at most GATE_WAIT seconds; the load is recorded either way).
Environment variables: MB_THREADS (e.g. "64,256"), MB_ARMS, MB_WINDOW,
MB_GATE (0 turns the gate off, for a shared CI runner).

`report` prints, per thread count, throughput and p99 with the ratio to
the control (95% bootstrap CI of the ratio of medians, two-sided
Mann-Whitney U), the A/A, and the engine's batch, sync and WAL numbers,
and the verdict on each hypothesis written down before measuring.
"""
import csv
import os
import platform
import random
import statistics
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from ab_versions import mann_whitney, ratio_ci  # noqa: E402

BINARY = os.path.join("target", "release", "concurrent_write")
REST = 0.5
WARMUP = "0.5"
WINDOW = os.environ.get("MB_WINDOW", "3")
PRELOAD = "10000"
LOAD_GATE = float(os.environ.get("MB_GATE", "3"))
GATE_WAIT = 600

THREADS = [int(t) for t in os.environ.get("MB_THREADS", "64,256,1024").split(",")]
ARMS = os.environ.get("MB_ARMS", "64,128,128b,256,512,unbounded").split(",")
CONTROL, TWIN = "128", "128b"

FIELDS = ["arm", "round", "threads", "commits", "per_second", "p50_us", "p99_us", "total_commits",
          "thread_min", "thread_max", "max_batch", "batches", "wal_syncs", "conflicts", "largest_batch",
          "batch_sizes", "wal_write_ms", "wal_peak", "wal_appended", "wal_shrinks", "wal_batches",
          "load1", "gate_wait_s"]


def cap(arm):
    return arm.rstrip("b")


def sh(cmd):
    try:
        return subprocess.run(cmd, capture_output=True, text=True, shell=True).stdout.strip()
    except OSError:
        return ""


def environment(path):
    lines = {
        "commit": sh("git rev-parse HEAD"),
        "dirty": sh("git status --porcelain -- crates docs/experiments/scripts | head -5").replace("\n", "; "),
        "os": platform.platform(),
        "cpu": sh("sysctl -n machdep.cpu.brand_string") or sh("grep -m1 'model name' /proc/cpuinfo"),
        "cores": str(os.cpu_count()),
        "power": sh("pmset -g batt").replace("\n", "; "),
        "rustc": sh("rustc --version"),
        "threads": ",".join(map(str, THREADS)),
        "arms": ",".join(ARMS),
        "warmup_s": WARMUP, "window_s": WINDOW, "preload": PRELOAD, "load_gate": str(LOAD_GATE),
        "started": time.strftime("%Y-%m-%d %H:%M:%S %z"),
        "load1": f"{os.getloadavg()[0]:.2f}",
    }
    with open(path + ".env", "w") as f:
        for k, v in lines.items():
            f.write(f"{k}={v}\n")


def gate():
    waited = 0.0
    while LOAD_GATE > 0 and os.getloadavg()[0] >= LOAD_GATE and waited < GATE_WAIT:
        time.sleep(5)
        waited += 5
    return waited


def once(arm, threads, seed):
    waited = gate()
    with tempfile.TemporaryDirectory(prefix="maxbatch-") as d:
        out = subprocess.run([BINARY, d, "oak", "w1", str(threads), WARMUP, WINDOW, PRELOAD, str(seed), cap(arm)],
                             capture_output=True, text=True, check=True)
    row = dict(field.split("=", 1) for field in out.stdout.split())
    row["load1"] = f"{os.getloadavg()[0]:.2f}"
    row["gate_wait_s"] = f"{waited:.0f}"
    time.sleep(REST)
    return row


def run(path, rounds):
    subprocess.run(["cargo", "build", "-q", "--release", "-p", "oakdb-bench", "--bin", "concurrent_write"],
                   check=True)
    environment(path)
    new = not os.path.exists(path) or os.path.getsize(path) == 0
    f = open(path, "a", newline="")
    w = csv.DictWriter(f, FIELDS, extrasaction="ignore")
    if new:
        w.writeheader()
    for threads in THREADS:
        once(CONTROL, threads, 0)  # warm-up, not recorded
        for r in range(rounds):
            k = r % len(ARMS)
            order = ARMS[k:] + ARMS[:k]
            if r % 2:
                order.reverse()
            for arm in order:
                row = once(arm, threads, seed=r + 1)
                w.writerow({"arm": arm, "round": r, **row})
                f.flush()
                print(f"{threads:>5} {arm:<10} r{r:<2} {float(row['per_second']):9.1f}/s "
                      f"p99 {float(row['p99_us']) / 1000:7.1f} ms load {row['load1']} "
                      f"waited {row['gate_wait_s']}s", flush=True)


# ---- report ----

def read(paths):
    rows = []
    for p in paths:
        with open(p, newline="") as f:
            rows.extend(csv.DictReader(f))
    return rows


def compare(xs, ys):
    _, _, p = mann_whitney(xs, ys)
    lo, hi = ratio_ci(xs, ys, random.Random(1))
    return statistics.median(ys) / statistics.median(xs), lo, hi, p


def verdict(ratio, lo, hi, p, aa, higher_is_better=True):
    """Against the control, beyond the A/A: better only if the whole CI is
    past the A/A's CI on the good side and p < 0.05; worse likewise on the
    bad side; else no difference the A/A can tell apart."""
    aa_lo, aa_hi = aa
    good = (lo > max(1.0, aa_hi)) if higher_is_better else (hi < min(1.0, aa_lo))
    bad = (hi < min(1.0, aa_lo)) if higher_is_better else (lo > max(1.0, aa_hi))
    if p < 0.05 and good:
        return "better"
    if p < 0.05 and bad:
        return "worse"
    return "within A/A"


def report(paths):
    rows = read(paths)
    loads = [float(r["load1"]) for r in rows]
    print(f"rounds: {len(rows)}; load average (1 min) after each run: median {statistics.median(loads):.2f}, "
          f"max {max(loads):.2f}; runs that waited at the gate: "
          f"{sum(1 for r in rows if r['gate_wait_s'] not in ('', '0'))}\n")
    by = {}
    for r in rows:
        by.setdefault(int(r["threads"]), {}).setdefault(r["arm"], []).append(r)
    arms = [a for a in ARMS if any(a in v for v in by.values())]
    for threads in sorted(by):
        here = by[threads]
        if CONTROL not in here:
            continue
        ctl = here[CONTROL]
        print(f"### {threads} threads\n")
        print("| arm | rounds | commits/s | / 128 | 95% CI | p | verdict | p99 ms | / 128 | 95% CI | p | verdict |")
        print("|---|---:|---:|---:|---|---:|---|---:|---:|---|---:|---|")
        tput = lambda rs: [float(r["per_second"]) for r in rs]
        p99 = lambda rs: [float(r["p99_us"]) / 1000 for r in rs]
        aa_t = aa_p = (1.0, 1.0)
        if TWIN in here:
            _, lo, hi, _ = compare(tput(ctl), tput(here[TWIN]))
            aa_t = (lo, hi)
            _, lo, hi, _ = compare(p99(ctl), p99(here[TWIN]))
            aa_p = (lo, hi)
        for arm in arms:
            if arm not in here:
                continue
            rs = here[arm]
            t, tl, th, tp = compare(tput(ctl), tput(rs))
            q, ql, qh, qp = compare(p99(ctl), p99(rs))
            if arm == CONTROL:
                vt = vq = "control"
            elif arm == TWIN:
                vt = vq = "A/A"
            else:
                vt = verdict(t, tl, th, tp, aa_t)
                vq = verdict(q, ql, qh, qp, aa_p, higher_is_better=False)
            print(f"| {arm} | {len(rs)} | {statistics.median(tput(rs)):,.0f} | {t:.3f} | [{tl:.3f}, {th:.3f}] | "
                  f"{tp:.2g} | {vt} | {statistics.median(p99(rs)):.1f} | {q:.3f} | [{ql:.3f}, {qh:.3f}] | "
                  f"{qp:.2g} | {vq} |")
        print()
        print("| arm | mean batch | largest | batches/s | sync+write ms per batch | share of window writing WAL | "
              "WAL peak MiB | WAL KiB per batch | checkpoints/s | p50 ms |")
        print("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
        for arm in arms:
            if arm not in here:
                continue
            rs = here[arm]
            secs = float(WINDOW)
            med = lambda f: statistics.median(f(r) for r in rs)
            batches = sum(int(r["batches"]) for r in rs)
            commits = sum(int(r["commits"]) for r in rs)
            wal_ms = sum(float(r["wal_write_ms"]) for r in rs)
            appended = sum(int(r["wal_appended"]) for r in rs)
            watched = sum(int(r["wal_batches"]) for r in rs)
            print(f"| {arm} | {commits / max(batches, 1):.1f} | {max(int(r['largest_batch']) for r in rs)} | "
                  f"{med(lambda r: int(r['batches']) / secs):.0f} | {wal_ms / max(batches, 1):.2f} | "
                  f"{100 * wal_ms / 1000 / (secs * len(rs)):.0f}% | "
                  f"{max(int(r['wal_peak']) for r in rs) / 2**20:.2f} | {appended / max(watched, 1) / 1024:.0f} | "
                  f"{med(lambda r: int(r['wal_shrinks']) / (secs + float(WARMUP))):.1f} | "
                  f"{med(lambda r: float(r['p50_us']) / 1000):.1f} |")
        print()


def main():
    cmd = sys.argv[1] if len(sys.argv) > 1 else ""
    if cmd == "run":
        run(sys.argv[2], int(sys.argv[3]) if len(sys.argv) > 3 else 12)
    elif cmd == "report":
        report(sys.argv[2:])
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
