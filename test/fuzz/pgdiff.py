"""The shared driver of the targeted differential fuzzers (buckets.py, proj_mvcc.py, scope_twohop.py, tbl_part_delta.py).

A fuzzer gives a Case: setup() statements, ddl() and dml() operations drawn from its seed, and checks(): pairs (sift query, oracle query), the oracle reading
plain heap tables (a twin, a join over the source tables) with sift.enable_agg off. A seed runs in a database of its own. Every round:
  1. DDL while no session reads (ALTER INDEX, REINDEX, DROP/ADD COLUMN, a projection created or dropped), then every check in a fresh transaction;
  2. a REPEATABLE READ reader takes its snapshot and answers every check, the writer runs DML, VACUUM and maintenance (the rows the reader still sees
     become dead), the reader answers again: the same digests as its first answer, and the sift query as the oracle;
  3. the settle() statements (a VACUUM that removes what the reader held), every check again in a fresh transaction, and the probes: the EXPLAIN ANALYZE
     of each must show, in some round, that the path under test ran.
A statement that fails (under sift or in the oracle), a digest that differs, a statement past STATEMENT_TIMEOUT or a crashed backend ends the seed with the log in
OUT/NAME_SEED.log.

Connection: PGHOST / PGPORT when set, else the scripts/pgtest.sh cluster of SIFT_TMP / SIFT_PORT.
"""
import argparse
import os
import random
import re
import select
import subprocess
import sys
import time

STATEMENT_TIMEOUT = 300
TMP = os.environ.get('SIFT_TMP', '/tmp/sift-arch')
ENV = dict(os.environ, LC_ALL='C', PGHOST=os.environ.get('PGHOST', f'{TMP}/sock'), PGPORT=os.environ.get('PGPORT', os.environ.get('SIFT_PORT', '56100')),
           PGUSER='postgres', PGOPTIONS=f'-c client_min_messages=warning -c lc_messages=C -c statement_timeout={STATEMENT_TIMEOUT}s')
for k in ('PGDATABASE', 'PGSERVICE'):
    ENV.pop(k, None)
ERR = re.compile(r'^(ERROR|FATAL|PANIC|server closed|connection to server|psql: error|WARNING: .*(leak|corrupt))', re.M)
CRASH = re.compile(r'server closed the connection|connection to server was lost|terminating connection|crash of another server|no connection to the server')
END = '@@pgdiff-end'
SIFT = 'SET sift.enable_agg = on; SET sift.agg_force = on; RESET enable_seqscan; RESET enable_indexscan; RESET enable_bitmapscan; RESET enable_indexonlyscan;'
HEAP = 'SET sift.enable_agg = off; SET enable_indexscan = off; SET enable_bitmapscan = off; SET enable_indexonlyscan = off;'


class Fail(Exception):
    pass


def digest(q):
    return f"SELECT md5(coalesce(string_agg(r::text, '|' ORDER BY r::text), '')) FROM ({q}) r"


class Sess:
    """one psql backend that lives for the seed; run() returns the output lines of one script"""

    def __init__(self, db, log):
        self.log = log
        self.buf = b''
        self.p = subprocess.Popen(['psql', '-X', '-q', '-A', '-t', '-d', db, '-v', 'ON_ERROR_STOP=0'], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.STDOUT, env=ENV)

    def read_script(self, sql):
        """the output up to the end marker; a psql that answers nothing for twice the statement timeout ends the seed"""
        end, fd = f'\n{END}\n'.encode(), self.p.stdout.fileno()
        deadline = time.monotonic() + 2 * STATEMENT_TIMEOUT
        while end not in b'\n' + self.buf:
            rem = deadline - time.monotonic()
            if rem <= 0 or not select.select([fd], [], [], rem)[0]:
                raise Fail(f'no answer in {2 * STATEMENT_TIMEOUT} s: {sql[:300]}')
            chunk = os.read(fd, 1 << 16)
            if not chunk:
                return self.buf.decode(errors='replace') + '\nserver closed the connection: psql exited'
            self.buf += chunk
        out, _, self.buf = (b'\n' + self.buf).partition(end)
        return out[1:].decode(errors='replace')

    def run(self, sql):
        self.log(sql)
        self.p.stdin.write(f'{sql}\n\\echo {END}\n'.encode())
        self.p.stdin.flush()
        text = self.read_script(sql)
        if CRASH.search(text):
            raise Fail(f'crash: {text[-400:]}')
        return text

    def must(self, sql):
        text = self.run(sql)
        if ERR.search(text):
            raise Fail(f'statement failed: {sql[:300]}\n{text[-600:]}')
        return text

    def answer(self, settings, q):
        text = self.must(f'{settings} {digest(q)};')
        last = text.splitlines()[-1] if text else ''
        if not re.fullmatch(r'[0-9a-f]{32}', last):
            raise Fail(f'no digest: {q[:300]}\n{text[-300:]}')
        return last

    def close(self):
        self.p.stdin.close()
        try:
            self.p.wait(timeout=60)
        except subprocess.TimeoutExpired:
            self.p.kill()
            self.p.wait()


def psql(db, sql):
    p = subprocess.run(['psql', '-X', '-q', '-At', '-d', db, '-v', 'ON_ERROR_STOP=1', '-c', sql], capture_output=True, text=True, env=ENV, timeout=300)
    if p.returncode:
        raise Fail(f'{sql}: {p.stderr.strip()}')
    return p.stdout.strip()


def seeds(spec):
    out = []
    for part in spec.split(','):
        lo, _, hi = part.partition('-')
        out += range(int(lo), int(hi or lo) + 1)
    return out


class Case:
    """the base of a fuzzer's case; r is the random source of the seed"""
    extensions = ('pg_sift',)

    def __init__(self, seed, quick):
        self.r = random.Random(seed)
        self.quick = quick

    def setup(self):
        return []

    def ddl(self):
        return []

    def dml(self):
        return []

    def checks(self):
        return []

    def settle(self):
        """statements after the reader is gone (a VACUUM that may now remove what it held)"""
        return []

    def probes(self):
        """(query, regex): the EXPLAIN ANALYZE of the query under sift must match the regex after some round of every seed (the path under test ran)"""
        return []


def compare(s, checks, where, first=None):
    got = []
    for i, (q, oracle) in enumerate(checks):
        a, b = s.answer(SIFT, q), s.answer(HEAP, oracle)
        if a != b:
            raise Fail(f'{where}: check {i} differs\n  sift   {a}\n  oracle {b}\n  {q}\n  {oracle}')
        if first is not None and first[i] != a:
            raise Fail(f'{where}: check {i} changed inside the snapshot\n  before {first[i]}\n  after  {a}\n  {q}')
        got.append(a)
    return got


def probe(s, case, hits):
    for i, (q, rx) in enumerate(case.probes()):
        hits[i] += bool(re.search(rx, s.must(f'{SIFT} EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) {q};')))


def run_seed(make, name, seed, args):
    case = make(seed, args.quick)
    db = f'pgdiff_{name}_{seed}'
    os.makedirs(args.out, exist_ok=True)
    path = f'{args.out}/{name}_{seed}.log'
    with open(path, 'w') as f:
        def log(text):
            f.write(text.rstrip() + '\n')
            f.flush()
        psql('postgres', f'DROP DATABASE IF EXISTS {db}')
        psql('postgres', f'CREATE DATABASE {db}')
        w = rd = None
        hits = [0] * len(case.probes())
        try:
            w, rd = Sess(db, log), Sess(db, log)
            for e in case.extensions:
                w.must(f'CREATE EXTENSION IF NOT EXISTS {e} CASCADE;')
            for stmt in case.setup():
                w.must(stmt)
            compare(w, case.checks(), 'after setup')
            probe(w, case, hits)
            for rnd in range(args.rounds):
                log(f'-- round {rnd}')
                for stmt in case.ddl():
                    w.must(stmt)
                checks = case.checks()
                compare(w, checks, f'round {rnd} after DDL')
                rd.must('BEGIN ISOLATION LEVEL REPEATABLE READ;')
                first = compare(rd, checks, f'round {rnd} reader before')
                for stmt in case.dml():
                    w.must(stmt)
                compare(rd, checks, f'round {rnd} reader after the writes', first)
                rd.must('COMMIT;')
                for stmt in case.settle():
                    w.must(stmt)
                compare(w, checks, f'round {rnd} after the writes')
                probe(w, case, hits)
            missed = [rx for (q, rx), n in zip(case.probes(), hits) if not n]
            if missed:
                raise Fail(f'no round ran the path under test: {missed}')
        except Fail as e:
            log(f'-- FAIL {e}')
            return f'FAIL seed {seed} log={path}\n{e}'
        finally:
            for x in (w, rd):
                if x:
                    x.close()
        if not args.keep:
            psql('postgres', f'DROP DATABASE IF EXISTS {db}')
    return None


def main(make, name, doc, rounds=6, quick_rounds=2):
    ap = argparse.ArgumentParser(description=doc, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--seeds', default='1-4')
    ap.add_argument('--rounds', type=int)
    ap.add_argument('--quick', action='store_true', help=f'the CI smoke run: seeds 1-2, {quick_rounds} rounds, smaller tables')
    ap.add_argument('--out', default=os.environ.get('SIFT_FUZZ_OUT', f'{TMP}/fuzz'))
    ap.add_argument('--keep', action='store_true', help='keep the database of every seed')
    args = ap.parse_args()
    if args.quick and args.seeds == '1-4':
        args.seeds = '1-2'
    args.rounds = args.rounds or (quick_rounds if args.quick else rounds)
    t0, bad = time.time(), 0
    for seed in seeds(args.seeds):
        err = run_seed(make, name, seed, args)
        print(f'{name} seed {seed}: ' + (err or 'ok'), flush=True)
        bad += err is not None
    print(f'{name}: {len(seeds(args.seeds)) - bad}/{len(seeds(args.seeds))} seeds ok, {args.rounds} rounds, {time.time() - t0:.0f} s')
    sys.exit(1 if bad else 0)
