#!/usr/bin/env python3
"""Faults against the async server's blocking-pool offload (issue #108,
design 0034; docs/experiments/0026-async-offload-faults.md).

    cargo build --release -p oakdb-server --bin oakdb
    python3 docs/experiments/scripts/offload_faults.py probe|f1|f2|f3|f4 [OUT_DIR]

Statements that may read many rows (anything but one key) run on tokio's
blocking pool; these experiments put a fault on them while they run:

  f1  SIGTERM while big SELECTs and a big UPDATE in an open transaction run
  f2  the client vanishes (RST or FIN) mid big SELECT and mid big UPDATE
  f3  more big statements than the pool has threads, plus point readers
  f4  SIGKILL during a burst of big UPDATE + COMMIT, then restart

Each run prints a line per round and writes the server logs to OUT_DIR.
"""

import multiprocessing as mp
import os
import random
import signal
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
OAKDB = os.environ.get("OAKDB_BIN", os.path.join(ROOT, "target", "release", "oakdb"))
OUT = os.path.abspath(sys.argv[2]) if len(sys.argv) > 2 else os.path.join(ROOT, "docs", "experiments", "data", "0026")
ROWS = 100_000
TEXT = "x" * 50

# ---------------------------------------------------------------- protocol


def frame(command, payload):
    return struct.pack(">I", 1 + len(payload)) + bytes([command]) + payload


HELLO = frame(0x01, b"OAKDB" + struct.pack(">H", 1))


def query(sql):
    return frame(0x02, sql.encode())


class Closed(Exception):
    pass


class Conn:
    def __init__(self, port, timeout=60):
        self.s = socket.create_connection(("127.0.0.1", port))
        self.s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self.s.settimeout(timeout)
        self.s.sendall(HELLO)
        kind, _ = self.read()
        assert kind == "ready", kind

    def _exactly(self, n):
        buf = bytearray(n)
        view = memoryview(buf)
        got = 0
        while got < n:
            k = self.s.recv_into(view[got:], n - got)
            if k == 0:
                raise Closed()
            got += k
        return bytes(buf)

    def read(self, parse=True):
        (n,) = struct.unpack(">I", self._exactly(4))
        body = self._exactly(n)
        cmd, p = body[0], body[1:]
        if cmd == 0x81:
            return "ready", None
        if cmd == 0x82:
            return "rows", (parse_rows(p) if parse else len(p))
        if cmd == 0x83:
            return "affected", struct.unpack(">Q", p)[0]
        if cmd == 0x84:
            return "done", None
        if cmd == 0x85:
            return "error", (p[0], p[1:].decode(errors="replace"))
        return "unknown", cmd

    def send(self, sql):
        self.s.sendall(query(sql))

    def q(self, sql, parse=True):
        self.send(sql)
        return self.read(parse)

    def rst(self):
        """Close with an RST, not a FIN."""
        self.s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
        self.s.close()

    def close(self):
        self.s.close()


def parse_rows(p):
    i = 0
    (ncol,) = struct.unpack_from(">H", p, i)
    i += 2
    for _ in range(ncol):
        (k,) = struct.unpack_from(">H", p, i)
        i += 2 + k
    (nrow,) = struct.unpack_from(">I", p, i)
    i += 4
    rows = []
    for _ in range(nrow):
        row = []
        for _ in range(ncol):
            tag = p[i]
            i += 1
            if tag == 0:
                row.append(None)
            elif tag == 1:
                row.append(struct.unpack_from(">q", p, i)[0])
                i += 8
            else:
                (k,) = struct.unpack_from(">I", p, i)
                i += 4
                row.append(p[i : i + k])
                i += k
        rows.append(tuple(row))
    return rows


# ------------------------------------------------------------------ server


class Server:
    def __init__(self, data, log, io="async", extra=()):
        self.log_path = log
        self.logf = open(log, "a")
        self.logf.write(f"### start {' '.join(['--io', io, *extra])} at {time.strftime('%H:%M:%S')}\n")
        self.logf.flush()
        self.started = time.monotonic()
        self.proc = subprocess.Popen(
            [OAKDB, "serve", "--io", io, "--port", "0", "--data", data, *extra],
            stdout=subprocess.PIPE,
            stderr=self.logf,
            text=True,
        )
        line = self.proc.stdout.readline()
        self.ready_in = time.monotonic() - self.started
        self.port = int(line.split("listening on ")[1].split(",")[0].rsplit(":", 1)[1])

    def signal(self, sig):
        self.proc.send_signal(sig)

    def wait(self, timeout=60):
        t = time.monotonic()
        code = self.proc.wait(timeout)
        self.logf.close()
        return code, time.monotonic() - t

    def stop(self):
        self.signal(signal.SIGTERM)
        return self.wait()

    def threads(self):
        out = subprocess.run(["ps", "-M", "-p", str(self.proc.pid)], capture_output=True, text=True).stdout
        return max(0, len(out.strip().splitlines()) - 1)

    def rss_mb(self):
        out = subprocess.run(["ps", "-o", "rss=", "-p", str(self.proc.pid)], capture_output=True, text=True).stdout
        return int(out.strip() or 0) / 1024

    def log_text(self):
        with open(self.log_path) as f:
            return f.read()


def fill(port, tables=("t",)):
    c = Conn(port)
    for t in tables:
        assert c.q(f"CREATE TABLE {t} (id INTEGER PRIMARY KEY, n INTEGER, v TEXT)")[0] == "done"
        for start in range(0, ROWS, 2000):
            values = ", ".join(f"({i}, 0, '{TEXT}')" for i in range(start, start + 2000))
            kind, n = c.q(f"INSERT INTO {t} VALUES {values}")
            assert kind == "affected" and n == 2000, (kind, n)
    c.close()


def column_n(port, table, where="", cols="id, n"):
    c = Conn(port)
    kind, rows = c.q(f"SELECT {cols} FROM {table} {where}")
    c.close()
    assert kind == "rows", (kind, rows)
    return rows


def ms(seconds):
    return f"{seconds * 1000:.1f}"


def pct(xs, q):
    xs = sorted(xs)
    if not xs:
        return float("nan")
    return xs[min(len(xs) - 1, int(q * len(xs)))]


def out(f, line):
    print(line, flush=True)
    f.write(line + "\n")
    f.flush()


# ------------------------------------------------------------------- probe


def probe():
    """How long the big statements take, alone, on this machine."""
    with tempfile.TemporaryDirectory() as d:
        s = Server(os.path.join(d, "db"), os.path.join(OUT, "probe.server.log"))
        fill(s.port, ("t",))
        c = Conn(s.port)
        for sql in [
            "SELECT id, n, v FROM t",
            "SELECT id, n, v FROM t",
            "UPDATE t SET n = n + 1",
            "UPDATE t SET n = n + 1 WHERE id BETWEEN 0 AND 19999",
            "SELECT id, n FROM t WHERE id = 5",
        ]:
            t = time.monotonic()
            kind, v = c.q(sql, parse=False)
            print(f"{(time.monotonic() - t) * 1000:8.1f} ms  {kind} {v}  {sql}")
        c.close()
        print("stop", s.stop())


# ---------------------------------------------------------------------- F1


def f1_reader(port, stop, result):
    """Big SELECTs in a loop until the server says goodbye."""
    answered, last = 0, None
    try:
        c = Conn(port)
        while True:
            kind, v = c.q("SELECT id, n, v FROM t", parse=False)
            if kind != "rows":
                last = (kind, v)
                break
            answered += 1
    except (Closed, OSError) as e:
        last = ("closed", type(e).__name__)
    result.append((answered, last))


def f1(rounds=7):
    os.makedirs(OUT, exist_ok=True)
    f = open(os.path.join(OUT, "f1.txt"), "w")
    out(f, "F1: SIGTERM while 4 big SELECTs, 1 committed big UPDATE loop and 1 open-transaction big UPDATE run (--async-workers 2; --shutdown-grace 2, last 2 rounds 0)")
    for r in range(rounds):
        with tempfile.TemporaryDirectory() as d:
            data = os.path.join(d, "db")
            log = os.path.join(OUT, f"f1.round{r}.server.log")
            if os.path.exists(log):
                os.remove(log)
            grace = "2" if r < rounds - 2 else "0"
            s = Server(data, log, extra=("--async-workers", "2", "--shutdown-grace", grace))
            fill(s.port, ("t", "u"))
            readers = []
            results = []
            for _ in range(4):
                th = threading.Thread(target=f1_reader, args=(s.port, None, results))
                th.start()
                readers.append(th)
            # Autocommit big UPDATEs on t: each acknowledged one adds 1 to every row.
            acked = {"n": 0, "last": None, "sent": 0}

            def writer():
                try:
                    c = Conn(s.port)
                    while True:
                        acked["sent"] += 1
                        kind, v = c.q("UPDATE t SET n = n + 1")
                        if kind != "affected":
                            acked["last"] = (kind, v)
                            return
                        acked["n"] += 1
                except (Closed, OSError) as e:
                    acked["last"] = ("closed", type(e).__name__)

            wt = threading.Thread(target=writer)
            wt.start()
            # The open transaction: BEGIN, then a big UPDATE on u, never committed.
            tx = Conn(s.port)
            assert tx.q("BEGIN")[0] == "done"
            time.sleep(0.3)
            tx.send("UPDATE u SET n = 99")
            # The signal lands while the UPDATE is (probably) on the pool.
            time.sleep(random.uniform(0.0, 0.03))
            t0 = time.monotonic()
            s.signal(signal.SIGTERM)
            tx_events = []
            try:
                kind, v = tx.read()
                tx_events.append((round(time.monotonic() - t0, 3), kind, v))
                kind, v = tx.read()
                tx_events.append((round(time.monotonic() - t0, 3), kind, v))
            except (Closed, OSError) as e:
                tx_events.append((round(time.monotonic() - t0, 3), "closed", type(e).__name__))
            # Close at once, as a client that heard 0x49 would: the server
            # lingers up to 1 s for a client that keeps the socket open.
            tx.close()
            code = s.proc.wait(60)
            took = time.monotonic() - t0
            s.logf.close()
            for th in readers:
                th.join()
            wt.join()
            tail = [l for l in s.log_text().splitlines() if "shut" in l or "rolled back" in l or "still running" in l]
            # Restart and check.
            s2 = Server(data, log)
            t_rows = column_n(s2.port, "t")
            u_rows = column_n(s2.port, "u")
            code2, _ = s2.stop()
            ns = {n for _, n in t_rows}
            us = {n for _, n in u_rows}
            ok_t = len(t_rows) == ROWS and len(ns) == 1 and ns.pop() in (acked["n"], acked["n"] + 1)
            ok_u = len(u_rows) == ROWS and us == {0}
            out(f, f"round {r} (grace {grace} s): exit {code} in {ms(took)} ms; readers answered {[a for a, _ in results]} then {sorted({str(l) for _, l in results})}")
            out(f, f"  committed UPDATE loop: {acked['n']} acked, last {acked['last']}; after restart t.n = {sorted({n for _, n in t_rows})} rows {len(t_rows)} -> {'OK' if ok_t else 'BAD'}")
            out(f, f"  open txn: {tx_events}; after restart u.n = {sorted(us) if us else sorted({n for _, n in u_rows})} -> {'OK' if ok_u else 'BAD'}; restart ready {ms(s2.ready_in)} ms, exit {code2}")
            out(f, "  log: " + " | ".join(l.replace("oakdb: ", "") for l in tail))
    f.close()


# ---------------------------------------------------------------------- F2


def seat(port, stats):
    """A connection, waiting for a seat while vanished clients' statements
    still hold theirs (0x45). Counts the refusals and the wait."""
    t = time.monotonic()
    while True:
        try:
            c = Conn(port)
            stats["wait"] = max(stats.get("wait", 0), time.monotonic() - t)
            return c
        except AssertionError:
            stats["refused"] = stats.get("refused", 0) + 1
            if time.monotonic() - t > 10:
                raise
            time.sleep(0.005)


def open_transactions(s):
    """How many transactions the engine has open, as the server's
    long-transaction warning reports it: a canary opens one, waits past
    --warn-transaction-age 1, and reads the count from the log."""
    c = Conn(s.port)
    assert c.q("BEGIN")[0] == "done"
    assert c.q("SELECT id FROM t WHERE id = 1")[0] == "rows"
    port = c.s.getsockname()[1]
    time.sleep(1.3)
    c.q("SELECT id FROM t WHERE id = 1")  # wakes nothing; the timer already logged
    c.q("ROLLBACK")
    c.close()
    time.sleep(0.1)
    for line in reversed(s.log_text().splitlines()):
        if f":{port} has had a transaction open" in line:
            return int(line.split("(")[-1].split(" ")[0])
    return None


def f2():
    os.makedirs(OUT, exist_ok=True)
    f = open(os.path.join(OUT, "f2.txt"), "w")
    log = os.path.join(OUT, "f2.server.log")
    if os.path.exists(log):
        os.remove(log)
    with tempfile.TemporaryDirectory() as d:
        s = Server(os.path.join(d, "db"), log, extra=("--async-workers", "2", "--max-connections", "4", "--warn-transaction-age", "1"))
        fill(s.port, ("t",))
        out(f, f"F2: clients that vanish mid big statement (--async-workers 2, --max-connections 4); server threads {s.threads()}, RSS {s.rss_mb():.0f} MB")
        out(f, f"  canary before: open transactions = {open_transactions(s)} (1 = the canary itself)")
        cases = [
            ("big SELECT, RST", lambda c: (c.send("SELECT id, n, v FROM t"), time.sleep(random.uniform(0.001, 0.02)), c.rst())),
            ("big SELECT, FIN", lambda c: (c.send("SELECT id, n, v FROM t"), time.sleep(random.uniform(0.001, 0.02)), c.close())),
            ("BEGIN + big UPDATE, RST mid-UPDATE", lambda c: (c.q("BEGIN"), c.send("UPDATE t SET n = n + 1"), time.sleep(random.uniform(0.001, 0.02)), c.rst())),
            ("BEGIN + big UPDATE, FIN mid-UPDATE", lambda c: (c.q("BEGIN"), c.send("UPDATE t SET n = n + 1"), time.sleep(random.uniform(0.001, 0.02)), c.close())),
            ("BEGIN + big UPDATE answered, then RST", lambda c: (c.q("BEGIN"), c.q("UPDATE t SET n = n + 1"), c.rst())),
        ]
        n_each = 20
        for name, act in cases:
            t = time.monotonic()
            st = {}
            for _ in range(n_each):
                c = seat(s.port, st)
                act(c)
            # A writer to the same rows, right after: commits, and sees n = 0 (nothing leaked in).
            w = seat(s.port, st)
            first = w.q("SELECT id, n FROM t WHERE id = 7")
            upd = w.q("UPDATE t SET n = n + 1 WHERE id = 7")
            back = w.q("UPDATE t SET n = n - 1 WHERE id = 7")
            w.close()
            # 4 seats, once the vanished clients' statements are surely done:
            # if a seat leaked per vanished client, these would be refused.
            time.sleep(0.5)
            seats = []
            for _ in range(4):
                try:
                    cc = Conn(s.port, timeout=5)
                    seats.append(cc.q("SELECT id FROM t WHERE id = 1")[0])
                    cc.close()
                except Exception as e:  # noqa: BLE001
                    seats.append(type(e).__name__)
            out(f, f"  {name} x{n_each} ({ms(time.monotonic() - t)} ms): writer to id 7 saw {first[1]}, UPDATE {upd}, undo {back}; 0x45 while seats busy {st.get('refused', 0)} (longest wait {ms(st.get('wait', 0))} ms); 4 new clients after 0.5 s {seats}")
        time.sleep(0.5)
        out(f, f"  canary after: open transactions = {open_transactions(s)}; alive {s.proc.poll() is None}; threads {s.threads()}, RSS {s.rss_mb():.0f} MB")
        rows = column_n(s.port, "t")
        out(f, f"  t.n after all: {sorted({n for _, n in rows})} over {len(rows)} rows (expect [0])")
        time.sleep(11)
        out(f, f"  11 s later: threads {s.threads()} (idle blocking threads leave after 10 s)")
        code, took = s.stop()
        log_text = s.log_text()
        out(f, f"  stop: exit {code} in {ms(took)} ms; " + " | ".join(l.replace("oakdb: ", "") for l in log_text.splitlines() if "shutting down:" in l or "shut down in" in l))
        errs = [l for l in log_text.splitlines() if "rolled back" in l or "panick" in l or "failed inside" in l]
        out(f, f"  log lines naming a rollback/panic: {len(errs)}; first 3: {errs[:3]}")
    f.close()


# ---------------------------------------------------------------------- F3


def big_loop(port, until, q):
    lat, errors = [], 0
    c = Conn(port, timeout=120)
    while time.monotonic() < until:
        t = time.monotonic()
        kind, _ = c.q("SELECT id, n, v FROM t", parse=False)
        lat.append(time.monotonic() - t)
        if kind != "rows":
            errors += 1
    c.close()
    q.put(("big", lat, errors))


def point_loop(port, until, q):
    lat, errors = [], 0
    rnd = random.Random(os.getpid())
    c = Conn(port, timeout=120)
    while time.monotonic() < until:
        t = time.monotonic()
        kind, _ = c.q(f"SELECT id, n, v FROM t WHERE id = {rnd.randrange(ROWS)}", parse=False)
        lat.append(time.monotonic() - t)
        if kind != "rows":
            errors += 1
    c.close()
    q.put(("point", lat, errors))


def f3(duration=8.0):
    os.makedirs(OUT, exist_ok=True)
    f = open(os.path.join(OUT, "f3.txt"), "w")
    log = os.path.join(OUT, "f3.server.log")
    if os.path.exists(log):
        os.remove(log)
    out(f, f"F3: blocking pool saturated; {duration:.0f} s per row; 2 point readers + k big readers (full SELECT, ~{ROWS // 1000}k rows)")
    out(f, "io     workers pool  k  | point n  p50 ms  p99 ms  max ms | big n  p50 ms  p99 ms  max ms | errors | threads peak | hung")
    with tempfile.TemporaryDirectory() as d:
        data = os.path.join(d, "db")
        s = Server(data, log)
        fill(s.port, ("t",))
        s.stop()
        for io, workers, k in [("async", 2, 0), ("async", 2, 4), ("async", 2, 16), ("async", 2, 32), ("thread", 0, 16)]:
            extra = ("--async-workers", str(workers)) if io == "async" else ()
            s = Server(data, log, io=io, extra=extra)
            q = mp.Queue()
            until = time.monotonic() + 0.5 + duration
            procs = [mp.Process(target=point_loop, args=(s.port, until, q)) for _ in range(2)]
            procs += [mp.Process(target=big_loop, args=(s.port, until, q)) for _ in range(k)]
            for p in procs:
                p.start()
            peak = 0
            while time.monotonic() < until:
                peak = max(peak, s.threads())
                time.sleep(0.5)
            results = [q.get(timeout=120) for _ in procs]
            hung = 0
            for p in procs:
                p.join(30)
                if p.is_alive():
                    hung += 1
                    p.kill()
            point = [x for kind, lat, _ in results if kind == "point" for x in lat]
            big = [x for kind, lat, _ in results if kind == "big" for x in lat]
            errors = sum(e for _, _, e in results)
            pool = workers * 2 if io == "async" else "-"
            out(
                f,
                f"{io:6} {workers or '-':>7} {pool:>4} {k:>2}  | {len(point):>7} {ms(pct(point, .5)):>7} {ms(pct(point, .99)):>7} {ms(max(point)):>7}"
                f" | {len(big):>5} {ms(pct(big, .5)) if big else '-':>7} {ms(pct(big, .99)) if big else '-':>7} {ms(max(big)) if big else '-':>7}"
                f" | {errors:>6} | {peak:>12} | {hung}",
            )
            code, took = s.stop()
            out(f, f"       stop: exit {code} in {ms(took)} ms")
    f.close()


# ---------------------------------------------------------------------- F4

F4_CLIENTS = 4
F4_SPAN = ROWS // F4_CLIENTS


def f4_client(port, i, acked, stop, ends):
    """Transactions on its own quarter of t: a big UPDATE of every row in
    it plus one INSERT into log, then COMMIT. Client 3 runs the UPDATE in
    autocommit instead, with no log row."""
    lo, hi = i * F4_SPAN, (i + 1) * F4_SPAN - 1
    try:
        c = Conn(port)
        seq = 0
        while not stop.is_set():
            seq += 1
            if i == F4_CLIENTS - 1:
                kind, v = c.q(f"UPDATE t SET n = n + 1 WHERE id BETWEEN {lo} AND {hi}")
                if kind != "affected":
                    ends[i] = (kind, v)
                    return
                acked[i] = seq
                continue
            if c.q("BEGIN")[0] != "done":
                return
            if c.q(f"UPDATE t SET n = n + 1 WHERE id BETWEEN {lo} AND {hi}")[0] != "affected":
                return
            if c.q(f"INSERT INTO log VALUES ({i * 1_000_000 + seq}, {i}, 'c')")[0] != "affected":
                return
            kind, v = c.q("COMMIT")
            if kind != "done":
                ends[i] = (kind, v)
                return
            acked[i] = seq
    except (Closed, OSError) as e:
        ends[i] = ("closed", type(e).__name__)


def f4(rounds=10):
    os.makedirs(OUT, exist_ok=True)
    f = open(os.path.join(OUT, "f4.txt"), "w")
    out(f, f"F4: SIGKILL during big UPDATE + COMMIT bursts ({F4_CLIENTS} clients, {F4_SPAN} rows each; client 3 autocommit), restart, check")
    bad = 0
    for r in range(rounds):
        with tempfile.TemporaryDirectory() as d:
            data = os.path.join(d, "db")
            log = os.path.join(OUT, f"f4.round{r}.server.log")
            if os.path.exists(log):
                os.remove(log)
            s = Server(data, log, extra=("--async-workers", "2"))
            fill(s.port, ("t",))
            c = Conn(s.port)
            assert c.q("CREATE TABLE log (id INTEGER PRIMARY KEY, client INTEGER, v TEXT)")[0] == "done"
            c.close()
            acked = [0] * F4_CLIENTS
            stop = threading.Event()
            ends = [None] * F4_CLIENTS
            ths = [threading.Thread(target=f4_client, args=(s.port, i, acked, stop, ends)) for i in range(F4_CLIENTS)]
            for th in ths:
                th.start()
            time.sleep(random.uniform(1.0, 3.0))
            s.signal(signal.SIGKILL)
            s.wait()
            stop.set()
            for th in ths:
                th.join()
            # Every acknowledgement a client read, those already in its
            # socket when the server died included.
            seen = list(acked)
            s2 = Server(data, log)
            rows = column_n(s2.port, "t")
            logs = column_n(s2.port, "log", cols="id, client")
            s2.stop()
            per = []
            ok = len(rows) == ROWS
            for i in range(F4_CLIENTS):
                ns = {n for id_, n in rows if i * F4_SPAN <= id_ < (i + 1) * F4_SPAN}
                logged = sum(1 for id_, _ in logs if id_ // 1_000_000 == i)
                one = len(ns) == 1
                n = next(iter(ns)) if one else None
                fine = one and n in (seen[i], seen[i] + 1) and (i == F4_CLIENTS - 1 or logged == n)
                ok &= fine
                per.append(f"c{i}: acked {seen[i]}, n {sorted(ns)}" + ("" if i == F4_CLIENTS - 1 else f", log {logged}") + ("" if fine else " BAD"))
            bad += not ok
            out(f, f"round {r}: {'OK' if ok else 'BAD'}; recovery ready {ms(s2.ready_in)} ms; " + "; ".join(per))
            out(f, f"  clients ended by: {sorted({str(e) for e in ends})}")
    out(f, f"bad rounds: {bad} / {rounds}")
    f.close()


if __name__ == "__main__":
    os.makedirs(OUT, exist_ok=True)
    {"probe": probe, "f1": f1, "f2": f2, "f3": f3, "f4": f4}[sys.argv[1]]()
