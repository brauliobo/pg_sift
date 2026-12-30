#!/usr/bin/env python3
"""Save and restore content-addressed source mtimes for Cargo target cache reuse.

GitHub Actions `actions/checkout` gives every checked-out file a fresh mtime,
which invalidates Cargo's default mtime-based fingerprints for all 58 crates even
when `rust/target` is restored from `actions/cache`. Saving `(sha256, mtime_ns)`
alongside `rust/target` and restoring `mtime_ns` ONLY for files whose SHA-256
still matches lets Cargo skip unchanged crates while guaranteeing any modified
file keeps its fresh mtime and is recompiled.
"""
import filecmp
import hashlib
import json
import os
import sys
import tempfile

MANIFEST_NAME = ".sift-mtimes.json"


def tracked_files(root):
    files = []
    for rel in (
        "rust/Cargo.toml",
        "rust/Cargo.lock",
        "postgres/pg_sys_layout.inc",
    ):
        p = os.path.join(root, rel)
        if os.path.isfile(p):
            files.append(rel)
    crates_dir = os.path.join(root, "rust", "crates")
    if os.path.isdir(crates_dir):
        for dp, dirs, fns in os.walk(crates_dir):
            dirs.sort()
            for f in sorted(fns):
                if f.endswith(".rs") or f == "Cargo.toml":
                    files.append(os.path.relpath(os.path.join(dp, f), root))
    return sorted(set(files))


def file_sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def save_mtimes(root, target_dir):
    entries = {}
    for rel in tracked_files(root):
        p = os.path.join(root, rel)
        st = os.stat(p)
        entries[rel] = [file_sha256(p), st.st_mtime_ns]
    os.makedirs(target_dir, exist_ok=True)
    out = os.path.join(target_dir, MANIFEST_NAME)
    tmp = f"{out}.tmp.{os.getpid()}"
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump(entries, fh, separators=(",", ":"))
    os.replace(tmp, out)
    print(f"cargo-mtimes: saved {len(entries)} file mtimes to {out}")


def restore_mtimes(root, target_dir):
    manifest = os.path.join(target_dir, MANIFEST_NAME)
    if not os.path.isfile(manifest):
        print(f"cargo-mtimes: no manifest at {manifest}; skipping restore")
        return 0, 0
    with open(manifest, encoding="utf-8") as fh:
        entries = json.load(fh)
    restored = 0
    changed = 0
    for rel in tracked_files(root):
        rec = entries.get(rel)
        if not rec:
            changed += 1
            continue
        p = os.path.join(root, rel)
        if file_sha256(p) == rec[0]:
            os.utime(p, ns=(rec[1], rec[1]))
            restored += 1
        else:
            changed += 1
    print(f"cargo-mtimes: restored {restored} unchanged file mtimes ({changed} changed/new)")
    return restored, changed


def adopt_mtimes(root, donor):
    """A target directory copied from the checkout DONOR: an equal source takes the donor's mtime, any other is newer than what the donor compiled."""
    adopted = 0
    files = tracked_files(root)
    for rel in files:
        ours, theirs = os.path.join(root, rel), os.path.join(donor, rel)
        if os.path.isfile(theirs) and filecmp.cmp(ours, theirs, shallow=False):
            os.utime(ours, ns=(os.stat(theirs).st_mtime_ns,) * 2)
            adopted += 1
        else:
            os.utime(ours)
    print(f"cargo-mtimes: {adopted} sources equal those of {donor}, {len(files) - adopted} differ")


def selftest():
    sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../bench/steps"))
    import tmpfs

    with tempfile.TemporaryDirectory() as d:
        os.makedirs(os.path.join(d, "rust", "crates", "a", "src"))
        os.makedirs(os.path.join(d, "rust", "target"))
        f1 = os.path.join(d, "rust", "crates", "a", "src", "lib.rs")
        f2 = os.path.join(d, "rust", "crates", "a", "Cargo.toml")
        open(f1, "w").write("pub fn x() {}\n")
        open(f2, "w").write('[package]\nname = "a"\n')
        old_ns = 1_700_000_000_123_456_789
        os.utime(f1, ns=(old_ns, old_ns))
        os.utime(f2, ns=(old_ns, old_ns))
        tdir = os.path.join(d, "rust", "target")
        save_mtimes(d, tdir)
        new_ns = 1_750_000_000_000_000_000
        os.utime(f1, ns=(new_ns, new_ns))
        open(f2, "w").write('[package]\nname = "b"\n')
        os.utime(f2, ns=(new_ns, new_ns))
        restored, changed = restore_mtimes(d, tdir)
        assert restored == 1 and changed == 1, (restored, changed)
        assert os.stat(f1).st_mtime_ns == old_ns
        assert os.stat(f2).st_mtime_ns == new_ns
        donor = os.path.join(d, "donor")
        os.makedirs(os.path.join(donor, "rust", "crates", "a", "src"))
        g1 = os.path.join(donor, "rust", "crates", "a", "src", "lib.rs")
        open(g1, "w").write("pub fn x() {}\n")
        os.utime(g1, ns=(new_ns, new_ns))
        os.utime(f2, ns=(old_ns, old_ns))
        adopt_mtimes(d, donor)
        assert os.stat(f1).st_mtime_ns == new_ns
        assert os.stat(f2).st_mtime_ns > new_ns
    print("cargo-mtimes selftest: ok")


def main():
    if len(sys.argv) == 2 and sys.argv[1] == "--selftest":
        selftest()
        return
    if len(sys.argv) != 3 or sys.argv[1] not in ("--save", "--restore", "--adopt"):
        sys.stderr.write("usage: cargo-mtimes.py (--save DIR | --restore DIR | --adopt CHECKOUT | --selftest)\n")
        sys.exit(2)
    root = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
    if sys.argv[1] == "--save":
        save_mtimes(root, sys.argv[2])
    elif sys.argv[1] == "--adopt":
        adopt_mtimes(root, sys.argv[2])
    else:
        restore_mtimes(root, sys.argv[2])


if __name__ == "__main__":
    main()
