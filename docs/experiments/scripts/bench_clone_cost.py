#!/usr/bin/env python3
"""The tree copy a batch against its sync, on databases of growing size
(issue #120, ADR 0011 condition 2, benchmark 0020). Standard library only.
Run from the repository root:

    python3 docs/experiments/scripts/bench_clone_cost.py run    <log> [MiB,...] [rounds]
    python3 docs/experiments/scripts/bench_clone_cost.py report <log>...

`run` builds `clone_cost` once (--release) and, for each size (10, 100,
1024 MiB by default), fills a fresh database under $TMPDIR, then runs
`rounds` (6) rounds of W1 from 1 and from 64 threads on it, the order of
the two flipping every round, and removes it. Before each size it waits
until the 1-minute load average is under CC_GATE (3; 0 turns it off). The
raw lines go to <log>; `report` turns them into a table of medians.
Environment: CC_THREADS ("1,64"), CC_GATE.
"""
import os
import platform
import statistics
import subprocess
import sys
import tempfile
import time

BINARY = os.path.join("target", "release", "clone_cost")
THREADS = os.environ.get("CC_THREADS", "1,64")
GATE = float(os.environ.get("CC_GATE", "3"))


def sh(cmd):
    return subprocess.run(cmd, capture_output=True, text=True, shell=True).stdout.strip()


def gate():
    waited = 0
    while GATE > 0 and os.getloadavg()[0] >= GATE and waited < 600:
        time.sleep(5)
        waited += 5
    return waited


def run(log, sizes, rounds):
    subprocess.run(["cargo", "build", "-q", "--release", "-p", "oakdb-bench", "--bin", "clone_cost"], check=True)
    cpu = sh("sysctl -n machdep.cpu.brand_string") or sh("grep -m1 'model name' /proc/cpuinfo")
    with open(log, "a") as out:
        out.write(f"# commit={sh('git rev-parse HEAD')} os={platform.platform()} cpu={cpu.replace(' ', '_')} "
                  f"power={sh('pmset -g batt | head -1')} started={time.strftime('%F %T %z')}\n")
        for mib in sizes:
            waited = gate()
            out.write(f"# size={mib} load1={os.getloadavg()[0]:.2f} gate_wait_s={waited}\n")
            out.flush()
            with tempfile.TemporaryDirectory(prefix="clonecost-") as d:
                p = subprocess.Popen([BINARY, d, str(mib), THREADS, str(rounds)], stdout=subprocess.PIPE, text=True)
                for line in p.stdout:
                    out.write(f"size={mib} {line.strip()} load1={os.getloadavg()[0]:.2f}\n")
                    out.flush()
                    print(f"{mib} MiB {line.strip()}", flush=True)
                if p.wait() != 0:
                    sys.exit(f"clone_cost failed at {mib} MiB")


def report(paths):
    rows = []
    for path in paths:
        for line in open(path):
            if line.startswith("size=") and " round=" in line:
                rows.append(dict(f.split("=", 1) for f in line.split()))
    by = {}
    for r in rows:
        by.setdefault((int(r["size"]), int(r["threads"])), []).append(r)
    med = lambda rs, k: statistics.median(float(r[k]) for r in rs)
    print("| DB | pages | threads | rounds | open ms | clone µs/batch | ns/page | sync µs/batch | "
          "clone ÷ sync (median) | (min–max) | probe clone µs | probe drop µs | commits/s |")
    print("|---|---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|---:|")
    for (size, threads), rs in sorted(by.items()):
        ratios = [float(r["ratio"]) for r in rs]
        pages = med(rs, "pages")
        clone = med(rs, "clone_us_per_batch")
        print(f"| {size} MiB | {pages:,.0f} | {threads} | {len(rs)} | {med(rs, 'open_ms'):,.0f} | {clone:,.1f} | "
              f"{clone * 1000 / pages:.2f} | {med(rs, 'sync_us_per_batch'):,.1f} | {statistics.median(ratios):.3f} | "
              f"{min(ratios):.3f}–{max(ratios):.3f} | {med(rs, 'probe_clone_us'):,.1f} | "
              f"{med(rs, 'probe_drop_us'):,.1f} | {med(rs, 'per_second'):,.0f} |")


def main():
    cmd = sys.argv[1] if len(sys.argv) > 1 else ""
    if cmd == "run":
        sizes = [int(s) for s in (sys.argv[3] if len(sys.argv) > 3 else "10,100,1024").split(",")]
        run(sys.argv[2], sizes, int(sys.argv[4]) if len(sys.argv) > 4 else 6)
    elif cmd == "report":
        report(sys.argv[2:])
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
