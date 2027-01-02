"""Multi-thread reader/writer stress test ported from sqlite/tests/stress.c.

    python3 -I tests/stress.py [-r readers] [-s seconds] [-c] [-f db] [-p parallel]
"""
import argparse
import os
import sqlite3
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
EXT = os.environ.get('SIFT_EXT', os.path.join(HERE, '..', 'build', 'sift'))
VOCAB = 2000
DOCS = 2000


class Rng:
    def __init__(self, seed):
        self.s = seed & 0xFFFFFFFF

    def next(self):
        self.s = (self.s * 1664525 + 1013904223) & 0xFFFFFFFF
        return self.s >> 8


def make_doc(rng):
    words = ['c1', 'c2', 'c3', 'c4', 'c5', 'c6']
    words.extend(f'w{rng.next() % VOCAB}' for _ in range(30))
    return ' '.join(words)


def open_db(path):
    db = sqlite3.connect(path, isolation_level=None, timeout=30.0, check_same_thread=False)
    db.enable_load_extension(True)
    db.load_extension(EXT)
    return db


def run_exec(db, sql, fail):
    try:
        db.execute(sql)
    except sqlite3.OperationalError as e:
        msg = str(e).lower()
        if 'locked' not in msg and 'busy' not in msg:
            fail(sql, str(e))


def setup(path, parallel):
    db = open_db(path)
    rng = Rng(99)
    db.execute('PRAGMA journal_mode = WAL')
    db.execute(
        f'CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, chunk=8192, automerge=6, cache_size=65536, parallel={parallel})'
    )
    db.execute("CREATE VIRTUAL TABLE cat USING sift(c, analyzer='keyword', stemmer=none, positions=0)")
    db.execute('BEGIN')
    for i in range(1, DOCS + 1):
        db.execute('INSERT INTO t(rowid, body) VALUES (?, ?)', (i, make_doc(rng)))
        db.execute('INSERT INTO cat(rowid, c) VALUES (?, ?)', (i, f'k{i % 7}'))
        if i % 500 == 0:
            db.execute('COMMIT')
            db.execute('BEGIN')
    db.execute('COMMIT')
    db.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('-r', type=int, default=4)
    ap.add_argument('-s', type=int, default=5)
    ap.add_argument('-c', action='store_true')
    ap.add_argument('-f', default=None)
    ap.add_argument('-p', type=int, default=0)
    ap.add_argument('-m', default='serialized')
    args = ap.parse_args()

    tmp = None
    path = args.f
    if path is None:
        tmp = tempfile.TemporaryDirectory(prefix='sift-stress-')
        path = os.path.join(tmp.name, 'stress.db')

    setup(path, args.p)
    shared = open_db(path) if args.c else None
    shared_lock = threading.Lock()
    stop = threading.Event()
    lock = threading.Lock()
    stats = {'reads': 0, 'writes': 0, 'failures': 0}

    def fail(what, detail=''):
        with lock:
            stats['failures'] += 1
        print(f'FAIL {what}: {detail}', file=sys.stderr)

    def run_one(db, rng, snap):
        pick = rng.next() % 6
        if pick == 0:
            q = f'w{rng.next() % 100}*'
        elif pick == 4:
            q = f'c1 OR c2 OR c3 OR c4 OR c5 OR c6 OR w{rng.next() % VOCAB}'
        elif pick == 5:
            q = f'"c1 c2 c3 c4" OR w{rng.next() % VOCAB}'
        elif pick == 1:
            q = f'"{f"w{rng.next() % VOCAB}"} {f"w{rng.next() % VOCAB}"}" OR w{rng.next() % VOCAB}'
        else:
            q = f'w{rng.next() % VOCAB} OR w{rng.next() % VOCAB}'
        try:
            if snap:
                db.execute('BEGIN')
            n = db.execute('SELECT count(*) FROM t WHERE t MATCH ?', (q,)).fetchone()[0]
            c = db.execute("SELECT sift_count('t', ?)", (q,)).fetchone()[0]
            if snap and n != c:
                fail('snapshot', f'{q}: {n} rows but sift_count {c}')
            rows = db.execute(
                "SELECT rowid, rank, sift_highlight(t, 0, '<', '>') FROM t WHERE t MATCH ? ORDER BY rank LIMIT 10",
                (q,),
            ).fetchall()
            last = -1e30
            for _, rank, hl in rows:
                if rank < last:
                    fail('rank order', q)
                last = rank
                if '<w' not in hl:
                    fail('highlight', q)
            if len(rows) > 10 or (snap and n >= 10 and len(rows) != 10):
                fail('limit', q)
            db.execute("SELECT count(*) FROM (SELECT * FROM sift_facets('t', 'cat', ?))", (q,)).fetchone()
            if snap:
                db.execute('COMMIT')
            with lock:
                stats['reads'] += 1
        except sqlite3.OperationalError as e:
            msg = str(e).lower()
            if 'locked' not in msg and 'busy' not in msg:
                fail('reader', str(e))

    def reader(seed):
        rng = Rng(seed * 7919 + 1)
        db = shared if shared is not None else open_db(path)
        snap = shared is None
        try:
            while not stop.is_set():
                if shared is not None:
                    # Python's sqlite3 statement cache is not thread-safe across db.execute() calls.
                    with shared_lock:
                        run_one(db, rng, snap)
                else:
                    run_one(db, rng, snap)
        finally:
            if shared is None:
                db.close()

    def writer():
        rng = Rng(12345)
        db = open_db(path)
        rnd = 0
        try:
            while not stop.is_set():
                run_exec(db, 'BEGIN IMMEDIATE', fail)
                for _ in range(25):
                    doc_id = rng.next() % (DOCS * 2) + 1
                    run_exec(db, f'DELETE FROM t WHERE rowid = {doc_id}', fail)
                    run_exec(db, f"INSERT INTO t(rowid, body) VALUES ({doc_id}, '{make_doc(rng)}')", fail)
                    run_exec(db, f"INSERT OR REPLACE INTO cat(rowid, c) VALUES ({doc_id}, 'k{doc_id % 7}')", fail)
                run_exec(db, 'ROLLBACK' if rnd % 5 == 4 else 'COMMIT', fail)
                if rnd % 7 == 6:
                    run_exec(db, "INSERT INTO t(t) VALUES ('flush')", fail)
                if rnd % 11 == 10:
                    run_exec(db, "INSERT INTO t(t, rank) VALUES ('merge', 1)", fail)
                if rnd % 40 == 39:
                    run_exec(db, "INSERT INTO t(t) VALUES ('optimize')", fail)
                rnd += 1
                with lock:
                    stats['writes'] += 1
        finally:
            db.close()

    threads = [threading.Thread(target=writer)]
    threads.extend(threading.Thread(target=reader, args=(i + 1,)) for i in range(args.r))
    for th in threads:
        th.start()
    time.sleep(args.s)
    stop.set()
    for th in threads:
        th.join()

    db = shared if shared is not None else open_db(path)
    run_exec(db, "INSERT INTO t(t, rank) VALUES ('integrity-check', 1)", fail)
    run_exec(db, "INSERT INTO cat(cat, rank) VALUES ('integrity-check', 1)", fail)
    db.close()
    if tmp is not None:
        tmp.cleanup()

    mode = 'shared' if args.c else 'multi'
    print(f"{mode} readers={args.r}: {stats['reads']} reads, {stats['writes']} write rounds, {stats['failures']} failures")
    return 1 if stats['failures'] else 0


if __name__ == '__main__':
    sys.exit(main())
