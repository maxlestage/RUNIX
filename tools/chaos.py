#!/usr/bin/env python3
"""Kills a RUNIX server and its database in the middle of their work: nothing may be lost.

    python3 tools/chaos.py jobs      killed as hundreds of jobs run on many machines
    python3 tools/chaos.py submit    killed again and again as it takes a pipeline

`jobs`: every job must succeed, its line be there exactly once, and all be the same after a
last restart. `submit`: each pipeline sent must be there, once. Ends with 0 when it is so.
"""

import random
import sys
import threading
import time
from collections import Counter

from lab import Lab, command, options, tiny_jobs


def said(log: str, line: str) -> int:
    """How many times a job said this line."""
    return sum(1 for one in log.splitlines() if one.strip() == f"out | {line}")


def jobs(lab: Lab, count: int, machines: int) -> list[str]:
    lab.start()
    for number in range(machines):
        lab.agent(number, capacity=1)
    time.sleep(2)
    sent: list = []
    started = time.monotonic()
    sending = threading.Thread(target=lambda: sent.append(lab.submit("--wait")))
    sending.start()
    time.sleep(1.2)
    for what in ("server", "database", "server", "server"):
        time.sleep(random.uniform(0.3, 1.2))
        if what == "server":
            lab.kill()
            time.sleep(random.uniform(0, 0.5))
            back = lab.start()
            print(f"{time.monotonic() - started:5.1f} s: server killed, back in {back:.2f} s", flush=True)
        else:
            command("docker", "restart", "-t", "0", lab.postgres)
            print(f"{time.monotonic() - started:5.1f} s: database killed, and back", flush=True)
    sending.join()
    print(f"{time.monotonic() - started:5.1f} s: the pipeline ended")
    wrong = [f"runix pipeline submit: {sent[0].stdout[-500:]}{sent[0].stderr[-500:]}"] if not sent or sent[0].returncode else []
    if lab.sql("select count(*) from pipelines") != "1":
        return [*wrong, f"{lab.sql('select count(*) from pipelines')} pipelines, not 1"]

    def all_of_it() -> tuple[list, list[str]]:
        states = [(job["state"], job["agent"], job["attempts"]) for job in lab.pipeline(1)["jobs"]]
        return states, [lab.ask(f"/api/v1/pipelines/1/jobs/{number}/log").decode() for number in range(len(states))]

    time.sleep(1.5)
    states, logs = all_of_it()
    tries = Counter(attempts for _, _, attempts in states)
    print(f"{len(states)} jobs, by number of attempts: {dict(tries)}")
    if len(states) != count + 1:
        wrong.append(f"{len(states)} jobs, not {count + 1}")
    ends = Counter(str(state) for state, _, _ in states)
    if len(ends) != 1 or states[0][0].get("state") != "done" or states[0][0].get("result", "succeeded") != "succeeded":
        wrong.append(f"not all jobs succeeded: {dict(ends)}")
    for number, log in enumerate(logs):
        line = "done" if number == count else f"hello {number}"
        if said(log, line) != 1:
            wrong.append(f"job {number} said `{line}` {said(log, line)} times")
    lab.kill()
    lab.start()
    if all_of_it() != (states, logs):
        wrong.append("not the same after a last restart")
    return wrong


def submit(lab: Lab, seconds: float) -> list[str]:
    lab.start()
    until = time.monotonic() + seconds
    asked, wrong = 0, []
    while time.monotonic() < until:
        asked += 1
        sent: list = []
        sending = threading.Thread(target=lambda: sent.append(lab.submit()))
        sending.start()
        after = random.uniform(0.02, 0.5)
        time.sleep(after)
        lab.kill()
        lab.start()
        sending.join()
        if not sent or sent[0].returncode:
            wrong.append(f"killed after {after * 1000:.0f} ms: {sent[0].stderr[-300:] if sent else 'no answer'}")
    kept = int(lab.sql("select count(*) from pipelines"))
    print(f"{asked} pipelines sent, the server killed each time: {kept} kept, {len(wrong)} refused")
    if kept != asked:
        wrong.append(f"{kept} pipelines kept, not {asked}")
    return wrong


def main() -> int:
    asked = options(__doc__)
    asked.add_argument("trial", choices=["jobs", "submit"])
    asked.add_argument("--jobs", type=int, default=500, help="jobs of the pipeline (%(default)s)")
    asked.add_argument("--machines", type=int, default=40, help="agents, for `jobs` (%(default)s)")
    asked.add_argument("--seconds", type=float, default=40, help="how long, for `submit` (%(default)s)")
    asked.add_argument("--seed", type=int, default=random.randrange(10**6), help="the instants of the kills: the same again")
    chosen = asked.parse_args()
    random.seed(chosen.seed)
    print(f"seed {chosen.seed}")
    with Lab(chosen.runix, tiny_jobs(chosen.jobs)) as lab:
        wrong = jobs(lab, chosen.jobs, chosen.machines) if chosen.trial == "jobs" else submit(lab, chosen.seconds)
        if wrong:
            print("\n".join(line for line in lab.log().splitlines() if " ERROR " in line)[-1500:])
    for what in wrong[:10]:
        print(f"WRONG {what}")
    print("nothing lost" if not wrong else f"{len(wrong)} things wrong")
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
