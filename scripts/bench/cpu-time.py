#!/usr/bin/env python3
# cpu_time.py OUT CMD...: runs CMD and writes to OUT the CPU seconds (user + system) of CMD and of every process it left behind: it is a
# subreaper, so a postmaster that pg_ctl daemonized is reaped here and counted with the backends it reaped. Exits with the status of CMD.
# scripts/ci.sh uses it for the per-job CPU column.
import ctypes, os, resource, signal, sys

if sys.platform == 'linux':   # no subreaper elsewhere (macOS): a daemonized postmaster is not counted there
    ctypes.CDLL(None).prctl(36, 1, 0, 0, 0)   # PR_SET_CHILD_SUBREAPER
pid = os.fork()
if pid == 0:
    os.execvp(sys.argv[2], sys.argv[2:])
caught = None
def on_sig(signum, _frame):
    global caught
    caught = signum
    try:
        os.kill(pid, signum)
    except ProcessLookupError:
        pass
for s in (signal.SIGTERM, signal.SIGINT):
    signal.signal(s, on_sig)
status = None
while status is None:
    try:
        p, st = os.waitpid(-1, 0)
    except InterruptedError:
        continue
    except ChildProcessError:
        break
    if p == pid:
        status = st
while True:
    try:
        if os.waitpid(-1, os.WNOHANG)[0] == 0:
            break
    except ChildProcessError:
        break
r = resource.getrusage(resource.RUSAGE_CHILDREN)
open(sys.argv[1], 'w').write('%.2f\n' % (r.ru_utime + r.ru_stime))
if caught is not None:
    sys.exit(128 + caught)
sys.exit(os.waitstatus_to_exitcode(status) if status is not None else 1)
