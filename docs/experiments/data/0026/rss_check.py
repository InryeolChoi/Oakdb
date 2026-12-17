"""Is F2's RSS growth (25 -> 333 MB) a leak or the allocator keeping
freed memory? Repeats batches of 'BEGIN + big UPDATE answered, then RST'
and of committed big UPDATEs, on each server, printing RSS per batch.

    python3 docs/experiments/data/0026/rss_check.py
"""
import os, sys, tempfile, time
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "..", "scripts"))
import offload_faults as of

OUT = os.path.dirname(os.path.abspath(__file__))
for io in ["async", "thread"]:
    with tempfile.TemporaryDirectory() as d:
        log = os.path.join(OUT, f"rss_check.{io}.server.log")
        if os.path.exists(log):
            os.remove(log)
        s = of.Server(os.path.join(d, "db"), log, io=io, extra=("--async-workers", "2") if io == "async" else ())
        of.fill(s.port, ("t",))
        line = [f"{s.rss_mb():.0f}"]
        for batch in range(8):
            for _ in range(10):
                c = of.Conn(s.port)
                c.q("BEGIN"); c.q("UPDATE t SET n = n + 1"); c.rst()
            time.sleep(0.3)
            line.append(f"{s.rss_mb():.0f}")
        print(f"{io:6} abandoned txns, RSS MB after each 10: {' '.join(line)}", flush=True)
        line = []
        c = of.Conn(s.port)
        for batch in range(4):
            for _ in range(10):
                c.q("UPDATE t SET n = n + 1")
            line.append(f"{s.rss_mb():.0f}")
        c.close()
        print(f"{io:6} committed big UPDATEs, RSS MB after each 10: {' '.join(line)}", flush=True)
        print(f"{io:6} stop: {s.stop()}", flush=True)
