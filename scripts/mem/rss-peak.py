#!/usr/bin/env python3
"""The peak of anonymous resident memory of one process, a process tree (plus PG parallel workers), or the autovacuum workers of a postmaster, between its start and the creation of a stop file.

  rss-peak.py pid PID STOP OUT                the process PID
  rss-peak.py tree PID STOP OUT               PID, its descendants, and PG parallel workers for PID
  rss-peak.py --tree PID STOP OUT             alias for tree
  rss-peak.py autovacuum POSTMASTER STOP OUT  every autovacuum worker that is a child of the postmaster
  rss-peak.py --selftest                      smoke tests for pid and tree modes

OUT gets one line, "BASE_KB PEAK_KB CPU_SECONDS": RssAnon at the first sample, its largest value, and the CPU time used between the first sample and the last. A sample every millisecond; OUT.ready exists once the first sample is taken, and the stop file ends it.
"""
import glob
import os
import re
import subprocess
import sys
import tempfile
import time


def anon_kb(pid):
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith("RssAnon:"):
                    return int(line.split()[1])
    except OSError:
        pass
    return None


def ppid_of(pid):
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith("PPid:"):
                    return int(line.split()[1])
    except (OSError, ValueError):
        pass
    return None


def cpu_ns(pid):
    """the nanoseconds the process ran on a CPU (/proc/PID/schedstat): the ticks of /proc/PID/stat are 10 ms, a seventh of a statement of 70 ms"""
    try:
        with open(f"/proc/{pid}/schedstat") as f:
            return int(f.read().split()[0])
    except OSError:
        return None


def children_of(pid):
    out = []
    for path in glob.glob(f"/proc/{pid}/task/*/children"):
        try:
            with open(path) as f:
                out.extend(int(x) for x in f.read().split())
        except (OSError, ValueError):
            pass
    return out


def workers(postmaster):
    out = []
    for pid in children_of(postmaster):
        try:
            with open(f"/proc/{pid}/cmdline", "rb") as f:
                if b"autovacuum worker" in f.read():
                    out.append(pid)
        except OSError:
            pass
    return out


def tree_pids(target, ppid):
    pat = re.compile(rb"parallel worker for PID %d(?:\x00| |$)" % target)
    seen = {target}
    queue = [target]
    if ppid is not None and ppid > 1:
        for kid in children_of(ppid):
            if kid in seen:
                continue
            try:
                with open(f"/proc/{kid}/cmdline", "rb") as f:
                    if pat.search(f.read()):
                        seen.add(kid)
                        queue.append(kid)
            except OSError:
                pass
    while queue:
        cur = queue.pop()
        for kid in children_of(cur):
            if kid not in seen:
                seen.add(kid)
                queue.append(kid)
    return sorted(seen)


def sample_loop(mode, target, stop, out):
    base, peak, cpu0, cpu1 = None, 0, None, 0
    cpu_first, cpu_last = {}, {}
    ppid = ppid_of(target) if mode in ("tree", "--tree") else None
    while True:
        stopping = os.path.exists(stop)
        if mode in ("tree", "--tree"):
            total_kb, live = 0, 0
            for pid in tree_pids(target, ppid):
                kb = anon_kb(pid)
                if kb is None:
                    continue
                total_kb += kb
                live += 1
                c = cpu_ns(pid)
                if c is not None:
                    if pid not in cpu_first:
                        cpu_first[pid] = c if pid == target else 0
                    cpu_last[pid] = c
            if live > 0:
                if base is None:
                    base = total_kb
                    open(out + ".ready", "w").close()
                peak = max(peak, total_kb)
        else:
            for pid in [target] if mode == "pid" else workers(target):
                kb = anon_kb(pid)
                if kb is None:
                    continue
                if base is None:
                    base = kb
                    open(out + ".ready", "w").close()
                peak = max(peak, kb)
                if mode == "pid":
                    cpu1 = cpu_ns(pid) or cpu1
                    cpu0 = cpu1 if cpu0 is None else cpu0
        if stopping:
            break
        time.sleep(0.001)
    if mode in ("tree", "--tree"):
        total_cpu = sum(cpu_last[p] - cpu_first[p] for p in cpu_last)
    else:
        total_cpu = (cpu1 - cpu0) if cpu0 is not None else 0
    with open(out, "w") as f:
        f.write(f"{base or 0} {peak} {total_cpu / 1e9:.4f}\n")


def selftest():
    if not os.path.exists("/proc/self/status"):
        print("rss-peak selftest: SKIP (needs /proc)")
        return
    scratch = "/dev/shm" if os.path.isdir("/dev/shm") else None
    with tempfile.TemporaryDirectory(dir=scratch) as d:
        # 1. single-PID mode: fault in 8 MiB after ready
        go = os.path.join(d, "go1")
        done = os.path.join(d, "done1")
        stop = os.path.join(d, "stop1")
        out = os.path.join(d, "out1")
        child = subprocess.Popen([
            sys.executable, "-c",
            "import os, time\n"
            "go, done, stop = os.sys.argv[1:4]\n"
            "while not os.path.exists(go): time.sleep(0.002)\n"
            "buf = bytearray(8 << 20)\n"
            "for i in range(0, len(buf), 4096): buf[i] = 1\n"
            "open(done, 'w').close()\n"
            "while not os.path.exists(stop): time.sleep(0.005)\n",
            go, done, stop,
        ])
        samp = subprocess.Popen([sys.executable, "-I", __file__, "pid", str(child.pid), stop, out])
        try:
            deadline = time.time() + 10
            while not os.path.exists(out + ".ready"):
                assert time.time() < deadline, "pid sampler ready timeout"
                time.sleep(0.005)
            open(go, "w").close()
            while not os.path.exists(done):
                assert time.time() < deadline, "pid child timeout"
                time.sleep(0.005)
            time.sleep(0.02)
            open(stop, "w").close()
            assert samp.wait(timeout=10) == 0
        finally:
            open(stop, "w").close()
            child.wait(timeout=10)
        base, peak, secs = open(out).read().split()
        assert int(peak) >= int(base) + 4096, f"pid mode peak={peak} base={base}"
        assert float(secs) >= 0.0

        # 2. --tree and tree modes: parent + 2 simultaneous child processes each faulting 8 MiB
        for idx, flag in enumerate(("--tree", "tree")):
            tag = f"{idx}_{flag.strip('-')}"
            go = os.path.join(d, f"go_{tag}")
            done1 = os.path.join(d, f"done1_{tag}")
            done2 = os.path.join(d, f"done2_{tag}")
            stop = os.path.join(d, f"stop_{tag}")
            out = os.path.join(d, f"out_{tag}")
            parent = subprocess.Popen([
                sys.executable, "-c",
                "import os, subprocess, sys, time\n"
                "go, d1, d2, stop = sys.argv[1:5]\n"
                "while not os.path.exists(go): time.sleep(0.002)\n"
                "code = 'import os, sys, time\\nb = bytearray(8<<20)\\nfor i in range(0, len(b), 4096): b[i]=1\\nopen(sys.argv[1], \"w\").close()\\nwhile not os.path.exists(sys.argv[2]): time.sleep(0.005)'\n"
                "p1 = subprocess.Popen([sys.executable, '-c', code, d1, stop])\n"
                "p2 = subprocess.Popen([sys.executable, '-c', code, d2, stop])\n"
                "p1.wait(); p2.wait()\n",
                go, done1, done2, stop,
            ])
            samp = subprocess.Popen([sys.executable, "-I", __file__, flag, str(parent.pid), stop, out])
            try:
                deadline = time.time() + 10
                while not os.path.exists(out + ".ready"):
                    assert time.time() < deadline, f"{flag} sampler ready timeout"
                    time.sleep(0.005)
                open(go, "w").close()
                while not (os.path.exists(done1) and os.path.exists(done2)):
                    assert time.time() < deadline, f"{flag} children timeout"
                    time.sleep(0.005)
                time.sleep(0.02)
                open(stop, "w").close()
                assert samp.wait(timeout=10) == 0
            finally:
                open(stop, "w").close()
                parent.wait(timeout=10)
            base, peak, secs = open(out).read().split()
            assert int(peak) >= int(base) + 12288, f"{flag} mode peak={peak} base={base}"
            assert float(secs) >= 0.0
    print("rss-peak selftest: ok (pid, --tree, tree)")


def main():
    if len(sys.argv) >= 2 and sys.argv[1] == "--selftest":
        selftest()
        return
    mode, target, stop, out = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4]
    sample_loop(mode, target, stop, out)


if __name__ == "__main__":
    main()
