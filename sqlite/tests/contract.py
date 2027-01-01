"""The contract of the extension, seen from SQL only: arguments of every function, transactions, killed writers, damaged files,
connections and threads, and files exchanged with another build.

    python3 -I tests/contract.py [-v] [Class...]      (needs build/sift.so)
    SIFT_EXT_OTHER=/path/to/sift python3 -I tests/contract.py Exchange
"""
import hashlib
import os
import random
import signal
import sqlite3
import subprocess
import sys
import threading
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from sift import EXT, TmpDb, connect, ids, segs  # noqa: E402

OTHER = os.environ.get('SIFT_EXT_OTHER')
QUERIES = ['w1', 'w1 w2', 'w3 OR w4', '"w5 w6"', 'w1 NOT w2', 'w1*', 'w?', '/w[12]/', 'w10~1', 'w2 w3^3', '{w1 w7}']
PRELUDE = '''import os, random, sqlite3, sys
def connect(path, ext):
    db = sqlite3.connect(path, isolation_level=None, timeout=20)
    db.enable_load_extension(True)
    db.load_extension(ext)
    return db
'''


def text(rnd, n=12, vocab=60):
    return ' '.join('w%d' % rnd.randrange(vocab) for _ in range(n))


def run(code, *args, **kw):
    return subprocess.run([sys.executable, '-I', '-c', PRELUDE + code, *map(str, args)], capture_output=True, text=True, timeout=120, **kw)


def fill(db, first, last, table='t', seed=5):
    rnd = random.Random(seed * 100003 + first)
    db.executemany(f'INSERT INTO {table}(rowid, body) VALUES (?, ?)', [(i, text(rnd)) for i in range(first, last)])


def answers(db, table='t'):
    out = []
    for q in QUERIES:
        ranked = db.execute(f'SELECT rowid, rank FROM {table} WHERE {table} MATCH ? ORDER BY rank LIMIT 15', (q,)).fetchall()
        out.append((q, ids(db, q, table), ranked, db.execute('SELECT sift_count(?, ?)', (table, q)).fetchone()[0]))
    return out


def check(db, table='t'):
    db.execute(f"INSERT INTO {table}({table}, rank) VALUES ('integrity-check', 1)")


class Arguments(TmpDb):
    def setUp(self):
        super().setUp()
        self.db = connect()
        self.db.execute('CREATE VIRTUAL TABLE t USING sift(title, body, stemmer=none)')
        self.db.execute('CREATE VIRTUAL TABLE k USING sift(v, analyzer=keyword, stemmer=none)')
        self.db.executemany('INSERT INTO t(rowid, title, body) VALUES (?, ?, ?)', [(1, 'red fox', 'a fox ran'), (2, None, 'dog'), (3, 'fox', None)])
        self.db.executemany('INSERT INTO k(rowid, v) VALUES (?, ?)', [(1, 'x'), (3, 'y')])

    def one(self, sql, *args):
        return self.db.execute(sql, args).fetchone()[0]

    def refused(self, sql, message, *args):
        with self.assertRaises(sqlite3.Error) as caught:
            self.db.execute(sql, args).fetchall()
        self.assertEqual(str(caught.exception), message)

    def test_null_arguments(self):
        empty = 'sift query: empty query at position 1'
        self.refused("SELECT sift_count('t', NULL)", empty)
        self.refused('SELECT rowid FROM t WHERE t MATCH NULL', empty)
        self.refused("SELECT * FROM sift_facets('t', 'k', NULL)", empty)
        self.refused("SELECT sift_highlight_text('t', 'a fox', NULL, '<', '>')", empty)
        self.assertEqual(self.one("SELECT sift_highlight_text('t', NULL, 'fox', '<', '>')"), '')
        self.assertEqual(self.one("SELECT sift_snippet_text('t', NULL, 'fox', '<', '>', '.', 3)"), '')

    def test_unknown_table(self):
        for name in (None, 'nope'):
            self.refused('SELECT sift_count(?, ?)', 'sift_count: no such sift table', name, 'fox')
            self.refused('SELECT sift_stat(?)', 'sift_stat: no such sift table', name)
            self.refused('SELECT sift_drop_cache(?)', 'sift_drop_cache: no such sift table', name)
            self.refused("SELECT sift_highlight_text(?, 'a', 'a', '<', '>')", 'no such sift table', name)
        self.refused("SELECT * FROM sift_facets('t', 'nope', 'fox')", 'sift_facets: no such sift table: nope')

    def test_settings_of_the_process(self):
        self.assertEqual(self.one('SELECT sift_work_mem()'), 1048576)
        self.refused('SELECT sift_work_mem(63)', 'sift_work_mem: the memory is 64 kB to 2147483647 kB')
        self.refused("SELECT sift_simd('mmx')", 'sift_simd: the level is scalar, avx2, avx512 or auto')
        self.assertEqual(self.one("SELECT sift_simd('scalar')"), 'scalar')
        self.assertTrue(self.one('SELECT sift_isa()').startswith('scalar (cpu: '))
        detected = self.one("SELECT sift_simd('auto')")
        for level in (None, 'neon', 'avx512', 'auto'):
            self.assertEqual(self.db.execute('SELECT sift_simd(?)', (level,)).fetchone()[0], detected)
        self.assertEqual(self.one('SELECT sift_isa()'), f'{detected} (cpu: {detected})')
        self.assertEqual(self.one("SELECT sift_simd('avx2')"), 'avx2' if detected == 'avx512' else detected)
        self.one("SELECT sift_simd('auto')")

    def test_columns_of_a_match(self):
        self.assertEqual(self.db.execute("SELECT rowid, title, body FROM t WHERE t MATCH 'fox' ORDER BY rowid").fetchall(),
                         [(1, 'red fox', 'a fox ran'), (3, 'fox', None)])
        self.assertEqual(ids(self.db, 'title:fox'), [1, 3])
        self.assertEqual(ids(self.db, 'body:fox'), [1])
        self.assertEqual(self.db.execute("SELECT rowid FROM t WHERE t MATCH 'fox' ORDER BY rank LIMIT 0").fetchall(), [])
        self.assertEqual(self.db.execute("SELECT rowid FROM t WHERE t MATCH 'fox' ORDER BY rank LIMIT 5 OFFSET 9").fetchall(), [])

    def test_overloads_need_a_match(self):
        self.refused('SELECT sift_bm25(t) FROM t', 'sift_bm25: the first argument is the table, in a query with MATCH')
        self.refused("SELECT sift_bm25(t) FROM t WHERE t MATCH 'fox'", 'sift_bm25: the scan is not ranked; select rank or ORDER BY rank')

    def test_two_scans_of_one_table_at_once(self):
        rows = self.db.execute("SELECT a.rowid, b.rowid FROM t a JOIN t b WHERE a.t MATCH 'fox' AND b.t MATCH 'fox OR dog' ORDER BY 1, 2").fetchall()
        self.assertEqual(rows, [(a, b) for a in (1, 3) for b in (1, 2, 3)])

    def test_facets_limit_and_nulls(self):
        self.db.execute("INSERT INTO t(rowid, title) VALUES (4, 'fox')")
        self.assertEqual(self.db.execute("SELECT value, n FROM sift_facets('t', 'k', 'fox')").fetchall(), [('x', 1), ('y', 1)])
        self.assertEqual(self.db.execute("SELECT value, n FROM sift_facets('t', 'k', 'fox', 1, 1)").fetchall(), [('x', 1), (None, 1)])
        self.assertEqual(self.db.execute("SELECT value, n FROM sift_facets('t', 'k', 'fox', 0)").fetchall(), [])


class Transactions(TmpDb):
    def test_random_savepoints_against_a_plain_table(self):
        """The index follows a plain table through nested savepoints, rollbacks, deletes, updates and commits"""
        for seed in range(6):
            rnd, db, depth = random.Random(seed), connect(), 0
            db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
            db.execute('CREATE TABLE plain(id INTEGER PRIMARY KEY, body)')
            db.execute('BEGIN')
            for _ in range(150):
                op, i = rnd.randrange(9), rnd.randrange(1, 60)
                if op < 4:
                    body = text(rnd, 6, 20)
                    db.execute('INSERT OR REPLACE INTO t(rowid, body) VALUES (?, ?)', (i, body))
                    db.execute('INSERT OR REPLACE INTO plain VALUES (?, ?)', (i, body))
                elif op == 4:
                    db.execute('DELETE FROM t WHERE rowid = ?', (i,))
                    db.execute('DELETE FROM plain WHERE id = ?', (i,))
                elif op == 5:
                    depth += 1
                    db.execute(f'SAVEPOINT s{depth}')
                elif op == 6 and depth:
                    back = rnd.randrange(1, depth + 1)
                    db.execute(f'ROLLBACK TO s{back}')
                    depth = back
                elif op == 7 and depth:
                    db.execute(f'RELEASE s{depth}')
                    depth -= 1
                elif op == 8:
                    db.execute(rnd.choice(['COMMIT', 'ROLLBACK']))
                    db.execute('BEGIN')
                    depth = 0
                word = 'w%d' % rnd.randrange(20)
                want = [r[0] for r in db.execute("SELECT id FROM plain WHERE ' ' || body || ' ' LIKE ? ORDER BY id", (f'% {word} %',))]
                self.assertEqual(ids(db, word), want, (seed, word))
            db.execute('COMMIT')
            check(db)

    def test_failed_statement_leaves_the_transaction_usable(self):
        db = connect()
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
        db.execute('BEGIN')
        fill(db, 1, 50)
        before = answers(db)
        with self.assertRaises(sqlite3.Error):
            db.execute("INSERT INTO t(rowid, body) VALUES (900, 'w1'), (1, 'w1')")
        self.assertEqual(answers(db), before)
        db.execute('COMMIT')
        check(db)


class Killed(TmpDb):
    WRITER = '''
db = connect(sys.argv[1], sys.argv[2])
rnd, n = random.Random(7), int(sys.argv[3])
while True:
    db.execute('BEGIN')
    for i in range(20):
        body = ' '.join('w%d' % rnd.randrange(60) for _ in range(12))
        db.execute('INSERT INTO t(rowid, body) VALUES (?, ?)', (n, body))
        db.execute('INSERT INTO plain VALUES (?, ?)', (n, body))
        n += 1
    if n > 60:
        gone = rnd.randrange(1, n)
        db.execute('DELETE FROM t WHERE rowid = ?', (gone,))
        db.execute('DELETE FROM plain WHERE id = ?', (gone,))
    db.execute('COMMIT')
    print(n, flush=True)
'''

    def killed(self, journal):
        db = connect(self.path)
        db.execute(f'PRAGMA journal_mode={journal}')
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, automerge=3)')
        db.execute('CREATE TABLE plain(id INTEGER PRIMARY KEY, body)')
        db.close()
        rnd, first = random.Random(3), 1
        for _ in range(12):
            writer = subprocess.Popen([sys.executable, '-I', '-c', PRELUDE + self.WRITER, self.path, EXT, str(first)], stdout=subprocess.PIPE)
            writer.stdout.readline()
            time.sleep(rnd.random() * 0.12)
            writer.send_signal(signal.SIGKILL)
            writer.communicate()
            db = connect(self.path)
            check(db)
            rows = db.execute('SELECT id, body FROM plain').fetchall()
            self.assertEqual(db.execute('SELECT rowid, body FROM t').fetchall(), rows)
            for word in ('w1', 'w30'):
                self.assertEqual(ids(db, word), [i for i, body in rows if word in body.split()])
            first = db.execute('SELECT max(id) + 1 FROM plain').fetchone()[0]
            db.close()

    def test_writer_killed_with_a_rollback_journal(self):
        self.killed('DELETE')

    def test_writer_killed_with_a_wal(self):
        self.killed('WAL')


class Damaged(TmpDb):
    """Whatever is stored, a query answers or fails with an error: the process survives"""
    READER = '''
db = connect(sys.argv[1], sys.argv[2])
for sql in ["SELECT count(*) FROM t WHERE t MATCH 'w1 OR w2'", "SELECT rowid FROM t WHERE t MATCH 'w1 w2' ORDER BY rank LIMIT 9",
            "SELECT sift_count('t', '\\"w3 w4\\"')", "SELECT count(*) FROM t WHERE t MATCH 'w*'", "INSERT INTO t(t, rank) VALUES ('integrity-check', 1)",
            "DELETE FROM t WHERE rowid = 5", "INSERT INTO t(t) VALUES ('optimize')", "SELECT * FROM sift_facets('t', 't', 'w1')"]:
    try:
        db.execute(sql).fetchall()
    except sqlite3.Error as e:
        print(type(e).__name__, e)
'''

    def setUp(self):
        super().setUp()
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, chunk=4096)')
        fill(db, 1, 400)
        fill(db, 400, 700)
        db.close()
        with open(self.path, 'rb') as f:
            self.good = f.read()

    def survives(self, damage):
        with open(self.path, 'wb') as f:
            f.write(self.good)
        db = sqlite3.connect(self.path)
        damage(db)
        db.commit()
        db.close()
        done = run(self.READER, self.path, EXT)
        self.assertEqual(done.returncode, 0, done.stderr[-600:])
        return done.stdout

    def test_damaged_manifest(self):
        for column in ('header_blk', 'first_blk', 'sb_lo', 'sb_hi', 'ndocs', 'sum_dl', 'bytes', 'flags'):
            for value in (0, 1, -1, 4294967295):
                with self.subTest(column=column, value=value):
                    self.survives(lambda db: db.execute(f'UPDATE t_segs SET {column} = ?', (value,)))

    def test_missing_rows(self):
        self.assertIn('metadata', self.survives(lambda db: db.execute('DELETE FROM t_meta')))
        self.assertIn('format', self.survives(lambda db: db.execute('DELETE FROM t_config')))
        self.assertIn('missing', self.survives(lambda db: db.execute('DELETE FROM t_chunks')))
        self.assertIn('Error', self.survives(lambda db: db.execute('DELETE FROM t_content WHERE id = 7')))

    def test_short_and_empty_chunks(self):
        for size in (0, 1, 100, 4095):
            with self.subTest(size=size):
                self.survives(lambda db: db.execute('UPDATE t_chunks SET data = substr(data, 1, ?)', (size,)))

    def test_changed_bytes(self):
        rnd = random.Random(11)

        def flip(db):
            rows = db.execute('SELECT id, data FROM t_chunks').fetchall()
            for row, data in rnd.sample(rows, 2):
                data = bytearray(data)
                for _ in range(rnd.choice((1, 4, 64))):
                    data[rnd.randrange(len(data))] = rnd.randrange(256)
                db.execute('UPDATE t_chunks SET data = ? WHERE id = ?', (bytes(data), row))
        for n in range(40):
            with self.subTest(n=n):
                self.survives(flip)


class Connections(TmpDb):
    def test_threads_with_their_own_connections(self):
        db = connect(self.path)
        db.execute('PRAGMA journal_mode=WAL')
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, automerge=3)')
        fill(db, 1, 200)
        failures, stop = [], threading.Event()

        def read(seed):
            try:
                rnd = random.Random(seed)
                own = sqlite3.connect(self.path, isolation_level=None, timeout=20)
                own.enable_load_extension(True)
                own.load_extension(EXT)
                while not stop.is_set():
                    q = rnd.choice(QUERIES)
                    own.execute('BEGIN')
                    found = ids(own, q)
                    counted = own.execute("SELECT sift_count('t', ?)", (q,)).fetchone()[0]
                    own.execute('COMMIT')
                    if len(found) != counted or found != sorted(set(found)):
                        failures.append((q, len(found), counted))
                own.close()
            except Exception as e:
                failures.append(repr(e))
        readers = [threading.Thread(target=read, args=(s,)) for s in range(4)]
        for r in readers:
            r.start()
        for n in range(200, 1000, 20):
            fill(db, n, n + 20)
            db.execute('DELETE FROM t WHERE rowid = ?', (n // 2,))
        stop.set()
        for r in readers:
            r.join()
        self.assertEqual(failures, [])
        check(db)

    def test_a_snapshot_keeps_its_answers(self):
        db = connect(self.path)
        db.execute('PRAGMA journal_mode=WAL')
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
        fill(db, 1, 100)
        reader = connect(self.path)
        reader.execute('BEGIN')
        before = answers(reader)
        fill(db, 100, 200)
        db.execute('DELETE FROM t WHERE rowid < 50')
        db.execute("INSERT INTO t(t) VALUES ('optimize')")
        self.assertEqual(answers(reader), before)
        reader.execute('COMMIT')
        self.assertEqual(answers(reader), answers(db))


class Exchange(TmpDb):
    """The stored bytes and the answers are pinned; files of one build are read, changed and checked by another"""
    PINNED = {'make': 'a932607535e59ad7', 'more': 'bf78535444218fd3', 'delete': 'd1ebab158810d341', 'merge': '7f17edc68b4b11c3'}
    STEP = '''
import hashlib
db = connect(sys.argv[1], sys.argv[2])
steps = {
    'make': ["CREATE VIRTUAL TABLE t USING sift(title, body, stemmer=none, automerge=0)", "CREATE VIRTUAL TABLE n USING sift(body, positions=0, chunk=4096)"],
    'more': [], 'delete': ["DELETE FROM t WHERE rowid % 7 = 3", "DELETE FROM n WHERE rowid % 5 = 1"],
    'merge': ["INSERT INTO t(t) VALUES ('optimize')", "INSERT INTO n(n, rank) VALUES ('merge', 2)"]}[sys.argv[3]]
for sql in steps:
    db.execute(sql)
if sys.argv[3] in ('make', 'more'):
    rnd, first = random.Random(sys.argv[3]), 1 if sys.argv[3] == 'make' else 3000
    for part in range(3):
        db.execute('BEGIN')
        for i in range(first + part * 700, first + part * 700 + 700):
            words = ['w%d' % min(rnd.randrange(400), rnd.randrange(400)) for _ in range(rnd.randrange(1, 40))]
            db.execute('INSERT INTO t(rowid, title, body) VALUES (?, ?, ?)', (i, words[0], ' '.join(words)))
            db.execute('INSERT INTO n(rowid, body) VALUES (?, ?)', (i, ' '.join(words)))
        db.execute('COMMIT')
for t in 'tn':
    db.execute(f"INSERT INTO {t}({t}, rank) VALUES ('integrity-check', 1)")
    for q in ['w1', 'w1 w2', 'w3 OR w4', '"w5 w6"', 'w1 NOT w2', 'w1*', 'w?', '/w[12]/', 'w10~1', 'w2 w3^3'] + ['title:w1'] * (t == 't'):
        print(t, q, db.execute(f'SELECT rowid FROM {t} WHERE {t} MATCH ? ORDER BY rowid', (q,)).fetchall(),
              db.execute(f'SELECT rowid, rank FROM {t} WHERE {t} MATCH ? ORDER BY rank LIMIT 20', (q,)).fetchall())
    for s in ('chunks', 'segs', 'meta', 'config'):
        print(t, s, hashlib.sha256(repr(db.execute(f'SELECT * FROM {t}_{s} ORDER BY 1').fetchall()).encode()).hexdigest())
'''

    def chain(self, name, exts):
        path, out = os.path.join(self.dir.name, name), []
        for ext, step in zip(exts, self.PINNED):
            done = run(self.STEP, path, ext, step)
            self.assertEqual(done.returncode, 0, done.stderr[-800:])
            out.append(done.stdout.splitlines())
        return out

    def test_stored_bytes_and_answers_are_pinned(self):
        found = {step: hashlib.sha256('\n'.join(lines).encode()).hexdigest()[:16] for step, lines in zip(self.PINNED, self.chain('own', [EXT] * 4))}
        self.assertEqual(found, self.PINNED)

    @unittest.skipUnless(OTHER, 'SIFT_EXT_OTHER names no other build')
    def test_every_order_of_builds_gives_the_same_file(self):
        want = self.chain('other', [OTHER] * 4)
        for name, exts in (('own', [EXT] * 4), ('own-other', [EXT, OTHER] * 2), ('other-own', [OTHER, EXT] * 2)):
            for step, (a, b) in enumerate(zip(self.chain(name, exts), want)):
                self.assertEqual([x for x, y in zip(a, b) if x != y], [], (name, step))


if __name__ == '__main__':
    unittest.main()
