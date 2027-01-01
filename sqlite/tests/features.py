"""Tests of what makes the extension a product: the bounded cache, merging and crashes, content modes, snippets and
facets, commands and loading.

    python3 -I tests/features.py [-v]        (needs build/sift.so)
"""
import os
import random
import re
import shutil
import sqlite3
import subprocess
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from sift import EXT, TmpDb, connect, ids, segs, top  # noqa: E402

# the release version: sqlite/VERSION unless the build was given another (SIFT_VERSION, as the packaging does)
VERSION = os.environ.get('SIFT_VERSION') or open(os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'VERSION')).read().strip()
WORDS = ['w%d' % i for i in range(300)]


def stat(db, table='t'):
    return {k: int(v) for k, v in (kv.split('=') for kv in db.execute('SELECT sift_stat(?)', (table,)).fetchone()[0].split())}


def fill(db, n, seed=1, per_txn=0, table='t', start=1, vocab=300):
    rnd = random.Random(seed)
    words = ['w%d' % i for i in range(vocab)]
    db.execute('BEGIN')
    for i in range(start, start + n):
        db.execute(f'INSERT INTO {table}(rowid, body) VALUES (?, ?)', (i, ' '.join(rnd.choice(words) for _ in range(40))))
        if per_txn and i % per_txn == 0:
            db.execute('COMMIT')
            db.execute('BEGIN')
    db.execute('COMMIT')


QUERIES = ['w1', 'w1 AND w2', 'w3 OR w4 OR w5', '"w6 w7"', 'w1 NOT w2', 'w1*', 'w2 w3^3', 'w10 AND w11 AND w12']


def answers(db, table='t', ranked=True, spread=False):
    """Match sets, counts and (with ranked) the top 20. Dead documents still weigh in the statistics until a merge
    purges them, so the order of a ranked answer is only compared where nothing was deleted."""
    qs = QUERIES + (['w%d' % i for i in range(0, 4000, 7)] if spread else [])
    return [(ids(db, q, table), top(db, q, 20, table) if ranked else None,
             db.execute('SELECT sift_count(?, ?)', (table, q)).fetchone()[0]) for q in qs]


class Cache(TmpDb):
    def test_repeated_counts_reuse_the_directory(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, automerge=0)')
        fill(db, 300, per_txn=100)
        db.execute("SELECT sift_drop_cache('t')")

        def reads():
            s = stat(db)
            return s['cache_hits'] + s['cache_misses']

        def count_reads():
            before = reads()
            self.assertEqual(db.execute("SELECT sift_count('t','absent')").fetchone(), (0,))
            return reads() - before

        cold = count_reads()
        self.assertLess(count_reads(), cold)
        self.assertEqual(stat(db)['pinned'], 0)

    def test_count_after_reusing_rolled_back_generation(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, automerge=0)')
        db.execute("INSERT INTO t(rowid,body) VALUES (1,'common')")
        db.execute('SAVEPOINT point')
        db.execute("INSERT INTO t(rowid,body) VALUES (2,'common discarded')")
        self.assertEqual(db.execute("SELECT sift_count('t','discarded')").fetchone(), (1,))
        db.execute('ROLLBACK TO point')
        db.execute("INSERT INTO t(rowid,body) VALUES (90000,'common replacement')")
        self.assertEqual(ids(db, 'replacement'), [90000])
        db.execute('RELEASE point')
        other = connect(self.path)
        other.execute("DELETE FROM t WHERE rowid=1")
        self.assertEqual(db.execute("SELECT sift_count('t','common')").fetchone(), (1,))
        other.execute("INSERT INTO t(t) VALUES ('optimize')")
        self.assertEqual(ids(db, 'common'), [90000])
        self.assertEqual(ids(db, 'discarded'), [])
        self.assertEqual(stat(db)['pin_leaks'], 0)

    def test_tiny_cache_gives_the_same_answers(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, chunk=4096)')
        fill(db, 20000, vocab=4000)
        want = answers(db, spread=True)
        db.close()
        db = connect(self.path)
        db.execute("INSERT INTO t(t, rank) VALUES ('cache-size', 1)")
        self.assertEqual(answers(db, spread=True), want)
        s = stat(db)
        self.assertGreater(s['evictions'], 0)
        self.assertEqual(s['pinned'], 0)
        self.assertEqual(s['pin_leaks'], 0)
        self.assertLess(s['cached_bytes'], s['bytes'])

    def test_cache_stays_within_its_bound(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, chunk=8192)')
        fill(db, 4000)
        db.close()
        db = connect(self.path)
        db.execute("INSERT INTO t(t, rank) VALUES ('cache-size', 512)")
        for q in QUERIES:
            ids(db, q)
            top(db, q, 20)
        s = stat(db)
        self.assertLessEqual(s['cached_bytes'], 4 * 512 * 1024 + 64 * 8192 * 3)
        self.assertEqual(s['pin_leaks'], 0)

    def test_cache_size_option_and_drop_cache(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, cache_size=256)')
        fill(db, 500)
        ids(db, 'w1')
        self.assertGreater(stat(db)['cached_bytes'], 0)
        db.execute("SELECT sift_drop_cache('t')")
        self.assertEqual(stat(db)['cached_bytes'], 0)
        self.assertEqual(len(ids(db, 'w1')), len(ids(db, 'w1')))

    def test_cache_changes_preserve_uncommitted_deletes(self):
        for action in ("SELECT sift_drop_cache('t')", "INSERT INTO t(t,rank) VALUES ('cache-size',512)"):
            for finish in ('COMMIT', 'ROLLBACK'):
                with self.subTest(action=action, finish=finish):
                    db = connect(':memory:')
                    db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, automerge=0)')
                    db.execute("INSERT INTO t(rowid,body) VALUES (1,'term'), (2,'term'), (3,'term')")
                    db.execute('BEGIN')
                    db.execute('DELETE FROM t WHERE rowid=2')
                    db.execute(action).fetchall()
                    db.execute(finish)
                    self.assertEqual(ids(db, 'term'), [1, 3] if finish == 'COMMIT' else [1, 2, 3])
                    db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")
                    db.close()

    def test_chunk_sizes_agree(self):
        res = []
        for chunk in (4096, 8192, 16384, 65536):
            db = connect(':memory:')
            db.execute(f'CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, chunk={chunk})')
            fill(db, 800)
            res.append(answers(db))
        for r in res[1:]:
            self.assertEqual(r, res[0])

    def test_two_connections_see_commits(self):
        a = connect(self.path)
        a.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
        fill(a, 100)
        b = connect(self.path)
        self.assertEqual(len(ids(b, 'w1')), len(ids(a, 'w1')))
        fill(a, 100, seed=2, start=101)
        self.assertEqual(ids(b, 'w1'), ids(a, 'w1'))
        a.execute("INSERT INTO t(t) VALUES ('optimize')")
        self.assertEqual(ids(b, 'w1'), ids(a, 'w1'))
        self.assertEqual(stat(b)['segments'], 1)


class Merge(TmpDb):
    def test_merge_steps_keep_the_answers(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, automerge=0)')
        fill(db, 1200, per_txn=100)
        want = answers(db)
        n = segs(db)
        self.assertGreater(n, 8)
        db.execute("INSERT INTO t(t, rank) VALUES ('merge', 1)")
        self.assertLess(segs(db), n)
        self.assertEqual(answers(db), want)
        db.execute("INSERT INTO t(t) VALUES ('optimize')")
        self.assertEqual(segs(db), 1)
        self.assertEqual(answers(db), want)

    def test_merge_purges_deletes(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, automerge=0)')
        fill(db, 1200, per_txn=100)
        db.execute('DELETE FROM t WHERE rowid % 5 = 0')
        want = answers(db, ranked=False)
        db.execute("INSERT INTO t(t) VALUES ('optimize')")
        self.assertEqual(segs(db), 1)
        self.assertEqual(answers(db, ranked=False), want)
        self.assertEqual(db.execute('SELECT count(*) FROM t').fetchone()[0], 960)
        full = connect(':memory:')
        full.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, automerge=0)')
        fill(full, 1200, per_txn=100)
        full.execute('DELETE FROM t WHERE rowid % 5 = 0')
        full.execute("INSERT INTO t(t) VALUES ('rebuild')")
        self.assertEqual(answers(db), answers(full))
        db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")

    def test_merge_reports_a_damaged_segment_as_a_malformed_database(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, automerge=0)')
        fill(db, 200, per_txn=100)
        db.execute('UPDATE t_chunks SET data = zeroblob(length(data))')
        db.close()
        with self.assertRaisesRegex(sqlite3.DatabaseError, 'sift table "t": block .* is not a page of type') as found:
            connect(self.path).execute("INSERT INTO t(t) VALUES ('optimize')")
        self.assertIs(type(found.exception), sqlite3.DatabaseError)      # SQLITE_CORRUPT_VTAB; SQLITE_ERROR is an OperationalError

    def test_automerge_after_flush(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, automerge=4)')
        for k in range(12):
            fill(db, 50, seed=k, start=1 + 50 * k)
        self.assertLessEqual(segs(db), 5)
        db2 = connect(':memory:')
        db2.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, automerge=0)')
        for k in range(12):
            fill(db2, 50, seed=k, start=1 + 50 * k)
        self.assertEqual(segs(db2), 12)
        self.assertEqual(answers(db), answers(db2))
        db2.execute("INSERT INTO t(t, rank) VALUES ('automerge', 3)")

    def test_rollback_leaves_old_segments(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
        fill(db, 600, per_txn=100)
        want, n = answers(db), segs(db)
        db.execute('BEGIN')
        db.execute("INSERT INTO t(t) VALUES ('optimize')")
        self.assertEqual(segs(db), 1)
        self.assertEqual(answers(db), want)
        db.execute('ROLLBACK')
        self.assertEqual(segs(db), n)
        self.assertEqual(answers(db), want)
        db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")

    def test_rolled_back_deletes_in_segments_come_back(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
        fill(db, 600, per_txn=100)
        want = answers(db)
        db.execute('BEGIN')
        db.execute('DELETE FROM t WHERE rowid % 3 = 0')
        self.assertNotEqual(answers(db), want)
        db.execute('ROLLBACK')
        self.assertEqual(answers(db), want)
        db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")
        db.execute('BEGIN')
        db.execute('DELETE FROM t WHERE rowid % 3 = 0')
        db.execute('SAVEPOINT a')
        db.execute('DELETE FROM t WHERE rowid % 3 = 1')
        db.execute('ROLLBACK TO a')
        db.execute('RELEASE a')
        db.execute('COMMIT')
        self.assertEqual(db.execute('SELECT count(*) FROM t').fetchone()[0], 400)
        db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")

    def test_insert_or_replace(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
        db.execute("INSERT INTO t(rowid, body) VALUES (1, 'old text'), (2, 'other')")
        db.execute("INSERT OR REPLACE INTO t(rowid, body) VALUES (1, 'new text')")
        self.assertEqual(ids(db, 'old'), [])
        self.assertEqual(ids(db, 'text'), [1])
        with self.assertRaises(sqlite3.Error):
            db.execute("INSERT INTO t(rowid, body) VALUES (2, 'dup')")

    def test_failed_merge_leaves_old_segments(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, chunk=4096)')
        fill(db, 600, per_txn=100)
        want, n = answers(db), segs(db)
        db.execute("INSERT INTO t(t, rank) VALUES ('x-fault', 1000003)")
        with self.assertRaises(sqlite3.Error) as e:
            db.execute("INSERT INTO t(t) VALUES ('optimize')")
        self.assertIn('injected fault', str(e.exception))
        self.assertEqual(segs(db), n)
        self.assertEqual(answers(db), want)
        db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")
        db.execute("INSERT INTO t(t) VALUES ('optimize')")
        self.assertEqual(segs(db), 1)
        self.assertEqual(answers(db), want)

    def test_merge_before_a_flush_drops_what_the_transaction_deleted(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, chunk=4096)')
        db.execute("INSERT INTO t(t, rank) VALUES ('automerge', 0)")
        most = 1023
        for i in range(1, most + 1):
            db.execute('INSERT INTO t(rowid, body) VALUES (?, ?)', (i, 'common w%d' % i))
        self.assertEqual(segs(db), most)
        db.execute('BEGIN')
        db.execute('DELETE FROM t WHERE rowid % 2 = 1')
        db.execute("INSERT INTO t(rowid, body) VALUES (5000, 'common')")
        db.execute('COMMIT')
        self.assertLess(segs(db), most)
        self.assertEqual(ids(db, 'common'), list(range(2, most + 1, 2)) + [5000])
        db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")

    def test_killed_merge_leaves_old_segments(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, chunk=4096)')
        fill(db, 600, per_txn=100)
        want, n = answers(db), segs(db)
        db.close()
        code = ("import sqlite3,sys;d=sqlite3.connect(sys.argv[1],isolation_level=None);d.enable_load_extension(True);"
                "d.load_extension(sys.argv[2]);d.execute(\"INSERT INTO t(t, rank) VALUES ('x-fault', 2000003)\");"
                "d.execute(\"INSERT INTO t(t) VALUES ('optimize')\")")
        r = subprocess.run([sys.executable, '-I', '-c', code, self.path, EXT])
        self.assertEqual(r.returncode, 86)
        db = connect(self.path)
        self.assertEqual(segs(db), n)
        self.assertEqual(answers(db), want)
        db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")
        db.execute("INSERT INTO t(t) VALUES ('optimize')")
        self.assertEqual(answers(db), want)

    def test_merge_bounded_by_the_cache(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, chunk=8192)')
        fill(db, 2000, per_txn=250)
        want = answers(db)
        db.execute("INSERT INTO t(t, rank) VALUES ('cache-size', 256)")
        db.execute("INSERT INTO t(t) VALUES ('optimize')")
        self.assertEqual(answers(db), want)
        s = stat(db)
        self.assertEqual(s['pin_leaks'], 0)
        self.assertEqual(s['pinned'], 0)


class Parallel(TmpDb):
    """Scans over enough postings to be shared (every document has c1..c4), against the same scans run serially."""
    QS = ['c1 OR c2 OR c3 OR c4 OR c5 OR c6', 'c1 OR c2 OR c3 OR c4 OR c5 OR c6 OR w7', 'c1 AND c2 AND c3 AND c4 AND c5 AND c6',
          'w4 OR w5', '"c1 c2 c3 c4"', '"c1 c2 c3 c4" OR w9', 'c1 OR w1*', 'c1 OR c2 NOT w2']

    def fill(self, db, n=30000, vocab=500):
        rnd = random.Random(2)
        db.execute('BEGIN')
        for i in range(1, n + 1):
            db.execute('INSERT INTO t(rowid, body) VALUES (?, ?)',
                       (i, 'c1 c2 c3 c4 c5 c6 c7 c8 ' + ' '.join('w%d' % rnd.randrange(vocab) for _ in range(8))))
            if i % 10000 == 0:
                db.execute('COMMIT')
                db.execute('BEGIN')
        db.execute('COMMIT')

    def answers_of(self, db):
        return [(db.execute('SELECT rowid, rank FROM t WHERE t MATCH ? ORDER BY rank LIMIT 25', (q,)).fetchall(),
                 db.execute('SELECT sift_count(?, ?)', ('t', q)).fetchone()[0], ids(db, q)) for q in self.QS]

    def test_parallel_scans_equal_serial_ones(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, chunk=8192, cache_size=262144, automerge=0)')
        self.fill(db)
        want = self.answers_of(db)
        self.assertEqual(stat(db)['parallel_scans'], 0)
        for n in (2, 4, 8):
            db.execute("INSERT INTO t(t, rank) VALUES ('parallel', ?)", (n,))
            self.assertEqual(self.answers_of(db), want, n)
        s = stat(db)
        self.assertGreater(s['parallel_scans'], 15)
        self.assertEqual(s['pin_leaks'], 0)
        self.assertEqual(s['pinned'], 0)

    def test_parallel_offset_across_ties_after_deletes(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, cache_size=262144, automerge=0)')
        self.fill(db)
        db.execute('DELETE FROM t WHERE rowid IN (1, 10001, 20001)')
        sql = 'SELECT rowid, rank FROM t WHERE t MATCH ? ORDER BY rank LIMIT 17 OFFSET 9990'
        expected = db.execute(sql, (self.QS[0],)).fetchall()
        self.assertEqual([row for row, _ in expected], [*range(9992, 10001), *range(10002, 10010)])
        db.execute("INSERT INTO t(t,rank) VALUES ('parallel',4)")
        self.assertEqual(db.execute(sql, (self.QS[0],)).fetchall(), expected)
        self.assertEqual(stat(db)['parallel_scans'], 1)
        self.assertEqual(stat(db)['pinned'], 0)

    def test_cache_resize_requires_preloading_again(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, chunk=8192, parallel=2, cache_size=262144)')
        self.fill(db)
        query = 'c1 OR c2 OR c3 OR c4 OR c5 OR c6'
        expected = top(db, query)
        self.assertEqual(stat(db)['parallel_scans'], 1)
        db.execute("INSERT INTO t(t,rank) VALUES ('cache-size',1)")
        self.assertEqual(top(db, query), expected)
        self.assertEqual(stat(db)['parallel_scans'], 1)

    def test_small_scans_and_small_caches_stay_serial(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, chunk=8192, parallel=4, cache_size=1)')
        self.fill(db, 30000, vocab=4000)
        top(db, 'c1 OR c2 OR c3 OR c4 OR c5 OR c6')
        self.assertGreater(stat(db)['bytes'], 64 * 8192)
        self.assertEqual(stat(db)['parallel_scans'], 0)
        small = connect(':memory:')
        small.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, parallel=4, cache_size=262144)')
        fill(small, 500, vocab=50)
        top(small, 'w1 OR w2')
        self.assertEqual(stat(small)['parallel_scans'], 0)


class Content(TmpDb):
    def test_external_content(self):
        db = connect(self.path)
        db.execute('CREATE TABLE docs(id INTEGER PRIMARY KEY, body TEXT)')
        db.execute("CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, content='docs', content_rowid='id')")
        db.executemany('INSERT INTO docs(id, body) VALUES (?, ?)',
                       [(1, 'the quick brown fox'), (2, 'a quick red fox'), (3, 'lazy dogs sleep')])
        for i in (1, 2, 3):
            db.execute('INSERT INTO t(rowid, body) SELECT id, body FROM docs WHERE id = ?', (i,))
        self.assertEqual(ids(db, 'quick'), [1, 2])
        self.assertEqual(ids(db, '"quick brown"'), [1])
        self.assertEqual(db.execute("SELECT body FROM t WHERE t MATCH 'lazy'").fetchall(), [('lazy dogs sleep',)])
        # delete protocol: the index needs only the rowid; the user's table is changed by the user
        db.execute("INSERT INTO t(t, rowid) VALUES ('delete', 2)")
        db.execute('DELETE FROM docs WHERE id = 2')
        self.assertEqual(ids(db, 'quick'), [1])
        # update: delete the old entry, change the table, add the new one
        db.execute("INSERT INTO t(t, rowid) VALUES ('delete', 3)")
        db.execute("UPDATE docs SET body = 'sleepy cats' WHERE id = 3")
        db.execute('INSERT INTO t(rowid, body) SELECT id, body FROM docs WHERE id = 3')
        self.assertEqual(ids(db, 'dogs'), [])
        self.assertEqual(ids(db, 'cats'), [3])
        db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")
        db.execute("INSERT INTO t(t) VALUES ('rebuild')")
        self.assertEqual(ids(db, 'cats'), [3])
        self.assertEqual(ids(db, 'quick'), [1])
        self.assertEqual(db.execute("SELECT count(*) FROM sqlite_master WHERE name = 't_content'").fetchone()[0], 0)

    def test_contentless(self):
        db = connect(self.path)
        db.execute("CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, content='')")
        db.executemany('INSERT INTO t(rowid, body) VALUES (?, ?)',
                       [(1, 'the quick brown fox'), (2, 'a quick red fox'), (3, 'lazy dogs sleep')])
        self.assertEqual(ids(db, 'quick'), [1, 2])
        self.assertEqual(ids(db, '"quick brown"'), [1])
        self.assertEqual(top(db, 'fox', 5), top(db, 'fox', 5))
        self.assertEqual(db.execute("SELECT sift_count('t', 'quick OR dogs')").fetchone()[0], 3)
        self.assertEqual(db.execute("SELECT body FROM t WHERE t MATCH 'lazy'").fetchall(), [(None,)])
        db.execute("INSERT INTO t(t, rowid) VALUES ('delete', 2)")
        self.assertEqual(ids(db, 'quick'), [1])
        with self.assertRaises(sqlite3.Error):
            db.execute('DELETE FROM t WHERE rowid = 1')
            db.execute("INSERT INTO t(t, rowid) VALUES ('delete', 1)")
            db.execute("INSERT INTO t(t) VALUES ('rebuild')")
        db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")

    def test_contentless_is_smaller(self):
        sizes = {}
        for mode, opt in (('internal', ''), ('contentless', ", content=''")):
            path = self.path + mode
            db = connect(path)
            db.execute(f'CREATE VIRTUAL TABLE t USING sift(body, stemmer=none{opt})')
            fill(db, 1500)
            db.execute("INSERT INTO t(t) VALUES ('optimize')")
            db.close()
            sizes[mode] = os.path.getsize(path)
        self.assertLess(sizes['contentless'], sizes['internal'])

    def test_plain_delete_on_contentless_is_refused(self):
        db = connect(self.path)
        db.execute("CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, content='')")
        db.execute("INSERT INTO t(rowid, body) VALUES (1, 'a b')")
        with self.assertRaises(sqlite3.Error):
            db.execute('INSERT INTO t(t, rowid) VALUES (\'nope\', 1)')


class Aux(TmpDb):
    def setUp(self):
        super().setUp()
        self.db = connect(self.path)
        self.db.execute('CREATE VIRTUAL TABLE t USING sift(title, body, stemmer=none)')
        self.db.executemany('INSERT INTO t(rowid, title, body) VALUES (?, ?, ?)', [
            (1, 'Friendly case', 'a very friendly support and a nice case with friendly people near the old town square'),
            (2, 'Dirty', 'dirty cables'),
            (3, 'Case bar', 'the case bar was friendly'),
            (4, 'x', 'friendly case')])

    def test_highlight(self):
        r = dict(self.db.execute("SELECT rowid, sift_highlight(t, 1, '<b>', '</b>') FROM t WHERE t MATCH 'friendly case'"))
        self.assertEqual(r[4], '<b>friendly</b> <b>case</b>')
        self.assertEqual(r[3], 'the <b>case</b> bar was <b>friendly</b>')
        r = dict(self.db.execute("SELECT rowid, sift_highlight(t, 1, '<', '>') FROM t WHERE t MATCH '\"friendly case\"'"))
        self.assertEqual(r[4], '<friendly case>')
        self.assertNotIn('<', r[1])
        r = dict(self.db.execute("SELECT rowid, sift_highlight(t, 0, '<', '>') FROM t WHERE t MATCH 'case NOT dirty'"))
        self.assertEqual(r[1], 'Friendly <case>')
        r = dict(self.db.execute("SELECT rowid, sift_highlight(t, 1, '[', ']') FROM t WHERE t MATCH 'fri*'"))
        self.assertEqual(r[4], '[friendly] case')

    def test_snippet(self):
        r = dict(self.db.execute("SELECT rowid, sift_snippet(t, 1, '[', ']', '...', 6) FROM t WHERE t MATCH 'friendly case'"))
        self.assertEqual(r[1], '...[friendly] support and a nice [case]...')
        self.assertEqual(r[4], '[friendly] [case]')

    def test_bm25_is_the_rank(self):
        rows = self.db.execute("SELECT sift_bm25(t), rank FROM t WHERE t MATCH 'friendly case' ORDER BY rank").fetchall()
        self.assertEqual(len(rows), 3)
        for a, b in rows:
            self.assertEqual(a, b)
            self.assertLess(a, 0)
        self.assertEqual(rows, sorted(rows, key=lambda r: r[1]))

    def test_text_forms(self):
        self.assertEqual(self.db.execute("SELECT sift_highlight_text('t', 'The friendly case bar', 'friendly OR bar', '<', '>')").fetchone()[0],
                         'The <friendly> case <bar>')
        self.assertEqual(self.db.execute(
            "SELECT sift_snippet_text('t', 'one two three four five six seven eight', 'six', '<', '>', '..', 3)").fetchone()[0],
            '..five <six> seven..')
        self.assertEqual(self.db.execute(
            "SELECT sift_snippet_text('t', 'one two', 'two', '<', '>', '..', 9)").fetchone()[0], 'one <two>')

    def test_outside_match_is_an_error(self):
        with self.assertRaises(sqlite3.Error):
            self.db.execute("SELECT sift_highlight(t, 1, '<', '>') FROM t").fetchall()


class Facets(TmpDb):
    def test_facets_agree_with_group_by(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
        db.execute("CREATE VIRTUAL TABLE cat USING sift(c, analyzer='keyword', stemmer=none, positions=0)")
        db.execute('CREATE TABLE plain(id INTEGER PRIMARY KEY, body TEXT, c TEXT)')
        rnd = random.Random(7)
        cats = ['headset', 'speaker', 'cable', 'charger', 'adapter']
        for flush in range(3):
            db.execute('BEGIN')
            for i in range(flush * 400 + 1, flush * 400 + 401):
                body = ' '.join(rnd.choice(WORDS[:60]) for _ in range(10))
                c = rnd.choice(cats) if i % 11 else None
                db.execute('INSERT INTO t(rowid, body) VALUES (?, ?)', (i, body))
                db.execute('INSERT INTO plain VALUES (?, ?, ?)', (i, body, c))
                if c:
                    db.execute('INSERT INTO cat(rowid, c) VALUES (?, ?)', (i, c))
            db.execute('COMMIT')
        db.execute('DELETE FROM cat WHERE rowid % 13 = 0')
        db.execute("UPDATE plain SET c = NULL WHERE id % 13 = 0")
        for q in ('w1', 'w1 OR w2', 'w3 AND w4', 'w5*', 'w7 NOT w8'):
            matched = ids(db, q)
            want = db.execute(f"SELECT c, count(*) n FROM plain WHERE id IN ({','.join(map(str, matched)) or 'NULL'}) "
                              "AND c IS NOT NULL GROUP BY c ORDER BY n DESC, c").fetchall()
            got = db.execute("SELECT value, n FROM sift_facets('t', 'cat', ?)", (q,)).fetchall()
            self.assertEqual(got, want, q)
            nulls = db.execute(f"SELECT count(*) FROM plain WHERE id IN ({','.join(map(str, matched)) or 'NULL'}) AND c IS NULL").fetchone()[0]
            with_nulls = db.execute("SELECT value, n FROM sift_facets('t', 'cat', ?, -1, 1)", (q,)).fetchall()
            self.assertEqual([r for r in with_nulls if r[0] is not None], want, q)
            self.assertEqual(sum(r[1] for r in with_nulls if r[0] is None), nulls, q)
        got = db.execute("SELECT value FROM sift_facets('t', 'cat', 'w1 OR w2', 2)").fetchall()
        self.assertEqual(len(got), 2)
        db.execute("INSERT INTO cat(cat) VALUES ('optimize')")
        self.assertEqual(db.execute("SELECT value, n FROM sift_facets('t', 'cat', 'w1')").fetchall(),
                         db.execute("SELECT value, n FROM sift_facets('t', 'cat', 'w1')").fetchall())

    def test_unknown_table(self):
        db = connect(self.path)
        with self.assertRaises(sqlite3.Error):
            db.execute("SELECT * FROM sift_facets('nope', 'nope2', 'x')").fetchall()

    def test_facets_follow_every_change(self):
        """The pages of a facet table are kept between calls: nothing that changes the table may leave an old answer."""
        db, other = connect(self.path), None
        db.isolation_level = None
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
        db.execute("CREATE VIRTUAL TABLE cat USING sift(c, analyzer='keyword', stemmer=none, positions=0)")
        db.execute('CREATE TABLE plain(id INTEGER PRIMARY KEY, c TEXT)')
        for i in range(1, 601):
            db.execute("INSERT INTO t(rowid, body) VALUES (?, 'common')", (i,))
        name = 'cat'

        def write(connection, sql, *args):
            connection.execute(sql.format(name), args)
            connection.execute(sql.format('plain').replace('rowid', 'id'), args)

        def check(connection, step):
            want = connection.execute('SELECT c, count(*) n FROM plain GROUP BY c ORDER BY n DESC, c').fetchall()
            for _ in range(2):
                got = connection.execute("SELECT value, n FROM sift_facets('t', ?, 'common')", (name,)).fetchall()
                self.assertEqual(got, want, step)

        db.execute('BEGIN')
        for i in range(1, 601):
            write(db, 'INSERT INTO {}(rowid, c) VALUES (?, ?)', i, 'v%d' % (i % 7))
        check(db, 'insert, not committed')
        db.execute('COMMIT')
        check(db, 'commit')
        write(db, 'DELETE FROM {} WHERE rowid % 5 = 0')
        check(db, 'delete')
        db.execute('BEGIN')
        write(db, 'DELETE FROM {} WHERE rowid % 3 = 0')
        check(db, 'delete, not committed')
        db.execute('SAVEPOINT s')
        write(db, "UPDATE {} SET c = 'new' WHERE rowid % 4 = 1")
        check(db, 'update after a savepoint')
        db.execute('ROLLBACK TO s')
        check(db, 'rollback to the savepoint')
        write(db, "INSERT INTO {}(rowid, c) VALUES (3, 'again')")
        check(db, 'insert after the rollback')
        db.execute('ROLLBACK')
        check(db, 'rollback')
        write(db, "INSERT INTO {}(rowid, c) VALUES (5, 'other')")
        check(db, 'insert after the rollback of all')
        other = connect(self.path)
        other.isolation_level = None
        check(other, 'second connection')
        write(other, 'DELETE FROM {} WHERE rowid % 2 = 0')
        check(other, 'delete by the second connection')
        check(db, 'delete by the second connection, seen by the first')
        db.execute("INSERT INTO cat(cat) VALUES ('optimize')")
        check(db, 'merge')
        check(other, 'merge, seen by the second connection')
        db.execute('ALTER TABLE cat RENAME TO kind')
        name = 'kind'
        check(db, 'rename')
        db.execute('DROP TABLE kind')
        db.execute("CREATE VIRTUAL TABLE kind USING sift(c, analyzer='keyword', stemmer=none, positions=0)")
        db.execute('DELETE FROM plain')
        write(db, "INSERT INTO {}(rowid, c) VALUES (1, 'only')")
        check(db, 'a new table of the same name')
        other.close()
        db.close()

    def test_facets_stay_within_work_mem(self):
        """The values counted, the pages with a match and the rows of the answer are held in all: up to sift_work_mem() kB, or the call fails naming it.
        A value shared by the rows of several superblocks is counted from the batches of its postings."""
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
        db.execute("CREATE VIRTUAL TABLE uniq USING sift(c, analyzer='keyword', stemmer=none, positions=0)")
        db.execute("CREATE VIRTUAL TABLE same USING sift(c, analyzer='keyword', stemmer=none, positions=0)")
        db.execute('BEGIN')
        for i in range(1, 20001):
            db.execute('INSERT INTO t(rowid, body) VALUES (?, ?)', (i, 'common'))
            db.execute('INSERT INTO uniq(rowid, c) VALUES (?, ?)', (i, 'value-%06d' % i))
            db.execute('INSERT INTO same(rowid, c) VALUES (?, ?)', (i, 'shared'))
        db.execute('COMMIT')
        self.assertEqual(db.execute('SELECT sift_work_mem()').fetchone()[0], 1048576)
        self.assertEqual(db.execute("SELECT value, n FROM sift_facets('t', 'same', 'common')").fetchall(), [('shared', 20000)])
        self.assertEqual(db.execute("SELECT count(*), sum(n) FROM sift_facets('t', 'uniq', 'common')").fetchone(), (20000, 20000))
        try:
            db.execute('SELECT sift_work_mem(1024)')
            with self.assertRaisesRegex(sqlite3.Error, r'sift_facets needs \d+ kB, more than sift_work_mem\(\) \(1024 kB\)'):
                db.execute("SELECT count(*) FROM sift_facets('t', 'uniq', 'common')").fetchall()
            self.assertEqual(db.execute("SELECT value, n FROM sift_facets('t', 'same', 'common')").fetchall(), [('shared', 20000)])
            db.execute('SELECT sift_work_mem(4096)')
            self.assertEqual(db.execute("SELECT count(*), sum(n) FROM sift_facets('t', 'uniq', 'common')").fetchone(), (20000, 20000))
        finally:
            db.execute('SELECT sift_work_mem(1048576)')
        with self.assertRaises(sqlite3.Error):
            db.execute('SELECT sift_work_mem(1)').fetchall()


class Commands(TmpDb):
    def test_delete_all_after_unflushed_delete(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, automerge=0)')
        db.execute("INSERT INTO t(rowid,body) VALUES (1,'term'), (2,'term'), (3,'term')")
        db.execute("INSERT INTO t(rowid,body) VALUES (4,'term')")
        for finish in ('ROLLBACK', 'COMMIT'):
            db.execute('BEGIN')
            db.execute('DELETE FROM t WHERE rowid=2')
            db.execute("INSERT INTO t(t) VALUES ('delete-all')")
            db.execute(finish)
            self.assertEqual(ids(db, 'term'), [] if finish == 'COMMIT' else [1, 2, 3, 4])
            db.execute("INSERT INTO t(t,rank) VALUES ('integrity-check',1)")
        db.execute("INSERT INTO t(rowid,body) VALUES (2,'term')")
        self.assertEqual(ids(db, 'term'), [2])

    def test_unknown_command(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body)')
        with self.assertRaises(sqlite3.Error):
            db.execute("INSERT INTO t(t) VALUES ('frobnicate')")

    def test_integrity_check_allows_positions_across_columns(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(title, body, stemmer=none)')
        db.execute("INSERT INTO t(title, body) VALUES ('one', 'one two three')")
        db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")
        self.assertEqual(ids(db, 'body:three'), [1])

    def test_integrity_check_finds_damage(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
        fill(db, 300)
        db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")
        db.execute("INSERT INTO t(t) VALUES ('integrity-check')")
        db.close()
        raw = sqlite3.connect(self.path)
        raw.execute('DELETE FROM t_chunks WHERE id = (SELECT max(id) FROM t_chunks)')
        raw.commit()
        raw.close()
        db = connect(self.path)
        with self.assertRaises(sqlite3.Error):
            db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")

    def test_integrity_check_reports_manifest_mismatch(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
        db.execute("INSERT INTO t(rowid,body) VALUES (1,'foo'), (2,'bar'), (3,'foo bar')")
        db.execute('UPDATE t_segs SET ndocs=4')
        db.close()
        with self.assertRaises(sqlite3.DatabaseError) as found:
            connect(self.path).execute("INSERT INTO t(t) VALUES ('integrity-check')")
        self.assertEqual(found.exception.sqlite_errorcode, sqlite3.SQLITE_CORRUPT_VTAB)
        self.assertEqual(str(found.exception), 'sift index "t" segment 1 is corrupted: Header (gen 1, 3 docs, SBs 0-0, '
                         'avgdl 1.33333) does not match its directory entry.')

    def test_integrity_check_reports_missing_text_in_rowid_order(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none, automerge=0)')
        for base in (100000, 0, 30000):
            db.executemany("INSERT INTO t(rowid,body) VALUES (?, 'term')", [(base + i,) for i in range(20)])
            db.commit()
        db.execute("DELETE FROM t WHERE rowid IN (0, 30001, 100003)")
        db.execute("INSERT INTO t(t,rank) VALUES ('integrity-check',1)")
        db.execute("DELETE FROM t_content WHERE id IN (2, 100002)")
        with self.assertRaisesRegex(sqlite3.Error, r'2 indexed documents are not in the text \(first: rowid 2\)'):
            db.execute("INSERT INTO t(t,rank) VALUES ('integrity-check',1)")

    def test_integrity_check_finds_content_without_index(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
        fill(db, 50)
        db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")
        db.execute("INSERT INTO t_content(id, c0) VALUES (9999, 'ghost')")
        with self.assertRaises(sqlite3.Error):
            db.execute("INSERT INTO t(t, rank) VALUES ('integrity-check', 1)")

    def test_settings_persist(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body)')
        db.execute("INSERT INTO t(t, rank) VALUES ('automerge', 3)")
        db.execute("INSERT INTO t(t, rank) VALUES ('pending-postings', 1234)")
        db.close()
        db = connect(self.path)
        self.assertEqual(db.execute("SELECT count(*) FROM t_config WHERE k = 'automerge' AND v = 3").fetchone()[0], 1)
        self.assertEqual(db.execute("SELECT count(*) FROM t_config WHERE k = 'pending-postings' AND v = 1234").fetchone()[0], 1)
        db.execute("INSERT INTO t(t, rank) VALUES ('parallel', 2)")
        with self.assertRaises(sqlite3.Error):
            db.execute("INSERT INTO t(t, rank) VALUES ('cache-size', -1)")

    def test_shadow_tables_follow_rename_and_drop(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body)')
        db.execute("INSERT INTO t(rowid, body) VALUES (1, 'hello')")
        names = lambda p: sorted(r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE name LIKE ?", (p + '%',)))
        self.assertEqual(names('t'), ['t', 't_chunks', 't_config', 't_content', 't_meta', 't_segs'])
        db.execute('ALTER TABLE t RENAME TO u')
        self.assertEqual(names('t'), [])
        self.assertEqual(names('u'), ['u', 'u_chunks', 'u_config', 'u_content', 'u_meta', 'u_segs'])
        db.execute('CREATE VIRTUAL TABLE t USING sift(body)')
        db.execute('DROP TABLE u')
        db.execute('DROP TABLE t')
        self.assertEqual(db.execute("SELECT count(*) FROM sqlite_master").fetchone()[0], 0)

    def test_version(self):
        db = connect(self.path)
        self.assertRegex(db.execute('SELECT sift_version()').fetchone()[0],
                         r'^sift-sqlite %s \(engine format \d+\.\d+, storage format 2\)$' % re.escape(VERSION))

    def test_format_mismatch_is_refused(self):
        db = connect(self.path)
        db.execute('CREATE VIRTUAL TABLE t USING sift(body)')
        db.close()
        raw = sqlite3.connect(self.path)
        raw.execute("UPDATE t_config SET v = 99 WHERE k = 'format'")
        raw.commit()
        raw.close()
        db = connect(self.path)
        with self.assertRaises(sqlite3.Error):
            db.execute('SELECT * FROM t').fetchall()


@unittest.skipUnless(shutil.which('sqlite3'), 'no sqlite3 shell')
class Nesting(TmpDb):
    def test_a_thread_with_a_small_stack_survives_any_query(self):
        code = """if True:
            import sqlite3, sys, threading
            def searches():
                db = sqlite3.connect(':memory:')
                db.enable_load_extension(True)
                db.load_extension(sys.argv[1])
                db.execute('CREATE VIRTUAL TABLE t USING sift(body, stemmer=none)')
                db.execute("INSERT INTO t(rowid, body) VALUES (1, 'a b')")
                for depth in (32, 33, 1024):
                    for start in ('(a OR b NOT ', '(a OR ', '('):
                        query = start * depth + 'a' + ')' * depth
                        for sql in ('SELECT count(*) FROM t WHERE t MATCH ?', 'SELECT rowid FROM t WHERE t MATCH ? ORDER BY rank', "SELECT sift_count('t', ?)"):
                            try:
                                db.execute(sql, (query,)).fetchall()
                                print(depth, 'runs')
                            except sqlite3.Error as e:
                                print(depth, 'nesting deeper than 32' in str(e))
            threading.stack_size(512 * 1024)
            thread = threading.Thread(target=searches)
            thread.start()
            thread.join()
        """
        r = subprocess.run([sys.executable, '-I', '-c', code, EXT], capture_output=True, text=True)
        self.assertEqual((r.returncode, r.stderr), (0, ''))
        self.assertEqual(r.stdout.split('\n')[:-1], ['32 runs'] * 9 + ['33 True'] * 9 + ['1024 True'] * 9)


class Loading(TmpDb):
    def test_shell_load(self):
        r = subprocess.run(['sqlite3', ':memory:', f'.load {EXT}', 'SELECT sift_version();'], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn('sift-sqlite', r.stdout)
        r = subprocess.run(['sqlite3', self.path, f'.load {EXT}',
                            "CREATE VIRTUAL TABLE t USING sift(body);", "INSERT INTO t(rowid, body) VALUES (1, 'hello world');",
                            "SELECT rowid FROM t WHERE t MATCH 'hello';"], capture_output=True, text=True)
        self.assertEqual(r.stdout.strip(), '1', r.stderr)

    def test_load_twice_and_default_entry(self):
        db = connect(self.path)
        db.load_extension(EXT)
        db.load_extension(EXT, entrypoint='sqlite3_extension_init')
        self.assertTrue(db.execute('SELECT sift_version()').fetchone()[0])

    def test_isolated_python(self):
        code = ("import sqlite3,sys;d=sqlite3.connect(':memory:');d.enable_load_extension(True);d.load_extension(sys.argv[1]);"
                "print(d.execute('SELECT sift_isa()').fetchone()[0])")
        r = subprocess.run([sys.executable, '-I', '-c', code, EXT], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == '__main__':
    unittest.main()
