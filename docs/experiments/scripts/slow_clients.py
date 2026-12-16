#!/usr/bin/env python3
"""Slow clients against a real `oakdb serve` with its default limits
(issue #103, design 0032; docs/experiments/0024-slow-clients.md).

    cargo build --release -p oakdb-server --bin oakdb
    python3 docs/experiments/scripts/slow_clients.py [thread|async ...]

For each server: 1,000 connections that send three bytes of HELLO and
stop, and how long until each hears 0x42; a client that stops reading
its answers outside a transaction, and one inside, and how long until the
server lets it go (and whether the transaction was rolled back).
"""

import os
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
OAKDB = os.path.join(ROOT, "target", "release", "oakdb")


def frame(command, payload):
    return struct.pack(">I", 1 + len(payload)) + bytes([command]) + payload


HELLO = frame(0x01, b"OAKDB" + struct.pack(">H", 1))


def query(sql):
    return frame(0x02, sql.encode())


def read_frame(s):
    def exactly(n):
        got = b""
        while len(got) < n:
            more = s.recv(n - len(got))
            if not more:
                return None
            got += more
        return got

    header = exactly(4)
    if header is None:
        return None
    (n,) = struct.unpack(">I", header)
    body = exactly(n)
    return None if body is None else (body[0], body[1:])


class Server:
    def __init__(self, io):
        self.dir = tempfile.TemporaryDirectory()
        self.proc = subprocess.Popen(
            [OAKDB, "serve", "--io", io, "--port", "0", "--max-connections", "2000", "--data", self.dir.name],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        line = self.proc.stdout.readline()
        self.port = int(line.split("listening on ")[1].split(",")[0].rsplit(":", 1)[1])
        self.log = []
        threading.Thread(target=self._read_log, daemon=True).start()

    def _read_log(self):
        for line in self.proc.stderr:
            self.log.append((time.monotonic(), line.rstrip()))

    def sql(self, statements):
        subprocess.run(
            [OAKDB, "cli", "--port", str(self.port)],
            input="\n".join(statements) + "\n",
            capture_output=True,
            text=True,
            check=True,
        )

    def connect(self):
        s = socket.create_connection(("127.0.0.1", self.port))
        s.sendall(HELLO)
        assert read_frame(s)[0] == 0x81
        return s

    def let_go(self, port, since, wait):
        """When the server logged the end of the connection from `port`."""
        deadline = time.monotonic() + wait
        while time.monotonic() < deadline:
            for at, line in self.log:
                if f":{port}:" in line and at >= since:
                    return at - since, line
            time.sleep(0.1)
        return None, None

    def stop(self):
        self.proc.kill()
        self.proc.wait()


def half_hellos(server, n=1000):
    socks = []
    started = time.monotonic()
    for _ in range(n):
        s = socket.create_connection(("127.0.0.1", server.port))
        s.sendall(HELLO[:3])
        socks.append(s)
    took, codes = [], {}
    for s in socks:
        s.settimeout(30)
        try:
            got = read_frame(s)
        except OSError:
            got = None
        took.append(time.monotonic() - started)
        key = "closed" if got is None else f"0x{got[1][0]:02x}" if got[0] == 0x85 else f"cmd 0x{got[0]:02x}"
        codes[key] = codes.get(key, 0) + 1
        s.close()
    return f"{n} half-said HELLOs: {codes}; heard after {min(took):.1f}–{max(took):.1f} s (median {statistics.median(took):.1f})"


def stops_reading(server, in_transaction):
    s = server.connect()
    if in_transaction:
        for sql in ["BEGIN", "INSERT INTO t VALUES (1)"]:
            s.sendall(query(sql))
            assert read_frame(s)[0] != 0x85
    port = s.getsockname()[1]
    s.settimeout(1)
    for _ in range(20):
        try:
            s.sendall(query("SELECT id, v FROM big"))
        except OSError:
            break
    since = time.monotonic()
    took, line = server.let_go(port, since, 300)
    where = "inside a transaction" if in_transaction else "outside a transaction"
    result = f"stops reading {where}: " + (f"let go after {took:.1f} s ({line})" if took else "still held after 300 s")
    s.close()
    if in_transaction:
        out = subprocess.run(
            [OAKDB, "cli", "--port", str(server.port)],
            input="SELECT id FROM t;\n",
            capture_output=True,
            text=True,
        ).stdout
        result += "; the INSERT " + ("was rolled back" if "(0 rows)" in out or "no rows" in out else f"is there? {out!r}")
    return result


def main():
    for io in sys.argv[1:] or ["thread", "async"]:
        server = Server(io)
        text = "x" * 90
        server.sql(["CREATE TABLE big (id INTEGER PRIMARY KEY, v TEXT);", "CREATE TABLE t (id INTEGER PRIMARY KEY);"])
        server.sql(
            [
                "INSERT INTO big VALUES " + ", ".join(f"({i}, '{text}')" for i in range(start, start + 1000)) + ";"
                for start in range(0, 40_000, 1000)
            ]
        )
        print(f"== {io} (defaults: --handshake-timeout 10, --write-timeout 60)", flush=True)
        print("  " + half_hellos(server), flush=True)
        print("  " + stops_reading(server, False), flush=True)
        print("  " + stops_reading(server, True), flush=True)
        server.stop()


if __name__ == "__main__":
    main()
