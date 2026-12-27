#!/usr/bin/env python3
"""What dead runs leave in tmpfs, removed only when no process can still use it (scripts/build/wt-tmpfs.sh prune runs it):

  python3 -I scripts/build/tmpfs-reap.py --builds DIR --perf DIR --shm DIR --tmp DIR [--build-ttl MIN] [--dry-run] [--verbose]
  python3 -I scripts/build/tmpfs-reap.py --selftest

  stale    (--stale DIR, scripts/build/rust.sh) a directory of DIR that records its checkout in .sift-checkout: its build output (BUILT) is removed when
           the checkout is gone and nothing changed for an hour; its cargo incremental caches alone after SIFT_INCREMENTAL_IDLE_DAYS (7) idle; directories without the record stay
  builds   a directory of DIR (one checkout's builds) whose checkout is gone or where nothing changed for --build-ttl minutes (60), that no process has as its
           working directory, names on its command line, holds open or maps (a loaded .so)
  perf     the runs of the perf gates that died and their templates unused for an hour (scripts/perf/gate.py clean_stale)
  shm      a PostgreSQL.<handle> segment of the user, unchanged for 5 minutes, that no process maps or holds open and whose handle is in no live postmaster's
           control segment (the one that starts with the magic 0x9a503d32); when a postgres process of the user cannot be read, no segment is removed;
           and an ad-hoc sift-* file or directory of the user outside the managed ones (MANAGED) idle for an hour
  tmp      what runs of the user left in DIR (/tmp) idle that long: corpus.* directories of test/corpus/run.py (15 min), ad-hoc sift-* (an hour, as in shm),
           ci<N>* artifacts (an hour) and empty tmp.* files of mktemp (an hour)
  Nothing a process uses (as for builds) is removed.
"""
import argparse
import contextlib
import io
import os
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import time
import unittest
import unittest.mock
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(HERE.parent / 'perf'))
import gate  # noqa: E402

DSM_MAGIC = struct.pack('<I', 0x9a503d32)
DSM_MIN_AGE = 300
PERF_TTL = 3600
CORPUS_TTL, STRAY_TTL = 900, 3600
BUILT = ('cargo', 'src', 'gen', '.sift-checkout')
MANAGED = {'sift-wt', 'sift-pg', 'sift-build', 'sift-ccache', 'sift-ccache-bin', 'sift-budget-fail', 'sift-perf-gate'}


class Procs:
    """The paths every readable process uses: working directory, command line, open files, mappings. blind: a postgres process of the user could not be read."""

    def __init__(self, pids=None):
        self.cwds, self.args, self.files, self.blind = set(), [], set(), False
        uid = os.getuid()
        if pids is None:
            proc = Path('/proc')
            if proc.is_dir():
                pids = [p for p in proc.iterdir() if p.name.isdigit()]
            else:
                self.blind = True
                pids = []
        self.count = len(pids)
        for p in pids:
            self.read(p, uid)

    def read(self, p, uid):
        mine = False
        try:
            mine = p.stat().st_uid == uid
            self.cwds.add(os.readlink(p / 'cwd'))
            self.args += [a.decode(errors='replace') for a in (p / 'cmdline').read_bytes().split(b'\0') if a]
            self.files.update(line.split(None, 5)[5].strip() for line in (p / 'maps').read_text(errors='replace').splitlines() if line.count(' ') >= 5 and '/' in line)
            self.files.update(os.readlink(f) for f in (p / 'fd').iterdir())
        except (FileNotFoundError, ProcessLookupError):
            pass
        except PermissionError:
            if mine and not self.dead(p) and self.postgres(p):
                self.blind = True

    @staticmethod
    def dead(p):
        try:
            p.stat()
            s = (p / 'stat').read_text(errors='replace')
        except (FileNotFoundError, ProcessLookupError):
            return True
        except OSError:
            return False
        i = s.rfind(')')
        return i != -1 and s[i + 1:].lstrip()[:1] in ('Z', 'X', 'x')

    @staticmethod
    def postgres(p):
        try:
            return (p / 'comm').read_text(errors='replace').startswith(('postgres', 'postmaster'))
        except (FileNotFoundError, ProcessLookupError):
            return False
        except OSError:
            return True

    def uses(self, d):
        d = str(d)
        under = lambda x: x == d or x.startswith(d + '/')  # noqa: E731
        return any(map(under, self.cwds)) or any(d in a for a in self.args) or any(map(under, self.files))


def recent(d, cutoff):
    """A file or directory under d changed after cutoff."""
    for root, dirs, files in os.walk(d):
        for n in [root] + [os.path.join(root, f) for f in files]:
            try:
                if os.lstat(n).st_mtime > cutoff:
                    return True
            except FileNotFoundError:
                pass
    return False


def idle(p, cutoff):
    """Nothing in p, a file or a directory and all under it, changed after cutoff."""
    return not (recent(p, cutoff) if p.is_dir() and not p.is_symlink() else os.lstat(p).st_mtime > cutoff)


def unmanaged(p, st):
    return p.name not in MANAGED


def empty_file(p, st):
    return stat.S_ISREG(st.st_mode) and st.st_size == 0


SHM_RULES = (('sift-*', STRAY_TTL, unmanaged),)
TMP_RULES = (('corpus.*', CORPUS_TTL, lambda p, st: stat.S_ISDIR(st.st_mode)), ('sift-*', STRAY_TTL, unmanaged),
             ('ci[0-9]*', STRAY_TTL, lambda p, st: True), ('tmp.*', STRAY_TTL, empty_file))


def strays(root, rules, procs, uid=None):
    """The entries of root that a rule (glob, idle seconds, test of the path and its lstat) matches, owned by uid (the user), idle that long, used by no process."""
    uid, now, found = os.getuid() if uid is None else uid, time.time(), []
    for pat, ttl, test in rules:
        for p in sorted(Path(root).glob(pat)):
            try:
                st = os.lstat(p)
                if st.st_uid == uid and test(p, st) and idle(p, now - ttl) and not procs.uses(p):
                    found.append(p)
            except FileNotFoundError:
                pass
    return found


def orphan(d, marker='.repo'):
    """The checkout the builds were made from (.repo, scripts/pgtest.sh install; .sift-checkout, scripts/build/rust.sh) is gone."""
    repo = d / marker
    return repo.is_file() and not Path(repo.read_text()).is_dir()


def stale(root, procs, ttl_min=60, idle_days=7):
    """What to remove of the build directories in root that record their checkout (.sift-checkout; others are never touched): what the build wrote there (as
    `make clean`, and nothing else kept in it) when the checkout is gone, its incremental caches when nothing changed in it for idle_days; nothing a process uses."""
    now, found = time.time(), []
    for d in sorted(p.parent for p in Path(root).glob('*/.sift-checkout')):
        if procs.uses(d):
            continue
        if orphan(d, '.sift-checkout'):
            found += [p for n in BUILT if (p := d / n).exists()] if idle(d, now - ttl_min * 60) else []
        elif idle(d, now - idle_days * 86400):
            found += sorted(d.glob('cargo/*/incremental'))
    return found


def builds(root, ttl_min, procs):
    cutoff = time.time() - ttl_min * 60
    return [d for d in sorted(Path(root).glob('*')) if d.is_dir() and (orphan(d) or not recent(d, cutoff)) and not procs.uses(d)]


def registered(controls):
    """Every aligned 32-bit value of the live control segments: more than the handles, never fewer."""
    return {v for c in controls for (v,) in struct.iter_unpack('<I', c[:len(c) // 4 * 4])}


def segments(shm, procs, min_age=DSM_MIN_AGE):
    if procs.blind:
        return []
    uid, cutoff, cands, controls = os.getuid(), time.time() - min_age, [], []
    for f in sorted(Path(shm).glob('PostgreSQL.*')):
        try:
            st = f.stat()
            if st.st_uid != uid or not f.name.split('.', 1)[1].isdigit():
                continue
            if str(f) in procs.files:
                data = f.read_bytes()
                if data[:4] == DSM_MAGIC:
                    controls.append(data)
            elif st.st_mtime < cutoff:
                cands.append(f)
        except FileNotFoundError:
            pass
    known = registered(controls)
    return [f for f in cands if int(f.name.split('.', 1)[1]) not in known]


def remove(paths, dry, why):
    for p in paths:
        print(f'reap: {"would remove" if dry else "remove"} {p} ({why})')
        if not dry:
            shutil.rmtree(p, ignore_errors=True) if p.is_dir() and not p.is_symlink() else p.unlink(missing_ok=True)


def main(argv):
    p = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    p.add_argument('--builds')
    p.add_argument('--stale')
    p.add_argument('--perf')
    p.add_argument('--shm')
    p.add_argument('--tmp')
    p.add_argument('--build-ttl', type=int, default=int(os.environ.get('SIFT_BUILD_TTL_MIN', 60)))
    p.add_argument('--dry-run', action='store_true')
    p.add_argument('--verbose', action='store_true')
    p.add_argument('--selftest', action='store_true')
    a = p.parse_args(argv)
    if a.selftest:
        return 0 if unittest.main(argv=[sys.argv[0]], exit=False, verbosity=1).result.wasSuccessful() else 1
    procs = Procs()
    if a.builds and Path(a.builds).is_dir():
        remove(builds(a.builds, a.build_ttl, procs), a.dry_run, f'checkout gone or idle {a.build_ttl} min, used by no process')
    if a.stale and Path(a.stale).is_dir():
        remove(stale(a.stale, procs, idle_days=int(os.environ.get('SIFT_INCREMENTAL_IDLE_DAYS', 7))), a.dry_run, 'checkout gone, or idle')
    if a.perf and Path(a.perf).is_dir() and not a.dry_run:
        gate.clean_stale(Path(a.perf), PERF_TTL)
    if a.shm:
        if procs.blind:
            print('reap: a postgres process cannot be read: no shared memory segment is removed')
        remove(segments(a.shm, procs), a.dry_run, 'unmapped, unregistered, 5 min old')
        remove(strays(a.shm, SHM_RULES, procs), a.dry_run, 'ad-hoc, idle, used by no process')
    if a.tmp:
        remove(strays(a.tmp, TMP_RULES, procs), a.dry_run, 'left by a run, idle, used by no process')
    if a.verbose:
        print(f'reap: {procs.count} processes read, {len(procs.files)} paths in use{", postgres unreadable" if procs.blind else ""}')
    return 0


class Selftest(unittest.TestCase):
    def setUp(self):
        self.t = Path(tempfile.mkdtemp(dir=os.environ.get('TMPDIR', '/tmp')))
        cm = contextlib.redirect_stdout(io.StringIO())
        cm.__enter__()
        self.addCleanup(cm.__exit__, None, None, None)
        self.kids = []

    def tearDown(self):
        for k in self.kids:
            k.kill()
            k.wait()
            k.stdout.close()
        shutil.rmtree(self.t)

    def procs(self, pids=None, _cls=Procs):
        return _cls([Path(f'/proc/{k.pid}') for k in self.kids] if pids is None else pids)

    def hold(self, code, *args, cwd=None):
        """A child that runs code (with argv) and prints ready: its uses are in the /proc snapshot taken after."""
        k = subprocess.Popen([sys.executable, '-I', '-c', code + '\nprint("ready", flush=True)\nimport time; time.sleep(60)', *map(str, args)],
                             cwd=cwd, stdout=subprocess.PIPE, text=True)
        self.kids.append(k)
        self.assertEqual(k.stdout.readline().strip(), 'ready')

    def make(self, path, data=b'x', age=7200):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        for q in (path, path.parent):
            os.utime(q, (time.time() - age, time.time() - age))

    def test_builds(self):
        b = self.t / 'build'
        for n in ('idle', 'cwd', 'arg', 'mapped', 'open', 'fresh', 'gone', 'gone-used'):
            self.make(b / n / 'flavor' / 'pg_sift.so', age=0 if n in ('fresh', 'gone', 'gone-used') else 7200)
            os.utime(b / n, (0, 0))
        for n in ('gone', 'gone-used'):
            (b / n / '.repo').write_text(str(self.t / 'no-checkout'))
        (b / 'fresh' / '.repo').write_text(str(self.t))
        self.hold('', cwd=b / 'gone-used')
        self.hold('', cwd=b / 'cwd' / 'flavor')
        self.hold('', b / 'arg' / 'flavor')
        self.hold('import mmap, sys; f = open(sys.argv[1], "rb"); m = mmap.mmap(f.fileno(), 0, prot=mmap.PROT_READ); f.close()', b / 'mapped' / 'flavor' / 'pg_sift.so')
        self.hold('import sys; f = open(sys.argv[1], "rb")', b / 'open' / 'flavor' / 'pg_sift.so')
        self.assertEqual([d.name for d in builds(b, 60, self.procs())], ['gone', 'idle'])
        with unittest.mock.patch(__name__ + '.Procs', self.procs):
            self.assertEqual(main(['--builds', str(b)]), 0)
        self.assertEqual(sorted(d.name for d in b.iterdir()), ['arg', 'cwd', 'fresh', 'gone-used', 'mapped', 'open'])

    def test_stale(self):
        b = self.t / 'build'
        owners = {'gone': 'no-checkout', 'gone-used': 'no-checkout', 'gone-fresh': 'no-checkout', 'idle': '.', 'live': '.', 'unmarked': None}
        for n, owner in owners.items():
            self.make(b / n / 'cargo' / 'sift-opt' / 'incremental' / 'unit', age=0 if n in ('gone-fresh', 'live') else 30 * 86400)
            if owner:
                (b / n / '.sift-checkout').write_text(str(self.t / owner))
            for d in [b / n, *(b / n).rglob('*')]:
                if n not in ('gone-fresh', 'live'):
                    os.utime(d, (0, 0))
        (b / 'gone' / 'notes.log').write_text('kept')
        os.utime(b / 'gone' / 'notes.log', (0, 0))
        os.utime(b / 'gone', (0, 0))
        self.hold('', cwd=b / 'gone-used')
        found = stale(b, self.procs())
        self.assertEqual([str(p.relative_to(b)) for p in found], ['gone/cargo', 'gone/.sift-checkout', 'idle/cargo/sift-opt/incremental'])

    def test_segments(self):
        s = self.t / 'shm'
        control = DSM_MAGIC + struct.pack('<III', 2, 64, 0) + struct.pack('<II', 4, 2) + bytes(32)
        for n, data in ((1, b'x'), (2, b'x'), (3, control), (4, b'x'), (6, b'x')):
            self.make(s / f'PostgreSQL.{n}', data)
        self.make(s / 'PostgreSQL.5', age=0)
        self.make(s / 'PostgreSQL.7', DSM_MAGIC + struct.pack('<I', 6))
        mapper = 'import mmap, sys\nm = []\nfor a in sys.argv[1:]:\n    f = open(a, "r+b"); m.append(mmap.mmap(f.fileno(), 0)); f.close()'
        self.hold(mapper, s / 'PostgreSQL.2', s / 'PostgreSQL.3')
        procs = self.procs()
        self.assertEqual([f.name for f in segments(s, procs)], ['PostgreSQL.1', 'PostgreSQL.6', 'PostgreSQL.7'])
        procs.blind = True
        self.assertEqual(segments(s, procs), [])
        with unittest.mock.patch(__name__ + '.Procs', self.procs):
            self.assertEqual(main(['--shm', str(s), '--dry-run']), 0)
            self.assertEqual(len(list(s.iterdir())), 7)
            self.assertEqual(main(['--shm', str(s)]), 0)
        self.assertEqual(sorted(f.name for f in s.iterdir()), ['PostgreSQL.2', 'PostgreSQL.3', 'PostgreSQL.4', 'PostgreSQL.5'])

    def test_tmp(self):
        t = self.t / 'tmp'
        for n, age in (('corpus.old', 1000), ('corpus.new', 600), ('corpus.used', 1000), ('corpus.deep', 1000),
                       ('sift-adhoc', 7200), ('sift-young', 1800), ('sift-used', 7200), ('ci123', 7200), ('ci9-new', 600), ('cix', 7200)):
            self.make(t / n / 'f', age=age)
        os.utime(t / 'corpus.deep' / 'f', None)
        for n in sorted(MANAGED):
            self.make(t / n / 'f')
        self.make(t / 'corpus.file', age=1000)
        self.make(t / 'ci7.log')
        self.make(t / 'sift-stray.log')
        self.make(t / 'tmp.empty', b'')
        self.make(t / 'tmp.full')
        self.make(t / 'tmp.fresh', b'', age=600)
        self.make(t / 'tmp.used', b'')
        self.make(t / 'tmp.dir' / 'x', b'')
        os.utime(t / 'tmp.dir', (0, 0))
        (t / 'tmp.link').symlink_to(t / 'tmp.full')
        os.utime(t / 'tmp.link', (0, 0), follow_symlinks=False)
        os.utime(t, (0, 0))
        self.hold('', cwd=t / 'corpus.used')
        self.hold('', t / 'sift-used')
        self.hold('import sys; f = open(sys.argv[1], "rb")', t / 'tmp.used')
        procs = self.procs()
        reaped = ['ci123', 'ci7.log', 'corpus.old', 'sift-adhoc', 'sift-stray.log', 'tmp.empty']
        self.assertEqual(sorted(p.name for p in strays(t, TMP_RULES, procs)), reaped)
        self.assertEqual(strays(t, TMP_RULES, procs, uid=os.getuid() + 1), [])
        before = sorted(p.name for p in t.iterdir())
        with unittest.mock.patch(__name__ + '.Procs', self.procs):
            self.assertEqual(main(['--tmp', str(t), '--dry-run']), 0)
            self.assertEqual(sorted(p.name for p in t.iterdir()), before)
            self.assertEqual(main(['--tmp', str(t)]), 0)
        self.assertEqual(sorted(p.name for p in t.iterdir()), sorted(set(before) - set(reaped)))
        self.assertTrue((t / 'tmp.full').is_file())

    def test_shm_strays(self):
        s = self.t / 'shm'
        for n in sorted(MANAGED) + ['sift-adhoc', 'sift-used']:
            self.make(s / n / 'f')
        self.make(s / 'sift-young' / 'f', age=1800)
        self.make(s / 'sift-file')
        self.make(s / 'other' / 'f')
        self.hold('', cwd=s / 'sift-used')
        self.assertEqual([p.name for p in strays(s, SHM_RULES, self.procs())], ['sift-adhoc', 'sift-file'])
        with unittest.mock.patch(__name__ + '.Procs', self.procs):
            self.assertEqual(main(['--shm', str(s)]), 0)
        self.assertEqual(sorted(p.name for p in s.iterdir()), sorted(MANAGED | {'other', 'sift-used', 'sift-young'}))

    def test_perf(self):
        p = self.t / 'perf'
        (p / 'tpl-old').mkdir(parents=True)
        (p / 'tpl-new').mkdir()
        os.utime(p / 'tpl-old', (0, 0))
        self.assertEqual(main(['--perf', str(p), '--dry-run']), 0)
        self.assertEqual(len(list(p.iterdir())), 2)
        self.assertEqual(main(['--perf', str(p)]), 0)
        self.assertEqual([d.name for d in p.iterdir()], ['tpl-new'])

    def test_proc_permission_races(self):
        vanished = self.t / 'vanished'
        self.assertFalse(Procs.postgres(vanished))

        non_pg = self.t / 'non_pg'
        non_pg.mkdir()
        (non_pg / 'comm').write_text('sh\n')
        (non_pg / 'stat').write_text('100 (sh) S 1 1 1\n')
        self.assertFalse(Procs.postgres(non_pg))

        pg = self.t / 'pg'
        pg.mkdir()
        (pg / 'comm').write_text('postgres\n')
        (pg / 'stat').write_text('101 (postgres) S 1 1 1\n')
        self.assertTrue(Procs.postgres(pg))

        zombies = []
        for idx, state in enumerate(('Z', 'X', 'x')):
            z = self.t / f'dead_{state}_{idx}'
            z.mkdir()
            (z / 'comm').write_text('postgres\n')
            (z / 'stat').write_text(f'{200 + idx} (pg ) worker) {state} 1 1 1\n')
            zombies.append(z)

        vanishing_maps = self.t / 'vanishing_maps'
        vanishing_maps.mkdir()
        (vanishing_maps / 'comm').write_text('postgres\n')
        (vanishing_maps / 'stat').write_text('300 (postgres) S 1 1 1\n')

        vanishing_cwd = self.t / 'vanishing_cwd'
        vanishing_cwd.mkdir()
        (vanishing_cwd / 'comm').write_text('sh\n')
        (vanishing_cwd / 'stat').write_text('301 (sh) S 1 1 1\n')

        for p in [non_pg, pg, *zombies, vanishing_maps, vanishing_cwd]:
            (p / 'cmdline').write_bytes(b'cmd\0')

        orig_read_text = Path.read_text
        orig_readlink = os.readlink

        def deny_maps(path, *args, **kwargs):
            if path == vanishing_maps / 'maps':
                shutil.rmtree(vanishing_maps)
                raise PermissionError('vanished')
            if path.name == 'maps':
                raise PermissionError('denied')
            return orig_read_text(path, *args, **kwargs)

        def allow_cwd(path, *args, **kwargs):
            p = Path(path)
            if p == vanishing_cwd / 'cwd':
                shutil.rmtree(vanishing_cwd)
                raise PermissionError('vanished')
            if p.name == 'cwd' and p.parent.parent == self.t:
                return str(self.t)
            return orig_readlink(path, *args, **kwargs)

        with unittest.mock.patch.object(Path, 'read_text', deny_maps), \
             unittest.mock.patch('os.readlink', allow_cwd):
            self.assertFalse(Procs(pids=[non_pg, *zombies, vanishing_maps, vanishing_cwd]).blind)
            self.assertTrue(Procs(pids=[pg]).blind)

        def deny_comm_and_maps(path, *args, **kwargs):
            if path.name in ('maps', 'comm'):
                raise PermissionError('denied')
            return orig_read_text(path, *args, **kwargs)

        with unittest.mock.patch.object(Path, 'read_text', deny_comm_and_maps), \
             unittest.mock.patch('os.readlink', allow_cwd):
            self.assertTrue(Procs(pids=[pg]).blind)


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
