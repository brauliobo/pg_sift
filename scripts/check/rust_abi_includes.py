"""The include contexts real translation units give each header under src/."""

import os, re
from collections import defaultdict
from pathlib import Path

C_INCLUDE_RE = re.compile(r'^[ \t]*#[ \t]*include[ \t]+(?:"([^"]+)"|(<[^>]+>))', re.M)

def scan_includes(src_dir):
    users = defaultdict(list)
    for path in sorted(src_dir.rglob("*.[ch]")):
        rel, before = path.relative_to(src_dir).as_posix(), []
        for quoted, angled in C_INCLUDE_RE.findall(path.read_text(encoding="utf-8", errors="ignore")):
            near = path.parent / quoted
            if quoted and near.is_file(): quoted = Path(os.path.normpath(near)).relative_to(src_dir).as_posix()
            if quoted: users[quoted].append((rel, tuple(before)))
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
