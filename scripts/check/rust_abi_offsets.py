"""Find readers that duplicate the byte layout of a Rust record."""

import re
from collections import Counter, defaultdict

FIXED = r"(?:0x[\da-fA-F_]+|\d[\d_]*(?:usize)?|(?:[A-Z]\w*_)?OFF(?:_\w+)?)"
ACCESS = re.compile(
    rf"\b(\w+(?:\.\w+)*)\s*(\.cast::<(?:u8|i8|c_char)>\(\))?\s*\.(byte_add|add|offset|byte_offset)\(\s*({FIXED})\s*\)"
    rf"|\bread_[ui](?:8|16|32|64|128)(?:_\w+)?\(\s*(\w+)\s*,\s*({FIXED})\s*\)"
    rf"|\bfrom_ne_bytes\(\s*&?(\w+)(?:\.\w+)*\[\s*({FIXED})\s*\.\.\s*\d+")
BIND = re.compile(r"\b(\w+)\s*:\s*(?:\*(?:mut|const)\s+|&(?:mut\s+)?)(?!sift_pg_sys::)(?:\w+::)*(\w+)"
                  r"|\blet\s+(?:mut\s+)?(\w+)\s*=\s*(\w+)\.cast::<u8>\(\)\s*;")
COMMENT = re.compile(r'//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*"', re.S)


def rust_reads(text, closing):
    text = COMMENT.sub(lambda m: "\n" * m[0].count("\n"), text)
    for m in re.finditer(r"\.(\w+)\.cast::<(?:\w+::)*([A-Z]\w+)>", text):
        yield 0, m[2], m[1], ""
    if not any(s in text for s in (".add(", ".byte_", ".offset(", "read_", "from_ne_bytes")):
        return
    for fn in re.finditer(r"\bfn\s+(\w+)[^;{]*\{", text):
        end = closing(text, fn.end() - 1)
        body = text[fn.start():end]
        reads = list(ACCESS.finditer(body))
        if not reads:
            continue
        types, bytes_of = {}, set()
        binds = iter(BIND.finditer(body))
        b = next(binds, None)
        for m in reads:
            while b and b.start() < m.start():
                if b[1]:
                    types[b[1]] = b[2]
                else:
                    types[b[3]] = types.get(b[4])
                    bytes_of.add(b[3])
                b = next(binds, None)
            var, off = m[1] or m[5] or m[7], m[4] or m[6] or m[8]
            ty = types.get(var)
            if "." in var:
                ty = "." + var.split(".")[-1]
            if m[3] in ("add", "offset") and not m[2] and var not in bytes_of:
                if off[0].isdigit():
                    continue
                ty = None
            yield text.count("\n", 0, fn.start() + m.start()) + 1, ty, off, fn[1]


def c_reads(text):
    text = COMMENT.sub(lambda m: "\n" * m[0].count("\n"), text)
    deref = set(re.findall(r"\b(\w+)\s*->", text))
    used = {ty for ty, var in re.findall(r"\b(\w+)\s*\*\s*(\w+)", text) if var in deref}
    used.update(re.findall(r"\(\s*(?:const\s+)?(?:struct\s+)?(\w+)\s*\*\s*\)", text))
    for m in re.finditer(r"\bstruct\s*(\w+)?\s*\{([^{}]+)\}\s*(\w+)?\s*;", text):
        name = m[3] or m[1]
        if name and (name in used or re.search(r"\b_?(?:pad|head|prefix)\w*\s*\[", m[2])):
            yield text.count("\n", 0, m.start()) + 1, name, "C mirror", set(re.findall(r"\b\w+\b", m[2]))
    for m in re.finditer(r"#\s*define\s+(\w*OFF\w*)\s+\(?\s*\d", text):
        yield text.count("\n", 0, m.start()) + 1, None, m[1], ""
    for m in re.finditer(rf"\(\s*(?:const\s+)?(?:unsigned\s+char|char|uint8_t)\s*\*\s*\)\s*\(?(\w+)\)?\s*\+\s*({FIXED})", text):
        types = re.findall(rf"\b(\w+)\s*\*\s*{m[1]}\b", text[:m.start()])
        yield text.count("\n", 0, m.start()) + 1, types[-1] if types else None, m[2], ""


def stem(name):
    return re.sub(r"^C(?=[A-Z])", "", name)


def modules(file):
    parts = file.split("/")
    for n in range(len(parts), 3, -1):
        yield "/".join(parts[:n])


def check_offsets(records, reads, checked, shifts):
    layouts = {}
    owners, aliases, bindings = defaultdict(list), defaultdict(set), defaultdict(set)
    for file, line, name, fields, padded, layout in records:
        key = stem(name)
        if (file, name) in checked or not fields:
            continue
        layouts[file, name] = layout
        owners[key].append((file, name, fields))
        words = re.findall(r"[A-Z]+(?=[A-Z][a-z]|$)|[A-Z]?[a-z0-9]+", key.removeprefix("Sift"))
        if words:
            initials = "".join(w[0] for w in words)
            for short in (key, key.removeprefix("Sift"), initials, initials[:-1] + words[-1]):
                if len(short) >= 3:
                    aliases[short.upper()].add(key)
    casts = defaultdict(set)
    for file, line, ty, off, fn in reads:
        if not line:
            if stem(ty) in owners:
                for folder in modules(file):
                    casts[folder, "." + off].add(stem(ty))
        elif ty and stem(ty) in owners and "OFF" in off:
            bindings[off.split("_OFF_")[0]].add(stem(ty))

    def shifted(key, off):
        name = owners[key][0][1]
        if name in shifts and off.isdecimal():
            prod, test = shifts[name]
            for field in sorted(prod.keys() & test.keys()):
                a, b = prod[field][0], test[field][0]
                if a != b and int(off) in (a, b):
                    return field, a, b
        return None

    def report(file, line, what, key, fn=""):
        source, name, _ = owners[key][0]
        move = shifted(key, what)
        detail = f" ({move[0]} moves between production and testing)" if move else ""
        return dict(kind="fixed_offset", file=file, line=line, symbol=f"{fn} {what}".strip(), rust=name,
                    c=f"borrow {name} through a typed accessor{detail}", header=source, layout=layouts[source, name])

    for file, line, ty, off, fn in reads:
        if not line:
            continue
        key = stem(ty) if ty else None
        if off == "C mirror":
            if (file, ty) not in checked and any(fields & fn for _, _, fields in owners.get(key, ())):
                yield report(file, line, off, key)
            continue
        candidates = bindings.get(off.split("_OFF_")[0], set())
        if ty and ty.startswith(".") and off.isdecimal():
            candidates = next((casts[d, ty] for d in modules(file) if (d, ty) in casts), set())
        if not candidates and "OFF" in off:
            parts = off.removeprefix("OFF_").removesuffix("_OFF").replace("_OFF_", "_").split("_")
            candidates = {k for k in aliases.get(parts[0], ()) if any(
                "_".join(parts[1:]).lower() in fields for _, _, fields in owners[k])}
        if key in owners:
            yield report(file, line, off, key, fn)
        elif len(candidates) == 1:
            yield report(file, line, off, next(iter(candidates)), fn)
        elif candidates:
            moves = {shifted(k, off) for k in candidates}
            if len(moves) == 1 and None not in moves:
                yield report(file, line, off, min(candidates), fn)
    for file, line, name, fields, padded, layout in records:
        if not padded or (file, name) in checked:
            continue
        base = re.sub(r"(Hdr|Header|Prefix|Mirror|View)$", "", stem(name))
        for start in re.finditer("[A-Z]", base):
            suffix = base[start.start():]
            key = "Sift" + suffix if "Sift" + suffix in owners else suffix
            if len(suffix) < 5 or suffix == stem(name):
                continue
            if any(len(other) > len(fields) and fields & other and (not start.start() or n.startswith("Sift"))
                   for _, n, other in owners.get(key, ())):
                yield report(file, line, name, key)
                break


def new_offsets(findings, baseline):
    remaining = Counter()
    if baseline and baseline.is_file():
        for row in baseline.read_text().splitlines():
            if row and not row.startswith("#"):
                count, key = row.split("\t", 1)
                remaining[key] = int(count)
    for item in findings:
        key = "\t".join(item[k] for k in ("file", "rust", "layout", "symbol"))
        if remaining[key]:
            remaining[key] -= 1
        else:
            yield item
