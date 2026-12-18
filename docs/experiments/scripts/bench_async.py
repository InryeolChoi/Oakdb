#!/usr/bin/env python3
"""Ticket 28's A/B: the thread-per-connection server against the async one
(issue #66, design 0030 Q9, Q10). Standard library only; the helpers come
from bench_network.py next to it.

    python3 docs/experiments/scripts/bench_async.py run    <csv> [rounds] [--force]
    python3 docs/experiments/scripts/bench_async.py report <csv>...
    python3 docs/experiments/scripts/bench_async.py smoke

`run` goes on from where it stopped: a round already in the CSV is not
run again. It measures, for every load and client count, `rounds` rounds of each
server (10 by default) in turns A B, B A, A B, ..., so heat and background
work fall on both alike. Each server's rounds split in two by their place
in the pair (first or second) for the A/A control: a difference between
the servers' medians counts only if it is bigger than the largest
difference between a round of one half and a round of the other, on
either server (design 0030 Q10).

Loads (design 0030 Q10):
  w1  point reads (`n2`), no sync: what handling a connection costs
  w2  autocommit INSERTs (`n1`): the commit thread and the disk decide
  w3  idle clients, half of them inside a transaction they began: the
      server's memory per connection
  w4bK  w1's point readers and K more clients reading the whole table
      over and over (issue #96, design 0033 Q1): how long the point reads
      wait behind the big ones (H6). The big readers are counted apart
      (`big_` fields). Measure it with AB_PRELOAD=100000, with w1 in the
      same run as the baseline.

Rounds are 5 s of warm-up and 30 s counted (design 0030 Q10). Around each
round the server's CPU time and context switches are read before the
load generator starts and after it ends: their growth over the requests
the load sent is what one request costs the server (H5). Both servers
and the load generator get one worker thread per core, written down with
the machine, the commit and the limits in <csv>.env (Q1, Q9).

Every round's clients are tasks of the load generator's async driver,
for both servers, so the client side is the same and can reach 10 000
(macOS lets a process have about 4 096 threads). The thread server past
that limit refuses some clients: `connect_failures` says how many.

Run it under `caffeinate -dims`: a round the machine slept through is
marked failed, since its clocks stopped (first run, 2026-12-12).

Rounds of 2 000 clients or more wait until the TIME_WAIT sockets they
left are mostly gone, so the next round finds free ephemeral ports.

The tail-latency investigation (issue #95, design 0037) adds:
  - more than two sides, run in turns (order reversed every other
    round); each is compared with the first, and A/A is every side's
    even rounds against its odd ones, as two sides always had it;
  - options after a side, split by `;` (no commas):
      AB_SIDES="base=target/release:async,lg2=target/release:async;load_workers=2"
    load_workers=N   the load generator's worker threads (default: cores)
    server_workers=N the async server's worker threads (default: cores)
    load_bg=1        the load generator under `taskpolicy -b` (macOS:
                     pushed toward the efficiency cores)
    env=KEY=VALUE    a variable for the server, as many as needed
                     (design 0037 Q5 used it for the hidden OAKDB_TOKIO_*
                     knobs; ticket 28-9-1 removed them, and the server now
                     ignores those variables)
  - on request, a wait before each round until the load average is
    under AB_MAX_LOAD and TIME_WAIT under AB_MAX_TIME_WAIT, for at most
    10 minutes (else the round is marked failed). Off unless one of the
    two is set (the other then defaults to 3 or 2 000), so older commands
    run as they did; `gate_wait_s` is empty when it is off;
  - columns for how evenly the clients were served (client_p1,
    client_p50, thread_min, thread_max, client_hist), the server's
    involuntary context switches, the load generator's context switches,
    the side's options and the power source; and the scheduler's view
    of both processes: time ready but waiting for a core (`runnable`),
    and, on macOS, CPU time on performance cores (`pcore`) over all CPU
    time from the same source (`rcpu`). macOS's `nivcsw` is all switches
    less BSD-layer sleeps, so not "involuntary" there: read `runnable`.
"""

import csv
import math
import os
import statistics
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench_network as bn  # noqa: E402

# The two sides of the A/B: a name each, and the server it runs from which
# build. AB_SIDES="before=/other/target/release:async,after=target/release:async"
# sets them, to set one build's async server against another's (issue
# #108, design 0034 Q5); the default is ticket 28's threads against async.
def parse_sides(text):
    """AB_SIDES as {name: (build path, server kind, options)}: two sides or
    more, or none. Options follow the kind, split by `;` (design 0037)."""
    sides = {}
    for side in filter(None, text.split(",")):
        head, *opts = side.split(";")
        name, sep, rest = head.partition("=")
        path, sep2, kind = rest.rpartition(":")
        if not (name and sep and sep2 and path and kind in ("threads", "async")):
            sys.exit(f"AB_SIDES: {side!r} is not name=path:threads|async[;option...]")
        options = {"env": {}}
        for opt in opts:
            key, eq, value = opt.partition("=")
            if key == "env" and "=" in value:
                k, _, v = value.partition("=")
                options["env"][k] = v
            elif key in ("load_workers", "server_workers") and value.isdigit() and int(value) > 0:
                options[key] = value
            elif key == "load_bg" and value in ("0", "1"):
                options[key] = value == "1"
            else:
                sys.exit(f"AB_SIDES: {side!r}: unknown option {opt!r}")
        sides[name] = (path, kind, options)
    if len(sides) == 1:
        sys.exit("AB_SIDES names 1 side; an A/B needs two or more")
    return sides


SIDES = parse_sides(os.environ.get("AB_SIDES", ""))
SERVERS = list(SIDES) or ["threads", "async"]
A, B = SERVERS[:2]


def server_bin(side):
    """The build a side's server runs from, its kind and its options."""
    return SIDES.get(side, (bn.BIN, side, {"env": {}}))
CLIENTS = [int(c) for c in os.environ.get("AB_CLIENTS", "1,16,64,512,2000,10000").split(",")]
IDLE = [0] + CLIENTS
LOADS = os.environ.get("AB_LOADS", "w1,w2,w3").split(",")
WORKLOAD = {"w1": "n2", "w2": "n1"}


def big(load):
    """How many big readers a load has: K of w4bK, none for the others."""
    return int(load[3:]) if load.startswith("w4b") else 0


def workload(load):
    return "n2" if big(load) else WORKLOAD.get(load, "n1")
WARMUP = os.environ.get("AB_WARMUP", "5")
WINDOW = os.environ.get("AB_WINDOW", "30")
WORKERS = str(os.cpu_count() or 1)
HOLD = float(os.environ.get("AB_HOLD", "5"))
PRELOAD = os.environ.get("AB_PRELOAD", "10000")
HOT = "16"
# The server's file descriptors: the limit plus its margin must stay
# under macOS's OPEN_MAX of 10 240 (rlimit.rs).
MAX_CONNECTIONS = str(max(CLIENTS) + 100)
MANY = 2000
TIME_WAIT_LEFT = 1000
TIME_WAIT_MAX_S = 90
LOAD_TIMEOUT_S = 600

FIELDS = ["kind", "ts", "round", "slot", "server", "load", "workload", "clients", "driver", "window_s",
          "commits", "total_commits", "per_second", "errors", "retries", "unanswered", "p50_us", "p99_us", "p999_us",
          "mean_us", "connect_us", "connect_failures", "connect_retries", "little", "load_cpu_us",
          "engine_commits", "batches", "wal_syncs", "largest_batch", "server_cpu_us",
          "server_cpu_run_us", "server_csw_run", "idle_in_transaction", "workers",
          "server_rss_kb", "server_rss_kb_mid", "server_threads_mid", "connections_mid",
          "time_wait_before", "load1", "big", "big_commits", "big_total", "big_per_second", "big_p50_us",
          "big_p99_us", "big_rows", "preload", "failed", "hist", "big_hist",
          # design 0037 Q2
          "thread_min", "thread_max", "client_p1", "client_p50", "server_nivcsw_run", "load_csw",
          "load_nivcsw", "load_workers", "server_workers", "load_bg", "server_env", "power",
          "gate_wait_s", "server_runnable_run_us", "server_rcpu_run_us", "server_pcore_run_us",
          "load_runnable_us", "load_rcpu_us", "load_pcore_us", "client_hist"]
# The quiet gate is opt-in (PR #112 review B2): a 4-vCPU runner's load
# average after 2 000 thread clients would hold every later round.
GATE = "AB_MAX_LOAD" in os.environ or "AB_MAX_TIME_WAIT" in os.environ
MAX_LOAD = float(os.environ.get("AB_MAX_LOAD", "3"))
MAX_TIME_WAIT = int(os.environ.get("AB_MAX_TIME_WAIT", "2000"))
GATE_MAX_S = 600


def power():
    """Where the power comes from (macOS): 'AC Power' or 'Battery Power'."""
    if sys.platform != "darwin":
        return ""
    out = subprocess.run(["pmset", "-g", "batt"], capture_output=True, text=True).stdout
    return out.split("'")[1] if out.count("'") >= 2 else ""


def quiet():
    """Waits until the machine is quiet enough for a round (design 0037
    Q6): load average under AB_MAX_LOAD and TIME_WAIT under
    AB_MAX_TIME_WAIT. Returns the seconds waited, None if it never got
    there, or "" if the gate is off."""
    if not GATE:
        return ""
    began = time.monotonic()
    while os.getloadavg()[0] >= MAX_LOAD or time_wait() >= MAX_TIME_WAIT:
        if time.monotonic() - began > GATE_MAX_S:
            return None
        time.sleep(5)
    return round(time.monotonic() - began, 1)


def time_wait():
    """TCP sockets in TIME_WAIT on this machine."""
    out = subprocess.run(["netstat", "-an", "-p", "tcp"] if sys.platform == "darwin" else
                         ["netstat", "-ant"], capture_output=True, text=True)
    return sum("TIME_WAIT" in line for line in out.stdout.splitlines())


def drain():
    """Waits until most TIME_WAIT sockets are gone, for at most 90 s."""
    began = time.monotonic()
    while time_wait() > TIME_WAIT_LEFT and time.monotonic() - began < TIME_WAIT_MAX_S:
        time.sleep(2)


def ask(server, line):
    server.stdin.write(line + "\n")
    server.stdin.flush()
    return bn.fields(server.stdout.readline())


def once(side, load, clients, seed):
    """One round: a fresh server, one load run, the server's counts. With
    every client connected (halfway through the window, or once the server
    counts them all for idle clients), the server's memory and threads are
    read."""
    wl = workload(load)
    build, kind, options = server_bin(side)
    waited = quiet()
    wall, mono = time.time(), time.monotonic()
    load_workers = options.get("load_workers", WORKERS)
    server_workers = options.get("server_workers", WORKERS)
    row = {"ts": time.strftime("%H:%M:%S"), "server": side, "load": load, "workload": wl, "clients": clients,
           "preload": PRELOAD,
           "time_wait_before": time_wait(), "load_workers": load_workers,
           "server_workers": server_workers if kind == "async" else "",
           "load_bg": int(options.get("load_bg", False)),
           "server_env": " ".join(f"{k}={v}" for k, v in sorted(options["env"].items())),
           "power": power(), "gate_wait_s": "" if waited is None else waited}
    if waited is None:
        row["failed"] = "machine stayed busy"
    with tempfile.TemporaryDirectory(prefix="ab-") as d:
        server = subprocess.Popen(
            [os.path.join(build, "net_server"), "--server", kind,
             *(["--async-workers", server_workers] if kind == "async" else []),
             "--system", "oak", "--fs", "disk", "--port", "0", "--max-connections", MAX_CONNECTIONS, "--preload", PRELOAD,
             "--hot", HOT, "--data", d],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
            env={**os.environ, **options["env"]})
        try:
            port = server.stdout.readline().strip().removeprefix("port=")
            before = ask(server, "stats")
            if clients == 0:
                time.sleep(float(WARMUP) + HOLD / 2)
                stats = ask(server, "stats")
                row.update(server_rss_kb_mid=bn.rss_kb(server.pid),
                           server_threads_mid=bn.threads(server.pid),
                           connections_mid=stats.get("connections", "0"))
            else:
                args = [*(["taskpolicy", "-b"] if options.get("load_bg") else []),
                        os.path.join(bn.BIN, "net_load"), "--port", port, "--workload", wl,
                        "--clients", str(clients), "--warmup", WARMUP, "--preload", PRELOAD, "--hot",
                        HOT, "--seed", str(seed), "--driver", "async", "--workers", load_workers]
                if load == "w3":
                    row["idle_in_transaction"] = clients // 2
                    args += ["--mode", "idle", "--hold", str(HOLD), "--window", "0",
                             "--idle-in-transaction", str(clients // 2)]
                else:
                    args += ["--window", WINDOW, "--big", str(big(load))]
                lg = subprocess.Popen(args, stdout=subprocess.PIPE, text=True)
                started = time.monotonic()
                if load == "w3":
                    # Until the server counts every client, or the hold is
                    # nearly over: connecting 10 000 takes a while.
                    stats = {}
                    while time.monotonic() - started < float(WARMUP) + HOLD * 0.8:
                        stats = ask(server, "stats")
                        if int(stats.get("connections", "0")) >= clients:
                            break
                        time.sleep(0.2)
                else:
                    time.sleep(float(WARMUP) + float(WINDOW) / 2)
                    stats = ask(server, "stats")
                row.update(server_rss_kb_mid=bn.rss_kb(server.pid),
                           server_threads_mid=bn.threads(server.pid),
                           connections_mid=stats.get("connections", ""))
                try:
                    out, _ = lg.communicate(timeout=LOAD_TIMEOUT_S)
                except subprocess.TimeoutExpired:
                    lg.kill()
                    out, _ = lg.communicate()
                    row["failed"] = "load generator timed out"
                if lg.returncode and "failed" not in row:
                    row["failed"] = f"load generator exited {lg.returncode}"
                if out.strip():
                    row.update(dict(f.split("=", 1) for f in out.split() if "=" in f))
            row["server_rss_kb"] = bn.rss_kb(server.pid)
            stats = ask(server, "stats")
            server.stdin.write("stop\n")
            server.stdin.flush()
            server.stdout.readline()
        finally:
            server.stdin.close()
            try:
                server.wait(timeout=60)
            except subprocess.TimeoutExpired:
                server.kill()
                row["failed"] = (row.get("failed", "") + " server did not stop").strip()
    for field, key in [("server_cpu_run_us", "server_cpu_us"), ("server_csw_run", "server_csw"),
                       ("server_nivcsw_run", "server_nivcsw"),
                       ("server_runnable_run_us", "server_runnable_us"),
                       ("server_rcpu_run_us", "server_rcpu_us"), ("server_pcore_run_us", "server_pcore_us")]:
        if stats.get(key) and before.get(key):
            row[field] = int(stats[key]) - int(before[key])
    row["workers"] = server_workers if kind == "async" else WORKERS
    row["engine_commits"] = stats.pop("commits", "")
    stats.pop("connections", None)
    row.update({k: v for k, v in stats.items() if k in FIELDS})
    row["load1"] = f"{os.getloadavg()[0]:.2f}"
    # macOS's monotonic clock stops while the machine sleeps; the wall
    # clock does not. A round the machine slept through is not a round.
    slept = (time.time() - wall) - (time.monotonic() - mono)
    if slept > 5:
        row["failed"] = (row.get("failed", "") + f" machine slept {slept:.0f} s").strip()
    time.sleep(bn.REST)
    if clients >= MANY:
        drain()
    return row


class Writer:
    def __init__(self, path):
        new = not os.path.exists(path) or os.path.getsize(path) == 0
        if not new:
            # Appending to a CSV of other columns would shift every field
            # (PR #112 review S3).
            with open(path, newline="") as f:
                header = next(csv.reader(f), [])
            if header != FIELDS:
                sys.exit(f"{path} has other columns than this script writes; "
                         "write to another file")
        self.file = open(path, "a", newline="")
        self.csv = csv.DictWriter(self.file, FIELDS, extrasaction="ignore")
        if new:
            self.csv.writeheader()

    def write(self, row):
        self.csv.writerow(row)
        self.file.flush()


def environment(path):
    """What the round ran on (design 0030 Q9), written next to the CSV."""
    def sh(*cmd):
        try:
            return subprocess.run(cmd, capture_output=True, text=True).stdout.strip()
        except OSError:
            return ""
    mac = sys.platform == "darwin"
    lines = {
        "commit": sh("git", "rev-parse", "HEAD"),
        "dirty": sh("git", "status", "--short", "--untracked-files=no"),
        "cpu": sh("sysctl", "-n", "machdep.cpu.brand_string") if mac else
        sh("sh", "-c", "grep -m1 'model name' /proc/cpuinfo"),
        "cores": str(os.cpu_count()),
        "os": sh("sw_vers") .replace("\n", "; ") if mac else sh("uname", "-sr"),
        "kernel": sh("uname", "-v"),
        "power": sh("pmset", "-g", "batt").replace("\n", "; ") if mac else "",
        "ulimit_n": sh("sh", "-c", "ulimit -n"),
        "maxfilesperproc": sh("sysctl", "-n", "kern.maxfilesperproc") if mac else
        sh("cat", "/proc/sys/fs/nr_open"),
        "threads_per_process": sh("sysctl", "-n", "kern.num_taskthreads") if mac else
        sh("cat", "/proc/sys/kernel/threads-max"),
        "somaxconn": sh("sysctl", "-n", "kern.ipc.somaxconn") if mac else
        sh("cat", "/proc/sys/net/core/somaxconn"),
        "ephemeral_ports": (sh("sysctl", "-n", "net.inet.ip.portrange.first") + "-" +
                            sh("sysctl", "-n", "net.inet.ip.portrange.last")) if mac else
        sh("cat", "/proc/sys/net/ipv4/ip_local_port_range"),
        "workers": WORKERS,
        "sides": ",".join(f"{n}={p}:{k}" + "".join(
            f";{o}={v}" for o, v in opts.items() if o != "env") + "".join(
            f";env={ek}={ev}" for ek, ev in opts["env"].items())
            for n, (p, k, opts) in SIDES.items()),
        "warmup_s": WARMUP, "window_s": WINDOW, "hold_s": str(HOLD), "preload": PRELOAD,
        "clients": ",".join(map(str, CLIENTS)), "loads": ",".join(LOADS),
        "max_connections": MAX_CONNECTIONS, "profile": bn.PROFILE,
        "started": time.strftime("%Y-%m-%d %H:%M:%S %z"), "load1": f"{os.getloadavg()[0]:.2f}",
    }
    with open(path + ".env", "a") as f:
        for k, v in lines.items():
            f.write(f"{k}={v}\n")


def done(path):
    """The rounds already in the CSV, to go on from where a run stopped."""
    if not os.path.exists(path):
        return set()
    with open(path, newline="") as f:
        return {(r["load"], int(r["clients"]), int(r["round"]), r["server"])
                for r in csv.DictReader(f) if r.get("kind") == "ab"}


def run(path, rounds):
    bn.build()
    # The column check comes first, so that a CSV this script refuses does
    # not get lines added to its <csv>.env (PR #112 re-review, 28-9-1).
    out = Writer(path)
    environment(path)
    skip = done(path)
    if skip:
        print(f"going on: {len(skip)} rounds already in {path}", flush=True)
    for load in LOADS:
        for clients in (IDLE if load == "w3" else CLIENTS):
            for r in range(rounds):
                order = SERVERS if r % 2 == 0 else SERVERS[::-1]
                for slot, side in enumerate(order):
                    if (load, clients, r, side) in skip:
                        continue
                    row = once(side, load, clients, seed=r + 1)
                    row.update(kind="ab", round=r, slot=slot)
                    out.write(row)
                    print(f"{load} clients={clients} round={r} {side}: "
                          f"per_second={row.get('per_second', '')} p99_us={row.get('p99_us', '')} "
                          f"rss_mid={row.get('server_rss_kb_mid', '')} "
                          f"connect_failures={row.get('connect_failures', '')} "
                          f"{row.get('failed', '')}", flush=True)


def smoke():
    """Builds and runs one short round of each load on each server."""
    global WARMUP, WINDOW, HOLD, PRELOAD
    WARMUP, WINDOW, HOLD, PRELOAD = "0.1", "0.3", 0.3, "200"
    bn.build()
    for load in LOADS + ["w4b2"]:
        for side in SERVERS:
            row = once(side, load, 4, seed=1)
            assert not row.get("failed"), row
            assert row.get("server_csw_run", 0) > 0 and "server_cpu_run_us" in row, row
            assert "server_nivcsw_run" in row and row.get("power") is not None, row
            if load != "w3":
                assert row.get("client_hist") and row.get("load_csw"), row
            if load == "w3":
                assert row["connections_mid"] == "4", row
            else:
                assert int(row["commits"]) > 0, row
                assert row["errors"] == "0" and row["connect_failures"] == "0", row
            if big(load):
                assert int(row["big_commits"]) > 0, row
                assert int(row["big_rows"]) == int(row["big_total"]) * int(PRELOAD), row
            print(f"smoke {load} {side}: ok", flush=True)


# ---- report ----

def read(paths):
    rows = []
    for p in paths:
        with open(p, newline="") as f:
            rows += [r for r in csv.DictReader(f) if r["kind"] == "ab"]
    return rows


def num(r, field):
    v = r.get(field, "")
    return float(v) if v not in ("", None) else None


def values(rows, server, load, clients, field, slot=None):
    return [v for r in rows
            if r["server"] == server and r["load"] == load and int(r["clients"]) == clients
            and (slot is None or int(r["slot"]) == slot) and not r.get("failed")
            for v in [num(r, field)] if v is not None]


def ratio(a, b):
    return statistics.median(b) / statistics.median(a) if a and b and statistics.median(a) else None


def aa(rows, server, load, clients, field):
    """A server against itself: the largest ratio between one of its rounds
    in an even round and one in an odd round (design 0030 Q10: "the
    largest difference A/A showed"; review P7 of PR #91). With two sides
    that is its rounds that went first in their pair against those that
    went second, as it always was; with more, the order flips the same
    way (design 0037). Returned as a ratio above 1, or None."""
    def half(parity):
        return [v for r in rows
                if r["server"] == server and r["load"] == load and int(r["clients"]) == clients
                and int(r["round"]) % 2 == parity and not r.get("failed")
                for v in [num(r, field)] if v is not None]
    first, second = half(0), half(1)
    pairs = [max(a, b) / min(a, b) for a in first for b in second if a > 0 and b > 0]
    return max(pairs) if pairs else None


def spread(r):
    return abs(math.log(r)) if r else 0.0


def compare(rows, load, field, fmt):
    print(f"\n### {load} {field}\n")
    print(f"| clients | {A} (min–max) | {B} (min–max) | {B} ÷ {A} | A/A {A} (largest) | A/A {B} (largest) | verdict |")
    print("|---|---|---|---|---|---|---|")
    for clients in sorted({int(r["clients"]) for r in rows if r["load"] == load}):
        a = values(rows, A, load, clients, field)
        b = values(rows, B, load, clients, field)
        cell = (lambda xs: f"{fmt(statistics.median(xs))} ({fmt(min(xs))}–{fmt(max(xs))})"
                if xs else "–")
        ab = ratio(a, b)
        aa_a, aa_b = aa(rows, A, load, clients, field), aa(rows, B, load, clients, field)
        noise = max(spread(aa_a), spread(aa_b))
        verdict = ("–" if ab is None else "difference" if spread(ab) > noise else "within A/A")
        f2 = lambda x: f"{x:.3f}" if x else "–"  # noqa: E731
        print(f"| {clients} | {cell(a)} | {cell(b)} | {f2(ab)} | {f2(aa_a)} | {f2(aa_b)} | {verdict} |")


def per_request(rows, server, load, clients, field, slot=None):
    return [v / n for r in rows
            if r["server"] == server and r["load"] == load and int(r["clients"]) == clients
            and (slot is None or int(r["slot"]) == slot) and not r.get("failed")
            for v, n in [(num(r, field), num(r, "total_commits"))] if v is not None and n]


def compare_per_request(rows, load):
    """H5: the server's CPU time and context switches over the run, per
    request the load generator got answered."""
    for field, fmt in [("server_cpu_run_us", lambda x: f"{x:.1f} µs"),
                       ("server_csw_run", lambda x: f"{x:.3f}")]:
        print(f"\n### {load} {field} per request\n")
        print(f"| clients | {A} | {B} | {B} ÷ {A} |")
        print("|---|---|---|---|")
        for clients in sorted({int(r["clients"]) for r in rows if r["load"] == load}):
            a = per_request(rows, A, load, clients, field)
            b = per_request(rows, B, load, clients, field)
            ab = ratio(a, b)
            print(f"| {clients} | {fmt(statistics.median(a)) if a else '–'} | "
                  f"{fmt(statistics.median(b)) if b else '–'} | {f'{ab:.3f}' if ab else '–'} |")


def per_connection(rows):
    """H1: (RSS with N idle clients − RSS with none) ÷ N, in KB."""
    print("\n### w3 server memory per idle connection (KB)\n")
    print(f"| clients | {A} | {B} | {B} ÷ {A} |")
    print("|---|---|---|---|")
    base = {s: values(rows, s, "w3", 0, "server_rss_kb_mid") for s in SERVERS}
    for clients in sorted({int(r["clients"]) for r in rows if r["load"] == "w3"} - {0}):
        per = {}
        for s in SERVERS:
            xs = values(rows, s, "w3", clients, "server_rss_kb_mid")
            per[s] = ((statistics.median(xs) - statistics.median(base[s])) / clients
                      if xs and base[s] else None)
        a, b = per[A], per[B]
        print(f"| {clients} | {a:.1f} | {b:.1f} | {b / a:.3f} |" if a and b else
              f"| {clients} | {a} | {b} | – |")


def mean_batch(rows):
    """H4: the mean group commit, the engine's commits over its batches."""
    print("\n### w2 mean batch (engine commits ÷ batches)\n")
    print(f"| clients | {A} | {B} |")
    print("|---|---|---|")
    for clients in sorted({int(r["clients"]) for r in rows if r["load"] == "w2"}):
        cell = []
        for s in SERVERS:
            xs = [num(r, "engine_commits") / num(r, "batches") for r in rows
                  if r["server"] == s and r["load"] == "w2" and int(r["clients"]) == clients
                  and not r.get("failed") and num(r, "batches")]
            cell.append(f"{statistics.median(xs):.1f}" if xs else "–")
        print(f"| {clients} | {cell[0]} | {cell[1]} |")


def held(rows):
    """H6 (design 0033 Q2): how much the point reads slow down next to big
    readers, on each server: the median p99 of w4bK over that of w1 with
    the same clients in the same run."""
    loads = sorted({r["load"] for r in rows if big(r["load"])}, key=big)
    if not loads or not any(r["load"] == "w1" for r in rows):
        return
    print("\n### w4 point reads' p99 over w1's (same clients, same run)\n")
    print(f"| clients | big readers | {A} | {B} |")
    print("|---|---|---|---|")
    for clients in sorted({int(r["clients"]) for r in rows if big(r["load"])}):
        for load in loads:
            cell = []
            for s in SERVERS:
                base = values(rows, s, "w1", clients, "p99_us")
                xs = values(rows, s, load, clients, "p99_us")
                cell.append(f"{statistics.median(xs) / statistics.median(base):.2f}×"
                            if xs and base else "–")
            print(f"| {clients} | {big(load)} | {cell[0]} | {cell[1]} |")


def failures(rows):
    print("\n### rounds with refused clients or failures\n")
    print("| load | clients | server | rounds | connect_failures (median) | failed |")
    print("|---|---|---|---|---|---|")
    keys = sorted({(r["load"], int(r["clients"]), r["server"]) for r in rows})
    for load, clients, server in keys:
        rs = [r for r in rows if (r["load"], int(r["clients"]), r["server"]) == (load, clients, server)]
        cf = [num(r, "connect_failures") or 0 for r in rs]
        failed = sorted({r["failed"] for r in rs if r.get("failed")})
        if any(cf) or failed:
            print(f"| {load} | {clients} | {server} | {len(rs)} | {statistics.median(cf):.0f} | "
                  f"{'; '.join(failed)} |")


def merged(rows, server, load, clients, field="hist"):
    """The latency histograms of a side's rounds merged: {bucket: count}."""
    counts = {}
    for r in rows:
        if (r["server"], r["load"], int(r["clients"])) != (server, load, clients) or r.get("failed"):
            continue
        cell = r.get(field) or ""
        if ";" not in cell:
            continue
        for part in filter(None, cell.split(";", 1)[1].split(",")):
            b, c = map(int, part.split(":"))
            counts[b] = counts.get(b, 0) + c
    return counts


def quantiles(counts, qs):
    """Quantiles of merged buckets, each the middle of its bucket."""
    n, out, seen = sum(counts.values()), {}, 0
    for b in sorted(counts):
        seen += counts[b]
        lo, hi = bn.bucket_low(b), bn.bucket_low(b + 1)
        for q in qs:
            if q not in out and n and seen >= n * q:
                out[q] = lo if hi - lo == 1 else (lo + hi) / 2
    return out


def tail(rows, load):
    """Design 0037: each side's merged latency shape, how evenly its
    clients were served, and what the server and the load generator spent
    per request, context switches split into all and involuntary."""
    sides = list(dict.fromkeys(r["server"] for r in rows))
    clients_all = sorted({int(r["clients"]) for r in rows if r["load"] == load})
    print(f"\n### {load} latency shape (merged histograms)\n")
    print("| clients | side | per second | p50 | p90 | p99 | p99.9 | p99 ÷ p50 |")
    print("|---|---|---|---|---|---|---|---|")
    for clients in clients_all:
        for s in sides:
            q = quantiles(merged(rows, s, load, clients), (0.5, 0.9, 0.99, 0.999))
            ps = values(rows, s, load, clients, "per_second")
            if not q:
                continue
            ms = lambda x: f"{x / 1000:.2f} ms"  # noqa: E731
            print(f"| {clients} | {s} | {statistics.median(ps):,.0f} | {ms(q[0.5])} | {ms(q[0.9])} | "
                  f"{ms(q[0.99])} | {ms(q[0.999])} | {q[0.99] / q[0.5]:.2f} |")
    print(f"\n### {load} per client, per request (medians of rounds)\n")
    print("| clients | side | client min ÷ p50 | client p1 ÷ p50 | client max ÷ p50 | server csw | "
          "server nivcsw | server CPU µs | server runnable µs | server P-core | load csw | load nivcsw | "
          "load CPU µs | load runnable µs | load P-core |")
    print("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|")
    for clients in clients_all:
        for s in sides:
            rs = [r for r in rows if (r["server"], r["load"], int(r["clients"])) == (s, load, clients)
                  and not r.get("failed")]
            if not rs:
                continue

            def med(f, rs=rs):
                xs = [v for v in map(f, rs) if v is not None]
                return statistics.median(xs) if xs else None

            def share(field, rs=rs):
                return med(lambda r: num(r, field) / num(r, "client_p50")
                           if num(r, field) is not None and num(r, "client_p50") else None)

            def per(field, rs=rs):
                return med(lambda r: num(r, field) / num(r, "total_commits")
                           if num(r, field) is not None and num(r, "total_commits") else None)
            def frac(part, whole, rs=rs):
                return med(lambda r: num(r, part) / num(r, whole)
                           if num(r, part) is not None and num(r, whole) else None)
            f3 = lambda x: "–" if x is None else f"{x:.3f}"  # noqa: E731
            pc = lambda x: "–" if x is None else f"{x * 100:.0f}%"  # noqa: E731
            f1 = lambda x: "–" if x is None else f"{x:.1f}"  # noqa: E731
            print(f"| {clients} | {s} | {f3(share('thread_min'))} | {f3(share('client_p1'))} | "
                  f"{f3(share('thread_max'))} | {f3(per('server_csw_run'))} | {f3(per('server_nivcsw_run'))} | "
                  f"{f1(per('server_cpu_run_us'))} | {f1(per('server_runnable_run_us'))} | "
                  f"{pc(frac('server_pcore_run_us', 'server_rcpu_run_us'))} | "
                  f"{f3(per('load_csw'))} | {f3(per('load_nivcsw'))} | "
                  f"{f1(per('load_cpu_us'))} | {f1(per('load_runnable_us'))} | "
                  f"{pc(frac('load_pcore_us', 'load_rcpu_us'))} |")


def report(paths):
    global A, B, SERVERS
    rows = read(paths)
    # The sides as the CSV names them, in the order they first ran; each
    # is compared with the first (design 0037).
    seen = list(dict.fromkeys(r["server"] for r in rows))
    for other in seen[1:]:
        A, B = SERVERS = [seen[0], other]
        pair = [r for r in rows if r["server"] in SERVERS]
        if len(seen) > 2:
            print(f"\n## {B} against {A}")
        report_pair(pair)
    for load in ["w1", "w2"]:
        if any(r["load"] == load for r in rows) and any(r.get("client_p50") for r in rows):
            tail(rows, load)
    failures(rows)


def report_pair(rows):
    us = lambda x: f"{x / 1000:.2f} ms"  # noqa: E731
    per_s = lambda x: f"{x:,.0f}"  # noqa: E731
    for load in ["w1", "w2"]:
        if any(r["load"] == load for r in rows):
            compare(rows, load, "per_second", per_s)
            compare(rows, load, "p99_us", us)
            compare(rows, load, "p999_us", us)
            compare_per_request(rows, load)
    if any(r["load"] == "w2" for r in rows):
        compare(rows, "w2", "largest_batch", per_s)
        mean_batch(rows)
    if any(r["load"] == "w3" for r in rows):
        per_connection(rows)
    for load in sorted({r["load"] for r in rows if big(r["load"])}, key=big):
        compare(rows, load, "p99_us", us)
        compare(rows, load, "p50_us", us)
        compare(rows, load, "per_second", per_s)
        compare(rows, load, "big_per_second", lambda x: f"{x:.1f}")
        compare(rows, load, "big_p50_us", us)
    held(rows)


def main():
    args = sys.argv[1:]
    force = "--force" in args
    args = [a for a in args if a != "--force"]
    cmd = args[0] if args else ""
    if cmd == "run":
        bn.gate(force)
        run(args[1], int(args[2]) if len(args) > 2 else 10)
    elif cmd == "report":
        report(args[1:])
    elif cmd == "smoke":
        smoke()
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
