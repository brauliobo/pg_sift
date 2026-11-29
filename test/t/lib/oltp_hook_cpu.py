import os
from pathlib import Path
from subprocess import PIPE, Popen
import sys


def psql(database, socket, port):
    return Popen(
        ["psql", "-XAtq", "-v", "ON_ERROR_STOP=1", "-h", socket, "-p", port, "-U", "postgres", "-d", database],
        stdin=PIPE, stdout=PIPE, text=True,
    )


def execute(client, sql):
    client.stdin.write(sql + "\n\\echo sample_end\n")
    client.stdin.flush()
    rows = []
    for line in client.stdout:
        if line == "sample_end\n":
            return rows
        rows.append(line.rstrip("\n"))
    raise SystemExit("psql ended before completing the CPU sample")


def statements(query, count):
    return "\n".join("\\; ".join([query] * min(10, count - start)) + ";" for start in range(0, count, 10))


def cpu_time(pid):
    return int(Path(f"/proc/{pid}/schedstat").read_text().split()[0])


def loaded(pid):
    return any(line.endswith("/pg_sift.so") for line in Path(f"/proc/{pid}/maps").read_text().splitlines())


def measure(clients, database, file, runs, rounds, warmup):
    cpu = min(os.sched_getaffinity(0))
    *setup, query = file.read_text().splitlines()
    explain = query if query.startswith("EXPLAIN ") else "EXPLAIN (COSTS off) " + query
    pids = [int(execute(client, "SELECT pg_backend_pid();")[0]) for client in clients]
    for pid in pids:
        os.sched_setaffinity(pid, {cpu})

    plans = [execute(client, "\n".join([*setup, explain + ";"])) for client in clients]
    if plans[0] != plans[1]:
        raise SystemExit(f"{database}/{file.name} plans differ: {plans}")
    for client in clients:
        execute(client, "\\o /dev/null\n" + statements(query, warmup))
    if [loaded(pid) for pid in pids] != [False, True]:
        raise SystemExit(f"{database}/{file.name} needs an unloaded control and a loaded backend")

    # Both backends use the same CPU. Interleave short windows to share changes in CPU speed and sibling load.
    width = (runs + 9) // 10
    windows = [statements(query, min(width, runs - start)) for start in range(0, runs, width)]
    pairs = []
    for round_no in range(1, rounds + 1):
        total = [0, 0]
        for i, sql in enumerate(windows):
            first = (round_no - 1 + i) % 2
            for side in (first, 1 - first):
                start = cpu_time(pids[side])
                execute(clients[side], sql)
                elapsed = cpu_time(pids[side]) - start
                if elapsed <= 0:
                    raise SystemExit(f"backend {pids[side]} did not record CPU time")
                total[side] += elapsed
        un, oz = (ns / runs / 1000 for ns in total)
        pairs.append((un, oz))
        print(f"# CPU sample {round_no} {database}/{file.name}: {oz:.3f} us with the library, {un:.3f} us without")

    if [loaded(pid) for pid in pids] != [False, True]:
        raise SystemExit(f"{database}/{file.name} changed library state during timing")
    un, oz = sorted(pairs, key=lambda pair: pair[1] / pair[0])[rounds // 2]
    print(f"{un:.3f} {oz:.3f}")


def main():
    database, file, runs, rounds, warmup, un_socket, un_port, oz_socket, oz_port = sys.argv[1:]
    with psql(database, un_socket, un_port) as un, psql(database, oz_socket, oz_port) as oz:
        measure((un, oz), database, Path(file), int(runs), int(rounds), int(warmup))


if __name__ == "__main__":
    main()
