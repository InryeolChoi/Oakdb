#!/usr/bin/env python3
"""The write limit's progress clock against a real `oakdb serve` with the
default `--write-timeout 60` (issue #105, design 0035;
docs/experiments/0027-write-progress.md).

    cargo build --release -p oakdb-server --bin oakdb
    python3 docs/experiments/scripts/write_progress.py [thread|async ...]

For each server: a client that stops reading its answers outside a
transaction and one inside (as in experiment 0024), and how long until
the server lets each go; and a client that reads slowly, 1 KiB every
0.1 s (about 600 KiB a minute, nine times the 64 KiB floor), which
should be kept (its line says "drips").
"""

import os
import socket
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from slow_clients import Server, query, stops_reading  # noqa: E402


def drips(server):
    s = server.connect()
    port = s.getsockname()[1]
    # Five answers of 4 MB, more than the buffers hold, as in 0024.
    s.sendall(query("SELECT id, v FROM big") * 5)
    since = time.monotonic()
    stop = threading.Event()

    def drip():
        s.settimeout(1)
        while not stop.is_set():
            try:
                if not s.recv(1024):
                    return
            except socket.timeout:
                pass
            except OSError:
                return
            time.sleep(0.1)

    threading.Thread(target=drip, daemon=True).start()
    took, line = server.let_go(port, since, 300)
    stop.set()
    s.close()
    return "drips 1 KiB every 0.1 s: " + (f"let go after {took:.1f} s ({line})" if took else "still held after 300 s")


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
        print(f"== {io} (default --write-timeout 60)", flush=True)
        print("  " + stops_reading(server, False), flush=True)
        print("  " + stops_reading(server, True), flush=True)
        print("  " + drips(server), flush=True)
        server.stop()


if __name__ == "__main__":
    main()
