#!/usr/bin/env python3
"""Network multi-client benchmark: Oakdb's server against SQLite behind the
same protocol, 1 to 512 clients (issue #39, design 0029). Standard library
only.

Run from the repository root, with nothing else running (design 0029 G3):

    python3 docs/experiments/scripts/bench_network.py curve  <csv> [rounds] [plan] [--force]
    python3 docs/experiments/scripts/bench_network.py open   <csv> [rounds] [--out <csv>] [--force]
    python3 docs/experiments/scripts/bench_network.py costs  <csv> [rounds] [--force]
    python3 docs/experiments/scripts/bench_network.py claims <csv> [rounds] [--force]
    python3 docs/experiments/scripts/bench_network.py report <csv>... [--svg <prefix>]
    python3 docs/experiments/scripts/bench_network.py smoke

`curve` measures every point of a plan (`main`, the default, `quick` for
CI runners, or `netem` for the Linux loopback with a delay) `rounds` times
(10), the settings of a point taking turns in an order that flips every
round. `open` runs 64 clients in the open loop at 50, 80 and 95% of the
closed loop's 64-client N1 rate in the CSV (design 0029 Q4), writing to
the same CSV or to the one --out names. `costs` reads the
server's memory, threads and descriptors with 0 to 512 idle clients and
times connecting one after another (5 rounds, Q1). `claims` runs the
hypotheses written down before measuring (design 0029 Q11) with their A/A
controls in ABBA order (30 rounds) and prints the verdicts. `report`
prints Markdown tables and, with --svg, draws the charts. `smoke` is the
CI check (C7): a debug build, 4 clients, a 0.2 s window, one line.

Each round starts a fresh `net_server` (a new database with 10 000 rows
and 16 counters), runs `net_load` against it, asks the server for its
counts while it still runs (design 0029 F3), and stops it. The statistics
are those of `ab_versions.py`. Before measuring, the script stops if the
1-minute load average is over half the cores (G3); --force runs anyway.
"""
import csv
import os
import random
import statistics
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from ab_versions import mann_whitney, ratio_ci  # noqa: E402
import bench_concurrent as bc  # noqa: E402

PROFILE = os.environ.get("BENCH_PROFILE", "release")
BIN = os.path.join("target", PROFILE)
REST = 0.5  # seconds between rounds, for the disk to settle
# Overridable to try the script quickly; the records use the defaults.
WARMUP = os.environ.get("BENCH_WARMUP", "1")
WINDOW = os.environ.get("BENCH_WINDOW", "5")
PRELOAD, HOT = "10000", "16"

CLIENTS = [1, 2, 4, 8, 16, 32, 64, 128, 256, 512]
FIVE = [1, 16, 64, 256, 512]
WRITE = ["oak", "sqlite-s1", "sqlite-s2"]
# (workload, settings, client counts, extra clients): design 0029 Q2, Q3.
# A setting is a system and its disk: `oak-nosync` is Oakdb on a disk whose
# syncs do nothing, a reference line only.
PLANS = {
    "main": [
        ("n1", WRITE, CLIENTS, 0),
        ("n2", WRITE, CLIENTS, 0),
        ("n1", ["oak-nosync"], CLIENTS, 0),
        ("n3", WRITE, FIVE, 0),
        ("n4", WRITE, FIVE, 0),
        ("n5", WRITE, FIVE, 0),
        # 512 clients at work and 100 more knocking (Q2).
        ("n1", ["oak"], [512], 100),
    ],
    # A few points, for CI runners (`measure.yml`).
    "quick": [
        ("n1", WRITE, [1, 4, 16, 64], 0),
        ("n2", ["oak", "sqlite-s1"], [1, 16, 64], 0),
    ],
    # The Linux loopback with 125 µs each way (Q8): a few points.
    "netem": [
        ("n1", ["oak", "sqlite-s1"], [1, 16, 64], 0),
        ("n2", ["oak"], [1, 16, 64], 0),
    ],
}

# The claims, written before measuring (design 0029 Q11, G2): name, A (the
# baseline), B, and the rule for B/A. A side is (setting, workload,
# clients); `k1` is ticket 18's in-process SQL INSERT, 16 threads.
K1 = ("k1", "n1", 16)
CLAIMS = [
    ("H1 net/in-process 16", K1, ("oak", "n1", 16), "at least 0.90"),
    ("A/A oak n1 16", ("oak", "n1", 16), ("oak", "n1", 16), "same"),
    ("H2 oak n1 64/1", ("oak", "n1", 1), ("oak", "n1", 64), "greater"),
    ("A/A oak n1 1", ("oak", "n1", 1), ("oak", "n1", 1), "same"),
    ("A/A oak n1 64", ("oak", "n1", 64), ("oak", "n1", 64), "same"),
    ("H3 oak n2 512/64", ("oak", "n2", 64), ("oak", "n2", 512), "at least 0.80"),
    ("A/A oak n2 512", ("oak", "n2", 512), ("oak", "n2", 512), "same"),
    ("H4 oak/sqlite-s1 n1 64", ("sqlite-s1", "n1", 64), ("oak", "n1", 64), "greater"),
    ("H4 oak/sqlite-s2 n1 64", ("sqlite-s2", "n1", 64), ("oak", "n1", 64), "greater"),
    ("A/A sqlite-s1 n1 64", ("sqlite-s1", "n1", 64), ("sqlite-s1", "n1", 64), "same"),
]

FIELDS = ["kind", "label", "round", "server", "system", "fs", "workload", "clients", "mode", "rate",
          "extra", "window_s", "commits", "total_commits", "per_second", "errors", "retries",
          "unanswered", "p50_us", "p99_us", "p999_us", "mean_us", "thread_min", "thread_max",
          "connect_us", "connect_failures", "connect_retries", "rejected", "reject_us", "late_p99_us", "little",
          "load_cpu_us", "hot_sum", "engine_commits", "batches", "wal_syncs", "conflicts", "largest_batch",
          "batch_sizes", "server_cpu_us", "server_rss_kb", "server_rss_kb_mid", "server_threads_mid",
          "server_fds_mid", "load1", "hist", "late_hist"]


def build():
    flags = ["--release"] if PROFILE == "release" else []
    subprocess.run(["cargo", "build", "-q", *flags, "-p", "oakdb-bench", "--bin", "net_server", "--bin",
                    "net_load", "--bin", "concurrent_write"], check=True)


def gate(force):
    """Stops if the machine is busy (design 0029 G3)."""
    load, cores = os.getloadavg()[0], os.cpu_count() or 1
    if load > cores / 2:
        msg = f"load average {load:.1f} is over half of {cores} cores: something else is running"
        if not force:
            sys.exit(msg + "; stop it, or pass --force to measure anyway")
        print("warning: " + msg, file=sys.stderr)


def fields(line):
    return dict(f.split("=", 1) for f in line.split()[1:] if "=" in f) if line else {}


def rss_kb(pid):
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True)
    return out.stdout.strip()


def threads(pid):
    if sys.platform == "darwin":
        out = subprocess.run(["ps", "-M", "-p", str(pid)], capture_output=True, text=True)
        return str(max(len(out.stdout.splitlines()) - 1, 0))
    out = subprocess.run(["ps", "-o", "nlwp=", "-p", str(pid)], capture_output=True, text=True)
    return out.stdout.strip()


def fds(pid):
    if os.path.isdir(f"/proc/{pid}/fd"):
        return str(len(os.listdir(f"/proc/{pid}/fd")))
    out = subprocess.run(["lsof", "-p", str(pid)], capture_output=True, text=True)
    return str(max(len(out.stdout.splitlines()) - 1, 0))


def once(setting, workload, clients, seed, mode="closed", rate=None, extra=0, hold=None):
    """One round: a fresh server, one load run, the server's counts. Halfway
    through the window (or the idle hold) the server's memory, threads and
    file descriptors are read, with every client connected (design 0029
    Q1, C5)."""
    if setting == "k1":
        return k1(seed)
    system, fs = ("oak", "nosync") if setting == "oak-nosync" else (setting, "disk")
    with tempfile.TemporaryDirectory(prefix="net-") as d:
        server = subprocess.Popen(
            [os.path.join(BIN, "net_server"), "--server", "threads", "--system", system, "--fs", fs,
             "--port", "0", "--preload", PRELOAD, "--hot", HOT, "--data", d],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        try:
            port = server.stdout.readline().strip().removeprefix("port=")
            args = [os.path.join(BIN, "net_load"), "--port", port, "--workload", workload, "--clients",
                    str(clients), "--mode", mode, "--warmup", WARMUP, "--window", WINDOW, "--preload",
                    PRELOAD, "--hot", HOT, "--extra", str(extra), "--seed", str(seed)]
            if rate:
                args += ["--rate", f"{rate:.1f}"]
            if hold:
                args += ["--hold", str(hold)]
            load = subprocess.Popen(args, stdout=subprocess.PIPE, text=True)
            # Connecting takes a moment too; halfway is well inside. Idle
            # clients: until each has its thread on the server, or the hold
            # is nearly over.
            started = time.monotonic()
            time.sleep(float(WARMUP) + (hold or float(WINDOW)) / 2)
            while hold and int(threads(server.pid) or 0) < clients + IDLE_THREADS \
                    and time.monotonic() - started < float(WARMUP) + hold * 0.8:
                time.sleep(0.1)
            mid = {"server_rss_kb_mid": rss_kb(server.pid), "server_threads_mid": threads(server.pid),
                   "server_fds_mid": fds(server.pid)}
            out, _ = load.communicate()
            if load.returncode:
                raise subprocess.CalledProcessError(load.returncode, args, out)
            row = dict(f.split("=", 1) for f in out.split())
            row.update(mid)
            row["server_rss_kb"] = rss_kb(server.pid)
            server.stdin.write("stats\n")
            server.stdin.flush()
            stats = fields(server.stdout.readline())
            server.stdin.write("stop\n")
            server.stdin.flush()
            server.stdout.readline()
        finally:
            server.stdin.close()
            server.wait(timeout=60)
    # The engine's commits (preload included) are not the load's commits.
    stats["engine_commits"] = stats.pop("commits", "")
    stats.pop("connections", None)
    row.update(stats)
    row.update(server="threads", system=system, fs=fs, load1=f"{os.getloadavg()[0]:.2f}")
    time.sleep(REST)
    return row


def k1(seed):
    """Ticket 18's in-process SQL INSERT at 16 threads, the denominator of
    H1, measured in turn with the network (design 0029 F5, G2)."""
    with tempfile.TemporaryDirectory(prefix="k1-") as d:
        out = subprocess.run([os.path.join(BIN, "concurrent_write"), d, "oak-sql", "w1", "16", WARMUP,
                              WINDOW, PRELOAD, str(seed)], capture_output=True, text=True, check=True)
    r = dict(f.split("=", 1) for f in out.stdout.split())
    time.sleep(REST)
    return {"server": "in-process", "system": "k1", "fs": "disk", "workload": "n1", "clients": "16",
            "mode": "closed", "commits": r["commits"], "per_second": r["per_second"],
            "p50_us": r["p50_us"], "p99_us": r["p99_us"], "retries": r["retries"],
            "total_commits": r["total_commits"], "load1": f"{os.getloadavg()[0]:.2f}"}


class Writer:
    def __init__(self, path):
        new = not os.path.exists(path) or os.path.getsize(path) == 0
        self.file = open(path, "a", newline="")
        self.csv = csv.DictWriter(self.file, FIELDS, extrasaction="ignore")
        if new:
            self.csv.writeheader()

    def write(self, kind, label, r, row):
        self.csv.writerow({"kind": kind, "label": label, "round": r, **row})
        self.file.flush()


def show(row, r):
    print(f"{row['workload']} {row['clients']:>4} {row['system']}/{row['fs']:<7} {row['mode']:<6} r{r:<2} "
          f"{float(row['per_second']):9.1f}/s p99 {float(row['p99_us']) / 1000:7.2f} ms "
          f"err {row.get('errors', 0)} load {row['load1']}", flush=True)


def curve(path, rounds, plan):
    build()
    out = Writer(path)
    for workload, settings, counts, extra in PLANS[plan]:
        for clients in counts:
            for r in range(rounds):
                for setting in settings if r % 2 == 0 else list(reversed(settings)):
                    row = once(setting, workload, clients, seed=r + 1, extra=extra)
                    out.write("curve" if extra == 0 else "limit", plan, r, row)
                    show(row, r)


OPEN_CLIENTS = 64


def open_loop(path, rounds, out_path=None):
    """64 clients at 50, 80 and 95% of the closed-loop N1 rate of 64 clients
    (Q4). The rate of the same 64: the best of any client count (512's) is
    more than 64 clients can send, so every share was past the server's
    limit and the open loop measured only its queue (benchmark 0013, F1)."""
    rows = [r for r in bc.read([path]) if r["kind"] == "curve" and r["workload"] == "n1"
            and r["system"] == "oak" and r["fs"] == "disk"
            and int(r["clients"]) == OPEN_CLIENTS]
    if not rows:
        sys.exit(f"run the curve first: the open loop's rates come from its "
                 f"{OPEN_CLIENTS}-client N1 point")
    best = statistics.median(float(r["per_second"]) for r in rows)
    print(f"open loop: {OPEN_CLIENTS} clients, closed-loop rate {best:.0f}/s", flush=True)
    build()
    out = Writer(out_path or path)
    for share in [0.5, 0.8, 0.95]:
        for r in range(rounds):
            for mode, rate in ([("open", best * share), ("closed", None)] if r % 2 == 0
                               else [("closed", None), ("open", best * share)]):
                row = once("oak", "n1", OPEN_CLIENTS, seed=r + 1, mode=mode, rate=rate)
                out.write("open", f"{share:.2f}", r, row)
                show(row, r)


IDLE = [0, 1, 64, 256, 512]
# The server's threads with no client: main, accept, commit, signal, stdin.
IDLE_THREADS = 5


def costs(path, rounds):
    """What a connection costs (design 0029 Q1, C5): the server's memory,
    threads and descriptors with N clients connected and doing nothing,
    and connecting one after another."""
    build()
    out = Writer(path)
    for r in range(rounds):
        for clients in IDLE if r % 2 == 0 else list(reversed(IDLE)):
            row = once("oak", "n2", clients, seed=r + 1, mode="idle", hold=3)
            out.write("idle", "costs", r, row)
            print(f"idle {clients:>4} rss {row['server_rss_kb_mid']} kB threads {row['server_threads_mid']} "
                  f"fds {row['server_fds_mid']}", flush=True)
        row = once("oak", "n2", 1, seed=r + 1, mode="connect")
        out.write("connect", "costs", r, row)
        show(row, r)


def verdict(rule, lo, hi, p):
    if rule == "greater":
        return "holds" if lo > 1 and p < 0.05 else "does not hold"
    if rule.startswith("at least"):
        line = float(rule.split()[-1])
        return "holds" if lo >= line else "does not hold"
    return "control ok" if lo <= 1 <= hi and p > 0.1 else "control FAILED: noise, do not judge"


def claims(path, rounds):
    build()
    out = Writer(path)
    for name, a, b, rule in CLAIMS:
        once(*a, seed=0), once(*b, seed=0)  # warm-up
        xs, ys = [], []
        for r in range(rounds):
            order = [(a, xs, "A"), (b, ys, "B")] if r % 2 == 0 else [(b, ys, "B"), (a, xs, "A")]
            for side, into, tag in order:
                row = once(*side, seed=r + 1)
                out.write("claim", f"{name}|{tag}", r, row)
                into.append(float(row["per_second"]))
        print(claim_line(name, xs, ys, rule), flush=True)


def claim_line(name, xs, ys, rule):
    u, z, p = mann_whitney(xs, ys)
    lo, hi = ratio_ci(xs, ys, random.Random(1))
    ratio = statistics.median(ys) / statistics.median(xs)
    return (f"{name:<24} A {statistics.median(xs):9.1f}/s  B {statistics.median(ys):9.1f}/s  "
            f"B/A {ratio:.3f} [{lo:.3f}, {hi:.3f}]  p={p:.2e}  {verdict(rule, lo, hi, p)}")


def smoke():
    """CI (design 0029 C7): runs once, small; the numbers are not checked."""
    global WARMUP, WINDOW, PRELOAD, REST
    WARMUP, WINDOW, PRELOAD, REST = "0.05", "0.2", "200", 0
    build()
    for setting in ["oak", "sqlite-s1"]:
        row = once(setting, "n1", 4, seed=1)
        print(" ".join(f"{k}={row.get(k, '')}" for k in FIELDS[3:24]))
        if int(row["commits"]) == 0 or int(row["errors"]) or int(row["unanswered"]):
            sys.exit(f"{setting}: no commits, or errors: {row}")


# ---- report ----

def bc_hist(rows):
    """p50 and p99 in µs of the merged latency histograms of `rows`."""
    counts, n = {}, 0
    for r in rows:
        _, buckets = r["hist"].split(";", 1)
        for cell in filter(None, buckets.split(",")):
            b, c = map(int, cell.split(":"))
            counts[b] = counts.get(b, 0) + c
            n += c
    out, seen = {}, 0
    for b in sorted(counts):
        seen += counts[b]
        lo, hi = bucket_low(b), bucket_low(b + 1)
        for q in ("p50", "p99"):
            if q not in out and seen >= n * (0.5 if q == "p50" else 0.99):
                out[q] = lo if hi - lo == 1 else (lo + hi) / 2
    return out


def bucket_low(b):
    """`Histogram::bucket_low` of `net.rs`."""
    if b < 16:
        return b
    group, sub = divmod(b - 16, 16)
    return (16 + sub) << group


ORDER = ["oak", "oak-nosync", "k1", "sqlite-s1", "sqlite-s2"]
COLORS = {"oak": "#1b6ac9", "oak-nosync": "#1b6ac9", "k1": "#0b8a6a", "sqlite-s1": "#d2652d",
          "sqlite-s2": "#a63d12"}
LABELS = {"oak": "Oakdb server", "oak-nosync": "Oakdb server, no sync (not durable)",
          "k1": "Oakdb SQL in-process (K1)", "sqlite-s1": "SQLite S1 behind the protocol",
          "sqlite-s2": "SQLite S2 behind the protocol"}
STYLES = (ORDER, COLORS, LABELS, {"oak-nosync"})


def setting(row):
    return "oak-nosync" if row["system"] == "oak" and row.get("fs") == "nosync" else row["system"]


def points(rows, workload, field="per_second", kind="curve"):
    """{setting: {clients: [values]}}."""
    out = {}
    for row in rows:
        if row["kind"] == kind and row["workload"] == workload and row.get(field) not in (None, ""):
            out.setdefault(setting(row), {}).setdefault(int(row["clients"]), []).append(float(row[field]))
    return out


def table(pts, fmt):
    settings = [s for s in ORDER if s in pts]
    rng = random.Random(1)
    print("| clients | " + " | ".join(settings) + " |")
    print("|---:|" + "---:|" * len(settings))
    for c in sorted({c for s in settings for c in pts[s]}):
        cells = []
        for s in settings:
            xs = pts[s].get(c)
            if not xs:
                cells.append("")
                continue
            m, lo, hi = bc.median_ci(xs, rng)
            cells.append(f"{fmt(m)} [{fmt(lo)}, {fmt(hi)}]")
        print(f"| {c} | " + " | ".join(cells) + " |")
    print()


def batch_table(rows):
    print("| clients | batches | mean batch | largest | full (128) batches | Little N/(XR) |")
    print("|---:|---:|---:|---:|---:|---:|")
    by = {}
    for row in rows:
        if row["kind"] == "curve" and row["workload"] == "n1" and setting(row) == "oak":
            by.setdefault(int(row["clients"]), []).append(row)
    for c in sorted(by):
        batches = sum(int(r["batches"] or 0) for r in by[c])
        # Batches are counted over the server's life, preload and warm-up
        # included, so they are set against the engine's commits.
        commits = sum(int(r["engine_commits"] or 0) for r in by[c])
        largest = max(int(r["largest_batch"] or 0) for r in by[c])
        full = sum(int((r["batch_sizes"] or "0").split(";")[-1]) for r in by[c])
        little = statistics.median(float(r["little"]) for r in by[c] if r["little"])
        print(f"| {c} | {batches} | {commits / max(batches, 1):.1f} | {largest} | {full} | {little:.2f} |")
    print()


def extra_table(rows, workloads):
    print("| workload | setting | clients | ops/s | retries per op | errors | hot sum = all commits |")
    print("|---|---|---:|---:|---:|---:|---|")
    by = {}
    for row in rows:
        if row["kind"] == "curve" and row["workload"] in workloads:
            by.setdefault((row["workload"], setting(row), int(row["clients"])), []).append(row)
    for (w, s, c), rs in sorted(by.items(), key=lambda kv: (kv[0][0], ORDER.index(kv[0][1]), kv[0][2])):
        tput = statistics.median(float(r["per_second"]) for r in rs)
        retries = sum(int(r["retries"]) for r in rs) / max(sum(int(r["total_commits"]) for r in rs), 1)
        hot = "" if w != "n5" else ("yes" if all(r["hot_sum"] == r["total_commits"] for r in rs) else "NO")
        print(f"| {w} | {s} | {c} | {tput:.1f} | {retries:.3f} | {sum(int(r['errors']) for r in rs)} | {hot} |")
    print()


def claims_table(rows):
    by = {}
    for row in rows:
        if row["kind"] == "claim":
            name, side = row["label"].split("|")
            by.setdefault(name, {"A": [], "B": []})[side].append(float(row["per_second"]))
    print("| claim | A median | B median | B/A | 95% CI | p | verdict |")
    print("|---|---:|---:|---:|---|---:|---|")
    for name, _, _, rule in CLAIMS:
        if name not in by:
            continue
        xs, ys = by[name]["A"], by[name]["B"]
        _, _, p = mann_whitney(xs, ys)
        lo, hi = ratio_ci(xs, ys, random.Random(1))
        print(f"| {name} | {statistics.median(xs):.1f} | {statistics.median(ys):.1f} | "
              f"{statistics.median(ys) / statistics.median(xs):.3f} | [{lo:.3f}, {hi:.3f}] | {p:.2e} | "
              f"{verdict(rule, lo, hi, p)} |")
    print()


def report(paths, svg):
    rows = bc.read(paths)
    loads = [float(r["load1"]) for r in rows if r.get("load1")]
    if loads:
        print(f"load average (1 min) during rounds: median {statistics.median(loads):.1f}, "
              f"min {min(loads):.1f}, max {max(loads):.1f}\n")
    # SQLite's busy timeouts come back as 0x20 and are retried (G1); a round
    # with any is marked, not thrown away (G4). So is a round with errors or
    # requests left unanswered.
    marked = [r for r in rows if r["system"].startswith("sqlite") and r.get("retries") not in (None, "", "0")
              or r.get("errors") not in (None, "", "0") or r.get("unanswered") not in (None, "", "0")]
    print(f"rounds marked (SQLite busy timeouts, errors or unanswered requests; kept): {len(marked)}")
    for r in marked[:30]:
        print(f"- {r['kind']} {r['label']} round {r['round']}: {setting(r)} {r['workload']} {r['clients']} "
              f"clients, retries {r['retries']}, errors {r.get('errors')}, unanswered {r.get('unanswered')}")
    print()
    ms = lambda v: f"{v / 1000:,.2f}"
    for workload in ["n1", "n2"]:
        if points(rows, workload):
            print(f"### {workload}: requests a second, median [95% CI]\n")
            table(points(rows, workload), lambda v: f"{v:,.0f}")
            print(f"### {workload}: p99 latency in ms (closed loop: may understate), median [95% CI]\n")
            table(points(rows, workload, "p99_us"), ms)
            print(f"### {workload}: server process CPU in s (preload, warm-up and window), median [95% CI]\n")
            table(points(rows, workload, "server_cpu_us"), lambda v: f"{v / 1e6:,.2f}")
    if any(r["kind"] == "curve" and r["workload"] == "n1" and setting(r) == "oak" for r in rows):
        print("### Oakdb batches over the network (n1)\n")
        batch_table(rows)
    if any(r["workload"] in ("n3", "n4", "n5") for r in rows):
        print("### n3 to n5\n")
        extra_table(rows, ("n3", "n4", "n5"))
    limit = [r for r in rows if r["kind"] == "limit"]
    if limit:
        print("### Past the limit: 512 at work, 100 knocking\n")
        print("| round | req/s | p99 ms | turned away | mean ms to 0x45 |")
        print("|---:|---:|---:|---:|---:|")
        for r in limit:
            n = int(r["rejected"])
            print(f"| {r['round']} | {float(r['per_second']):,.0f} | {ms(float(r['p99_us']))} | {n} | "
                  f"{int(r['reject_us']) / max(n, 1) / 1000:.2f} |")
        print()
    idle = [r for r in rows if r["kind"] == "idle"]
    if idle:
        print("### Idle connections: the server, all clients connected, median\n")
        print("| clients | RSS MB | threads | descriptors | KB a connection (over 0) |")
        print("|---:|---:|---:|---:|---:|")
        by = {}
        for r in idle:
            by.setdefault(int(r["clients"]), []).append(r)
        med = lambda rs, f: statistics.median(float(r[f]) for r in rs)
        base = med(by[0], "server_rss_kb_mid") if 0 in by else None
        for c in sorted(by):
            rss = med(by[c], "server_rss_kb_mid")
            per = f"{(rss - base) / c:.0f}" if base is not None and c else ""
            print(f"| {c} | {rss / 1024:.1f} | {med(by[c], 'server_threads_mid'):.0f} | "
                  f"{med(by[c], 'server_fds_mid'):.0f} | {per} |")
        print()
    conn = [r for r in rows if r["kind"] == "connect"]
    if conn:
        h = bc_hist(conn)
        print("### Connecting one after another (connect, HELLO, READY, close)\n")
        print(f"connections a second, median {statistics.median(float(r['per_second']) for r in conn):,.0f}; "
              f"p50 {h.get('p50', 0):.0f} µs, p99 {h.get('p99', 0):.0f} µs\n")
    opened = [r for r in rows if r["kind"] == "open"]
    if opened:
        print("### Open against closed loop, 64 clients n1\n")
        print("| share of best | mode | req/s | p50 ms | p99 ms | p99 late sending ms |")
        print("|---:|---|---:|---:|---:|---:|")
        by = {}
        for r in opened:
            by.setdefault((r["label"], r["mode"]), []).append(r)
        for (share, mode), rs in sorted(by.items()):
            med = lambda f: statistics.median(float(r[f]) for r in rs)
            print(f"| {share} | {mode} | {med('per_second'):,.0f} | {ms(med('p50_us'))} | "
                  f"{ms(med('p99_us'))} | {ms(med('late_p99_us'))} |")
        print()
    if any(r["kind"] == "claim" for r in rows):
        print("### Claims\n")
        claims_table(rows)
    if svg:
        for workload in ["n1", "n2"]:
            pts = points(rows, workload)
            if pts:
                bc.svg_lines(pts, f"Requests a second ({workload}), median and 95% CI", "requests / s",
                             f"{svg}-{workload}-throughput.svg", "clients", STYLES)
                p99 = {s: {c: [v / 1000 for v in vs] for c, vs in cs.items()}
                       for s, cs in points(rows, workload, "p99_us").items()}
                bc.svg_lines(p99, f"p99 latency ({workload}), median and 95% CI", "ms",
                             f"{svg}-{workload}-p99.svg", "clients", STYLES)


def main():
    args = sys.argv[1:]
    force = "--force" in args
    args = [a for a in args if a != "--force"]
    cmd = args[0] if args else ""
    if cmd == "curve":
        gate(force)
        curve(args[1], int(args[2]) if len(args) > 2 else 10, args[3] if len(args) > 3 else "main")
    elif cmd == "open":
        out = None
        if "--out" in args:
            at = args.index("--out")
            out = args[at + 1]
            args = args[:at] + args[at + 2:]
        gate(force)
        open_loop(args[1], int(args[2]) if len(args) > 2 else 10, out)
    elif cmd == "costs":
        gate(force)
        costs(args[1], int(args[2]) if len(args) > 2 else 5)
    elif cmd == "claims":
        gate(force)
        claims(args[1], int(args[2]) if len(args) > 2 else 30)
    elif cmd == "report":
        svg = None
        if "--svg" in args:
            at = args.index("--svg")
            svg = args[at + 1]
            args = args[:at] + args[at + 2:]
        report(args[1:], svg)
    elif cmd == "smoke":
        smoke()
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
