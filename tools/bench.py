#!/usr/bin/env python3
"""What a RUNIX server with years of history costs: its start, its memory, each answer.

    cargo build --release -p runix-cli
    python3 tools/bench.py --runix target/release/runix --pipelines 5000

A pipeline of ten jobs is run for real, then copied in the database as many times as asked.
"""

import statistics
import sys
import threading
import time

from lab import Lab, options, tiny_jobs


def main() -> int:
    asked = options(__doc__)
    asked.add_argument("--pipelines", type=int, default=2000, help="how many are in the history (%(default)s)")
    chosen = asked.parse_args()
    count = max(2, chosen.pipelines)
    with Lab(chosen.runix, tiny_jobs(9)) as lab:
        lab.start()
        agent = lab.agent()
        sent = lab.submit("--wait")
        if sent.returncode:
            sys.exit(f"the pipeline to copy failed:\n{sent.stdout}{sent.stderr}")
        time.sleep(1)
        agent.terminate()
        agent.wait()
        lab.kill()
        for table, key in (("pipelines", "id"), ("jobs", "pipeline"), ("job_logs", "pipeline"), ("job_lines", "pipeline"), ("job_chunks", "pipeline")):
            copy = f"(jsonb_populate_record(NULL::{table}, to_jsonb(x) || jsonb_build_object('{key}', n))).*"
            lab.sql(f"INSERT INTO {table} SELECT {copy} FROM {table} x, generate_series(2, {count}) n WHERE x.{key} = 1")
        took = lab.start()
        print(f"start with {count} pipelines ({lab.sql('select count(*) from jobs')} jobs): {took:.2f} s, {lab.memory()} MB")
        paths = ["/health", "/metrics", "/api/v1/pipelines", f"/api/v1/pipelines/{count // 2}", f"/api/v1/pipelines/{count // 2}/log"]
        paths += [f"/api/v1/{name}" for name in ("agents", "artifacts", "tests", "caches", "health", "advice", "alerts", "audit")]
        for path in paths:
            print(timed(lab, path))
        late: list[float] = []
        over = threading.Event()

        def watch() -> None:
            while not over.wait(0.01):
                started = time.monotonic()
                lab.ask("/api/v1/agents")
                late.append((time.monotonic() - started) * 1000)

        lab.agent()
        watching = threading.Thread(target=watch)
        watching.start()
        try:
            for turn in ("first", "second"):
                started = time.monotonic()
                if lab.submit("--wait").returncode:
                    sys.exit(f"the {turn} pipeline failed")
                print(f"{turn} pipeline of ten jobs, with that history: {time.monotonic() - started:.2f} s")
        finally:
            over.set()
            watching.join()
        late.sort()
        print(f"an answer meanwhile: {late[len(late) // 2]:.1f} ms, 1 % above {late[len(late) * 99 // 100]:.1f} ms; {lab.memory()} MB")
    return 0


def timed(lab: Lab, path: str) -> str:
    took, size = [], 0
    for _ in range(5):
        started = time.monotonic()
        try:
            size = len(lab.ask(path))
        except OSError as refused:
            return f"      -  {path}: {refused}"
        took.append((time.monotonic() - started) * 1000)
    return f"{statistics.median(took):8.1f} ms {size:>10} B  {path}"


if __name__ == "__main__":
    sys.exit(main())
