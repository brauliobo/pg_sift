"""Shared per-file result cache and worker/niceness helpers for scripts/check/.

Keys each file by the hash of (lint source files, lint name, repo-relative path,
file bytes) and packs entries into sharded files under
${SIFT_LINT_CACHE:-~/.cache/pg_sift/lint}/files/. Atomic rename keeps concurrent
worktrees safe; damaged shards or entries count as misses; entries older than
7 days are pruned cheaply (at most once a day). Disabled when CI is set or
SIFT_LINT_NOCACHE=1.
"""

from hashlib import blake2b
import multiprocessing
import os
from pathlib import Path
import pickle
import stat
import sys
import time
import zlib

MAGIC = b"SFC1"
VERSION = f"v1:{sys.version_info[0]}.{sys.version_info[1]}".encode()
MAX_AGE_DAYS = 7
PRUNE_INTERVAL = 86400
DEFAULT_SHARDS = 32
MAX_WORKERS = 4


def apply_nice(level=10):
    """Raise process niceness to at least `level` (never fails if unsupported)."""
    try:
        cur = os.nice(0)
        if cur < level:
            os.nice(level - cur)
    except (AttributeError, OSError):
        pass


def cache_enabled():
    """Return False under SIFT_LINT_NOCACHE=1, or under CI unless SIFT_LINT_FILE_CACHE=1."""
    if os.environ.get("SIFT_LINT_NOCACHE", "") in ("1", "true", "yes"):
        return False
    if os.environ.get("CI") and os.environ.get("SIFT_LINT_FILE_CACHE", "") not in ("1", "true", "yes"):
        return False
    return True


def cache_dir():
    base = os.environ.get("SIFT_LINT_CACHE")
    if not base:
        xdg = os.environ.get("XDG_CACHE_HOME") or str(Path.home() / ".cache")
        base = os.path.join(xdg, "pg_sift", "lint")
    return Path(base) / "files"


def tool_digest(lint_name, tool_files):
    """Hash cache format version, lint name, this module, and the lint's own sources."""
    h = blake2b(digest_size=16)
    h.update(VERSION)
    h.update(b"\0")
    h.update(lint_name.encode("utf-8"))
    seen = set()
    paths = [Path(__file__).resolve(), *(Path(p).resolve() for p in tool_files)]
    for p in paths:
        sp = str(p)
        if sp in seen:
            continue
        seen.add(sp)
        h.update(b"\0")
        h.update(p.name.encode("utf-8"))
        h.update(b"\0")
        h.update(p.read_bytes())
    return h.digest()


def _load_shard(path, cutoff_day):
    try:
        raw = path.read_bytes()
        magic, data = pickle.loads(raw)
        if magic != MAGIC or not isinstance(data, dict):
            return {}
        return {
            k: v for k, v in data.items()
            if isinstance(k, bytes) and isinstance(v, tuple) and len(v) == 2
            and isinstance(v[0], int) and v[0] >= cutoff_day
        }
    except Exception:
        return {}


def _save_shard(path, new_entries, cutoff_day):
    merged = _load_shard(path, cutoff_day)
    merged.update(new_entries)
    tmp = path.with_name(f".{path.name}.{os.getpid()}.{os.urandom(4).hex()}.tmp")
    try:
        tmp.write_bytes(pickle.dumps((MAGIC, merged), protocol=5))
        os.replace(tmp, path)
    except OSError:
        try:
            tmp.unlink()
        except OSError:
            pass


def _maybe_prune(cdir):
    marker = cdir / ".prune"
    now = time.time()
    try:
        if now - marker.stat().st_mtime < PRUNE_INTERVAL:
            return
    except OSError:
        pass
    try:
        marker.write_bytes(b"")
        os.utime(marker, (now, now))
    except OSError:
        return
    cutoff = now - MAX_AGE_DAYS * 86400
    tmp_cutoff = now - 3600
    try:
        with os.scandir(cdir) as it:
            for entry in it:
                if entry.name == ".prune":
                    continue
                try:
                    st = entry.stat(follow_symlinks=False)
                    if not stat.S_ISREG(st.st_mode):
                        continue
                    if entry.name.endswith(".tmp"):
                        if st.st_mtime < tmp_cutoff:
                            os.unlink(entry.path)
                    elif st.st_mtime < cutoff:
                        os.unlink(entry.path)
                except OSError:
                    pass
    except OSError:
        pass


def _read_bytes(item):
    if isinstance(item, bytes):
        return item
    if isinstance(item, str):
        return item.encode("utf-8", errors="surrogateescape")
    return Path(item).read_bytes()


_WORKER_FN = None


def _run_worker(rel, raw):
    return _WORKER_FN(rel, raw)


def map_files(lint_name, tool_files, items, compute_fn, *,
              use_cache=True, pool_min=64, max_workers=MAX_WORKERS, shards=DEFAULT_SHARDS):
    """Compute `compute_fn(rel_path, raw_bytes)` for each `(rel_path, source)` in `items`.

    `source` may be a `Path`, `bytes`, or `str`. Returns results in the same order
    as `items`. Uses at most `max_workers` forked workers only when there are at
    least `pool_min` cache misses; otherwise runs in-process with zero worker overhead.
    """
    n = len(items)
    if n == 0:
        return []
    enabled = use_cache and cache_enabled()
    results = [None] * n
    misses = []

    if enabled:
        cdir = cache_dir()
        try:
            cdir.mkdir(parents=True, exist_ok=True)
        except OSError:
            enabled = False

    if enabled:
        _maybe_prune(cdir)
        tdigest = tool_digest(lint_name, tool_files)
        prefix = f"{lint_name}-{tdigest[:6].hex()}"
        now = time.time()
        now_day = int(now // 86400)
        cutoff_day = now_day - MAX_AGE_DAYS
        loaded = {}
        shard_paths = {}
        touched_shards = set()
        mask = shards - 1

        for idx, (rel, src) in enumerate(items):
            raw = _read_bytes(src)
            rel_b = rel.encode("utf-8")
            sh = zlib.crc32(rel_b) & mask
            shard_data = loaded.get(sh)
            if shard_data is None:
                sp = cdir / f"{prefix}-{sh:02x}.pack"
                shard_paths[sh] = sp
                shard_data = _load_shard(sp, cutoff_day)
                loaded[sh] = shard_data
            key = blake2b(tdigest + rel_b + b"\0" + raw, digest_size=16).digest()
            rec = shard_data.get(key)
            if rec is not None:
                results[idx] = rec[1]
                touched_shards.add(sh)
            else:
                misses.append((idx, rel, raw, sh, key))
    else:
        for idx, (rel, src) in enumerate(items):
            misses.append((idx, rel, _read_bytes(src), 0, b""))

    if misses:
        workers = min(max_workers, os.cpu_count() or 1) if len(misses) >= pool_min else 1
        if workers > 1:
            global _WORKER_FN
            use_fork = True
            try:
                ctx = multiprocessing.get_context("fork")
            except ValueError:
                ctx = multiprocessing.get_context()
                use_fork = False
            chunk = max(1, min(32, len(misses) // (workers * 4) or 1))
            work = [(rel, raw) for _, rel, raw, _, _ in misses]
            if use_fork:
                _WORKER_FN = compute_fn
                try:
                    with ctx.Pool(workers) as pool:
                        computed = pool.starmap(_run_worker, work, chunksize=chunk)
                finally:
                    _WORKER_FN = None
            else:
                with ctx.Pool(workers) as pool:
                    computed = pool.starmap(compute_fn, work, chunksize=chunk)
        else:
            computed = [compute_fn(rel, raw) for _, rel, raw, _, _ in misses]

        if enabled:
            dirty = {}
            for (idx, _rel, _raw, sh, key), val in zip(misses, computed):
                results[idx] = val
                dirty.setdefault(sh, {})[key] = (now_day, val)
            for sh, new_entries in dirty.items():
                _save_shard(shard_paths[sh], new_entries, cutoff_day)
                touched_shards.discard(sh)
        else:
            for (idx, _rel, _raw, _sh, _key), val in zip(misses, computed):
                results[idx] = val

    if enabled and touched_shards:
        day_ago = now - PRUNE_INTERVAL
        for sh in touched_shards:
            sp = shard_paths[sh]
            try:
                if sp.stat().st_mtime < day_ago:
                    os.utime(sp, (now, now))
            except OSError:
                pass

    return results


def _selftest_compute(rel, raw):
    return (rel, len(raw), raw.count(b"\n"))


def selftest():
    sys.path[:0] = [str(Path(__file__).resolve().parents[2] / "bench/steps")]
    import tmpfs  # noqa: F401
    import tempfile

    with tempfile.TemporaryDirectory(prefix="lint-file-cache-selftest-") as td:
        root = Path(td)
        old_env = {k: os.environ.get(k) for k in ("SIFT_LINT_CACHE", "SIFT_LINT_NOCACHE", "SIFT_LINT_FILE_CACHE", "CI")}
        try:
            os.environ["SIFT_LINT_CACHE"] = str(root / "cache")
            os.environ.pop("SIFT_LINT_NOCACHE", None)
            os.environ.pop("SIFT_LINT_FILE_CACHE", None)
            os.environ.pop("CI", None)
            tool = root / "tool.py"
            tool.write_text("# v1\n", encoding="utf-8")
            items = [("a/b.rs", b"one\ntwo\n"), ("c/d.rs", b"three\n")]
            calls = []

            def count_fn(rel, raw):
                calls.append(rel)
                return _selftest_compute(rel, raw)

            # Cold -> populates cache
            r1 = map_files("demo", [tool], items, count_fn, pool_min=100)
            assert r1 == [("a/b.rs", 8, 2), ("c/d.rs", 6, 1)] and len(calls) == 2
            # Warm -> zero misses
            r2 = map_files("demo", [tool], items, count_fn, pool_min=100)
            assert r2 == r1 and len(calls) == 2
            # Change one file -> only 1 miss
            items2 = [("a/b.rs", b"one\ntwo\nthree\n"), ("c/d.rs", b"three\n")]
            r3 = map_files("demo", [tool], items2, count_fn, pool_min=100)
            assert r3 == [("a/b.rs", 14, 3), ("c/d.rs", 6, 1)] and calls == ["a/b.rs", "c/d.rs", "a/b.rs"]
            # Change tool source -> invalidates all
            tool.write_text("# v2\n", encoding="utf-8")
            r4 = map_files("demo", [tool], items2, count_fn, pool_min=100)
            assert r4 == r3 and len(calls) == 5
            # Corrupt shard -> counts as missing, recomputes cleanly
            packs = list((root / "cache" / "files").glob("demo-*.pack"))
            assert packs
            for p in packs:
                p.write_bytes(b"corrupt-pickle-bytes")
            r5 = map_files("demo", [tool], items2, count_fn, pool_min=100)
            assert r5 == r3 and len(calls) == 7
            # SIFT_LINT_NOCACHE=1 and CI=1 disable cache
            os.environ["SIFT_LINT_NOCACHE"] = "1"
            assert not cache_enabled()
            r6 = map_files("demo", [tool], items2, count_fn, pool_min=100)
            assert r6 == r3 and len(calls) == 9
            os.environ.pop("SIFT_LINT_NOCACHE", None)
            os.environ["CI"] = "true"
            assert not cache_enabled()
            os.environ["SIFT_LINT_FILE_CACHE"] = "1"
            assert cache_enabled()
            os.environ.pop("SIFT_LINT_FILE_CACHE", None)
            os.environ.pop("CI", None)
            # Prune removes shards older than 7 days
            stale = root / "cache" / "files" / "old-000000000000-00.pack"
            stale.write_bytes(b"old")
            old_t = time.time() - (MAX_AGE_DAYS + 1) * 86400
            os.utime(stale, (old_t, old_t))
            marker = root / "cache" / "files" / ".prune"
            os.utime(marker, (old_t, old_t))
            _maybe_prune(root / "cache" / "files")
            assert not stale.exists()
            # Pool path (uses top-level picklable function)
            many = [(f"f/{i}.rs", f"line {i}\n".encode()) for i in range(80)]
            r_pool = map_files("pool-demo", [tool], many, _selftest_compute, pool_min=16, max_workers=2)
            assert len(r_pool) == 80 and r_pool[79] == ("f/79.rs", 8, 1)
        finally:
            for k, v in old_env.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v


if __name__ == "__main__":
    if "--selftest" in sys.argv:
        selftest()
        print("lint-file-cache: selftest ok")
