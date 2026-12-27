"""The include contexts real translation units give each header under src/."""

import os, re
from collections import defaultdict
from pathlib import Path

C_INCLUDE_RE = re.compile(r'^[ \t]*#[ \t]*include[ \t]+(?:"([^"]+)"|(<[^>]+>))', re.M)

def c_header_bases(src_dir):
    root = src_dir.parent
    return [(r, rb) for r, rb in (
        (root / "include", root / "include"),
        (root / "postgres" / "include", root / "postgres" / "include"),
        (root / "postgres", root),
        (src_dir, src_dir),
    ) if r.is_dir()]

def c_inc_args(src_dir):
    root = src_dir.parent
    return [f"-I{d}" for d in (root / "include", root / "postgres" / "include", root / "shaders", src_dir) if d.is_dir()]

EMBED_FFI_FILES = (
    "sqlite/host/core.h",
    "sqlite/host/rs.c",
    "sqlite/host/f1_live_bridge.c",
    "sqlite/init.c",
    "mariadb/host/rs_store.c",
    "mariadb/engine.c",
)


def scan_c_source_files(src_dir):
    out, seen = [], set()
    root = src_dir.parent
    for base, _ in c_header_bases(src_dir):
        for pat in ("*.h", "*.c"):
            for p in sorted(base.rglob(pat)):
                if p not in seen:
                    seen.add(p)
                    out.append((p.relative_to(root).as_posix(), p.read_text(encoding="utf-8", errors="ignore")))
    for rel in EMBED_FFI_FILES:
        p = root / rel
        if p.is_file() and p not in seen:
            seen.add(p)
            out.append((rel, p.read_text(encoding="utf-8", errors="ignore")))
    return out

def scan_includes(src_dir):
    users = defaultdict(list)
    root = src_dir.parent
    pg_inc_dir = root / "postgres" / "include"
    bases = [(d, d) for d in (root / "include", pg_inc_dir, src_dir) if d.is_dir()]
    if (root / "postgres").is_dir():
        bases.append((root / "postgres", root))
    for base, rel_base in bases:
        for path in sorted(base.rglob("*.[ch]")):
            if base == root / "postgres" and pg_inc_dir in path.parents:
                continue
            rel, before = path.relative_to(rel_base).as_posix(), []
            for quoted, angled in C_INCLUDE_RE.findall(path.read_text(encoding="utf-8", errors="ignore")):
                near = path.parent / quoted
                if quoted and near.is_file():
                    quoted = Path(os.path.relpath(near, rel_base)).as_posix()
                if quoted:
                    users[quoted].append((rel, tuple(before)))
                before.append(angled or f'"{quoted}"')
    return users

def include_contexts(hdr, users, limit=24):
    queue, seen = [(hdr, ())], {hdr}
    found = dict()
    while queue and len(found) < limit:
        target, after = queue.pop(0)
        for user, before in sorted(users.get(target, ()), key=lambda u: (u[0].endswith(".c"), len(u[1]))):
            found.setdefault(before + after)
            if user.endswith(".h") and user not in seen:
                seen.add(user); found.setdefault((f'"{user}"',)); queue.append((user, before + after))
    return [c for c in found if c][:limit]

CALLBACK = re.compile(r"^#define (\w+) \(\((.+?)\(\*\)\s*(\(.*\))\) sift_vtbl_\w+\[\d+\]\)", re.M)

def callback_prototypes(text):
    return CALLBACK.sub(r"extern \2 \1\3;", text)
