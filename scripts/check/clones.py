#!/usr/bin/env python3
"""Find near copies in the Rust and C sources: whole functions, blocks inside functions, structs, enums, constants and texts.

Short functions that are alike in shape but call other functions are of kind "shape": mostly forwarders, not copies.
Casts, pointers, null checks, paths, types and brackets are removed first, so a C-shaped function can match a clean one.

  clones.py [--rev REV] [--tsv FILE] [--md FILE]
"""

import argparse
import array
import collections
import gc
import hashlib
import multiprocessing
import os
import pathlib
import pickle
import re
import stat
import subprocess
import sys
import time
import zlib

ROOT = pathlib.Path(__file__).resolve().parents[2]
CACHE = pathlib.Path(os.environ.get("XDG_CACHE_HOME") or pathlib.Path.home() / ".cache") / "sift-clones"
TOOL = pathlib.Path(__file__).read_bytes() + sys.version.encode()
BATCHES, CACHE_DAYS = 256, 3
SOURCES = ("rust/crates", "postgres", "include", "sqlite", "mariadb", "tools")
SKIPPED = re.compile(r"(^|/)(tests?|benches|fuzz)/|_tests?\.(rs|c)$|/tests?\.rs$|^rust/crates/sift-pg-sys/bindings/")
K, MIN_TOKENS, MIN_DISTINCT, COMMON, BLOCK_LINES, GAP, SHAPE = 10, 12, 4, 60, 12, 40, 0.5001

MASK = re.compile(r'//[^\n]*|/\*.*?\*/|\b[bc]?r(#*)".*?"\1|"(?:[^"\\]|\\.)*"|\'(?:[^\'\\\n]|\\[^\n]{1,8}?)\'', re.S)
ATTR = re.compile(r"^[ \t]*#!?\[[^\n]*?(?:\]$|(?:\n[^\n]*?)*?^[ \t]*\)\]$)", re.M)
HELPERS = ("opt_slice opt_slice_mut opt_ref opt_mut opt_str copy_opt write_opt write_slice zero_slice from_raw_parts from_raw_parts_mut from_ref from_mut addr_of "
           "addr_of_mut read_unaligned as_ref as_mut likely unlikely Some Ok from into try_from try_into").split()
CLEAN = [(re.compile(pattern, re.M), text) for pattern, text in (
    (r"\bif[ (]+!?[\w.>()*-]+?(?:\.is_null\(\)| == NULL)\)* *\{\s*(?:return[^;{}]*|continue|break);\s*\}|\bif \(!\w+\)\s+return[^;{}]*;", None),
    (r"!?\b\w+(?:\.\w+)*\.is_null\(\)(?: *(?:&&|\|\|))?|\b\w+ [!=]= NULL(?: *(?:&&|\|\|))?", ""),
    (r"::<(?:[^<>()\n]|<[^<>\n]*>|\([^()\n]*\))*>", ""),
    (r"\.(?:cast|cast_mut|cast_const|as_ptr|as_mut_ptr|as_ref|as_mut|as_deref|as_deref_mut|as_slice|as_mut_slice|into|iter|iter_mut|clone|copied|cloned|unwrap_or_default|to_owned|get|borrow|borrow_mut)\(\)", ""),
    (r"\bas +(?:\*(?:mut|const) +)*(?:\w+::)*\w+(?:<[^<>\n]*>)?", ""),
    (r"\((?:const )?(?:unsigned |struct )?\w+(?: \**|\**)\)(?=[\w(&*])", ""),
    (r"\b(let(?: mut)? +\w+) *: *[^=;\n]+=", r"\1 ="),
    (r"\b(?:\w+::)+(?=\w)", ""),
    (r"\b(?:" + "|".join(HELPERS) + r")\(", "("),
    (r"\.(?:wrapping|saturating|checked|unchecked)_(?:add|offset)\(", "+("), (r"\.(?:wrapping|saturating|checked)_sub\(", "-("),
    (r"\.(?:wrapping|saturating|checked)_mul\(", "*("), (r"\.(?:add|offset|get_unchecked|get_unchecked_mut)\(", "[("),
    (r"\b(\w+)(?:\+\+|--)", r"\1 += 1"), (r"->(?=\w)", "."), (r"[*&]+(?=[\w(\"\[*&])", ""),
    (r"\b(?:unsafe|mut|let|const|static|struct|ref|move|return|inline|register|crate|super|self|extern)\b", ""),
)]
TOKEN = re.compile(r"\n|[A-Za-z_]\w*!?(?: *\()?|\d[\w.]*|\.\.=?|=>|[=!<>+\-*/%&|^]=|<<=?|>>=?|&&|\|\||\S")
WORDS = {"if": b"I", "else": b"E", "for": b"L", "while": b"L", "loop": b"L", "match": b"M", "switch": b"M", "break": b"B", "continue": b"C", "goto": b"B", "in": b"", "case": b"",
         "default": b"", "NULL": b"n", "null": b"n", "null_mut": b"n", "None": b"n", "true": b"n", "false": b"n", "sizeof": b"z", "size_of": b"z", "do": b"L"}
SYMBOLS = {"\"": b"s", "'": b"n", "==": b"q", "!=": b"Q", "<=": b"l", ">=": b"g", "+=": b"p", "-=": b"h", "*=": b"x", "/=": b"/", "%=": b"%", "&=": b"a", "|=": b"o", "^=": b"^", "<<": b"u", ">>": b"d",
           "<<=": b"u", ">>=": b"d", "&&": b"A", "||": b"O", "=>": b">", "..": b":", "..=": b":", ",": b"", ";": b"", "{": b"", "}": b"", "(": b"", ")": b"", "[": b"[", "]": b"", "?": b"", ":": b"", "#": b"", "$": b"", "@": b"", "\\": b""}
STD_NAMES = frozenset("""len min max is_some is_none is_empty map and_then unwrap_or ok_or push new default write read set add sub ptr null_mut iter zip enumerate rev skip take any all
    contains extend with_capacity to_vec eq ne cmp from_ne_bytes from_le_bytes to_le_bytes to_ne_bytes copy_from_slice fill get get_mut insert remove pop last first next memcpy memset assert
    palloc palloc0 pfree offset sizeof size_of then then_some unwrap expect map_err ok err filter find position collect sum count chunks windows split_at is_ok is_err not v p n i s x a b c d e f g h k t w""".split())
GENERIC = frozenset("decode encode default from new fmt drop next read write get set close open begin end init zero empty name as_str parse len free build".split())
AFFIX = re.compile(r"^(?:c?sift_?|rs_|pg_|r3_|f2_|f1_)+|(?:_(?:try|rs|mut|slice|safe|ref|impl|inner|raw|c|ptr|opt|sc|scalar|avx0|sse0|neon|popcnt))+$")
RUST_FN = re.compile(r"^([ \t]*)(?:pub(?:\([^)]*\))? )?(?:(?:const|async|default|unsafe|extern \") *\"? ?)*fn (\w+)((?:[^;{]|; ?[\w: +*/()]+\]|\{[^{};]*\}(?=:))*)\{\n(.*?)^\1\}", re.M | re.S)
C_FN = re.compile(r"^(?!typedef|struct|enum|union|static const|#|\s)()[\w][^;{}()=\n]*?\b(\w+)(\((?:[^;{}])*\)[^;{}()]*)\{\n(.*?)^\}", re.M | re.S)
RUST_TYPE = re.compile(r"^([ \t]*)(?:pub(?:\([^)]*\))? )?(struct|enum|union) (\w+)[^;{(]*\{\n(.*?)^\1\}", re.M | re.S)
C_TYPE = re.compile(r"^()(?:typedef )?(struct|enum|union)\b *(\w*)[^;{(]*\{\n(.*?)^\}", re.M | re.S)
RUST_CONST = re.compile(r"^[ \t]*(?:pub(?:\([^)]*\))? )?(?:const|static) (\w+): ([^=\n]+?) =\s+([^;]+);", re.M)
C_CONST = re.compile(r"^[ \t]*#[ \t]*define[ \t]+([A-Z]\w+)[ \t]+([^\n]+)$|^[ \t]+([A-Z][A-Z0-9_]+)[ \t]*=[ \t]*([^,\n]+)", re.M)

Function = collections.namedtuple("Function", "path name start end lines text at anchors grams names")
Item = collections.namedtuple("Item", "kind key path name start lines")


def blank(match):
    return "\n" * match.group().count("\n")


def mask(text, texts):
    def one(match):
        word = match.group()
        if word[0] == "/":
            return blank(match)
        if word[0] == "'":
            return "'"
        if len(word) > 22:
            texts.append((match.start(), word))
        return '"' + blank(match)
    return MASK.sub(one, text)


def plain(name):
    return AFFIX.sub("", re.sub(r"\d+", "0", name.lower()))


def normalize(body, line):
    for pattern, text in CLEAN:
        body = pattern.sub(blank if text is None else text, body)
    out, at, anchors, names, fresh, field = bytearray(), array.array("i"), array.array("i"), set(), True, False
    for word in TOKEN.findall(body):
        if word == "\n":
            line += 1
            continue
        first = word[0]
        if first.isalpha() or first == "_":
            call = word[-1] == "("
            name = word[:-1].rstrip() if call else word
            code = WORDS.get(name)
            if code is None:
                if name[-1] == "!":
                    code = b"m"
                elif call:
                    code = b"f"
                elif name.isupper() and len(name) > 1:
                    code = b"K"
                else:
                    code = b"i"
                if (code != b"i" or field) and name not in STD_NAMES:
                    names.add(plain(name))
        elif first.isdigit():
            code = b"n"
        else:
            code = SYMBOLS.get(word)
            if code is None:
                code = first.encode("latin-1", "replace")
            if word in ";{}":
                fresh = True
        field = first == "."
        if code:
            if fresh:
                anchors.append(len(out))
                fresh = False
            out += code
            at.append(line)
    return bytes(out), at, anchors, names


def code_lines(body):
    return sum(1 for text in body.split("\n") if text.strip())


def functions(path, text):
    for match in (RUST_FN if path.endswith(".rs") else C_FN).finditer(text):
        start = text.count("\n", 0, match.start()) + 1
        code, at, anchors, names = normalize(match[4], start + text.count("\n", match.start(), match.start(4)))
        lines = code_lines(match.group())
        if len(code) < (6 if lines >= 10 else MIN_TOKENS) or match[2] in ("if", "while", "for", "switch"):
            continue
        keys = array.array("L", (zlib.crc32(code[i:i + K]) if len(set(code[i:i + K])) >= MIN_DISTINCT else 0 for i in anchors if i + K <= len(code)))
        grams = frozenset(zlib.crc32(code[i:i + 5]) for i in range(len(code) - 4))
        yield Function(path, match[2], start, start + match.group().count("\n"), lines, code, at, anchors[:len(keys)], (keys, grams), frozenset(names))


def items(path, raw, text, texts):
    rust = path.endswith(".rs")
    where = lambda pos: text.count("\n", 0, pos) + 1
    for match in (RUST_TYPE if rust else C_TYPE).finditer(text):
        if match[2] == "enum":
            fields = re.findall(r"^\s*(\w+)\b(?=[^:]*$)", match[4], re.M)
        elif rust:
            fields = re.findall(r"^\s*(?:pub(?:\([^)]*\))? )?(?:r#)?(\w+):", match[4], re.M)
        else:
            fields = re.findall(r"(\w+)(?:\[[^\]]*\])*(?: *: *\d+)?[;,]", match[4])
        fields = tuple(f.lower().rstrip("_") for f in fields if not f.startswith("_") and "pad" not in f and "reserved" not in f)
        if len(fields) >= 3:
            name = match[3] or (re.match(r"\s*(\w+)", text[match.end():]) or ("", ""))[1]
            yield Item(match[2], fields, path, name, where(match.start()), code_lines(match.group()))
    for match in (RUST_CONST if rust else C_CONST).finditer(raw):
        name, value = (match[1], match[3]) if rust else (match[1] or match[3], match[2] or match[4])
        value = re.sub(r"(?<=[\da-f])_?(?:[ui](?:8|16|32|64|size)|UL*|L+)\b", "", re.sub(r"\s+|/\*.*?\*/|//.*", "", value))
        if name != "_" and value not in ("", "\\"):
            yield Item("const", (value.lower(), ), path, name, raw.count("\n", 0, match.start()) + 1, match.group().count("\n") + 1)
    for pos, word in texts:
        body = re.sub(r"%[-\d.*lz]*[a-zA-Z]|\{[^{}]*\}", "%", re.sub(r"\\?\s+", " ", word.strip('brc#"'))).strip()
        if len(body) > 20 and " " in body:
            kind = "sql" if re.match(r"(?i)\s*(select|insert|update|delete|create|alter|drop|with|copy|lock|analyze|vacuum|set)\b", body) else "text"
            yield Item(kind, (body.lower(), ), path, body[:60], raw.count("\n", 0, pos) + 1, word.count("\n") + 1)


def lex(batch):
    """The functions and items of some files, from the cache when neither the files nor this tool changed."""
    batch = [(path, raw if isinstance(raw, str) else raw.read_text(encoding="utf-8", errors="replace")) for path, raw in batch]
    digest = hashlib.sha256(TOOL)
    for path, raw in batch:
        digest.update(f"{path}\0{len(raw)}\0{raw}".encode("utf-8", "replace"))
    cached = CACHE / digest.hexdigest()
    if cached.exists():
        os.utime(cached)
        return pickle.loads(cached.read_bytes())
    result = lex_files(batch)
    tmp = CACHE / ".tmp"
    tmp.mkdir(parents=True, exist_ok=True)
    fresh = tmp / f"{cached.name}.{os.getpid()}"
    fresh.write_bytes(pickle.dumps(result, protocol=5))
    fresh.replace(cached)
    return result


def lex_files(batch):
    """Plain tuples: a pickled class belongs to the module that wrote it."""
    found, parts = [], []
    for path, raw in batch:
        texts = []
        text = ATTR.sub(blank, mask(raw, texts))
        found += map(tuple, functions(path, text))
        parts += map(tuple, items(path, raw, text, texts))
    return found, parts


def sources(rev, root=ROOT):
    if rev is None:
        listed = subprocess.run(["git", "-C", root, "ls-files", "-co", "--exclude-standard", "--", *SOURCES], capture_output=True, text=True, check=True).stdout.split("\n")
        paths = sorted({p for p in listed if p.endswith((".rs", ".c", ".h")) and not SKIPPED.search(p) and (root / p).is_file()})
        return [(p, root / p) for p in paths]
    listed = subprocess.run(["git", "-C", root, "ls-tree", "-r", rev, "--", *SOURCES], capture_output=True, text=True, check=True).stdout.splitlines()
    rows = [(line.split("\t")[1], line.split()[2]) for line in listed]
    rows = [row for row in rows if row[0].endswith((".rs", ".c", ".h")) and not SKIPPED.search(row[0])]
    out = subprocess.run(["git", "-C", root, "cat-file", "--batch"], input="\n".join(blob for _, blob in rows).encode(), capture_output=True, check=True).stdout
    files, pos = [], 0
    for path, _ in rows:
        end = out.index(b"\n", pos)
        size = int(out[pos:end].split()[2])
        files.append((path, out[end + 1:end + 1 + size].decode("utf-8", "replace")))
        pos = end + 2 + size
    return files


def batches(files):
    """By the hash of the path, so that a change moves no other file to another batch."""
    bins = collections.defaultdict(list)
    for path, raw in files:
        bins[zlib.crc32(path.encode()) % BATCHES].append((path, raw))
    return list(bins.values())


def drop_old_cache():
    cutoff = time.time() - CACHE_DAYS * 86400
    for folder in (CACHE, CACHE / ".tmp"):
        for path in folder.glob("*"):
            try:
                st = path.stat()
                if not stat.S_ISDIR(st.st_mode) and st.st_mtime < cutoff:
                    path.unlink()
            except FileNotFoundError:
                pass


def jaccard(a, b):
    shared = len(a & b)
    return shared / (len(a) + len(b) - shared) if shared else 0.0


def similarity(a, b):
    """0 when the two functions are not copies of each other."""
    small, large = sorted((len(a.text), len(b.text)))
    if large > 3 * small:
        return 0.0
    shape, shared = jaccard(a.grams[1], b.grams[1]), len(a.names & b.names)
    names = jaccard(a.names, b.names)
    if a.text == b.text and (a.names == b.names or small >= 40):
        return 1.0
    if small < MIN_TOKENS:
        return (shape + names) / 2 if names >= 0.5 and shape >= 0.7 else 0.0
    if shape >= (0.6 if small >= 80 else 0.7 if small >= 40 else 0.85) and len(set(a.text)) > (7 if small >= 40 else 3) and min(a.lines, b.lines) >= 8:
        return max(shape, (shape + names) / 2) if small >= 40 or names >= 0.2 else SHAPE
    if (shared >= 3 and names >= 0.5 or shared >= 2 and names >= 0.65) and shape >= 0.25:
        return (shape + names) / 2
    if plain(a.name) == plain(b.name) and plain(a.name) not in GENERIC and small >= 20 and (shared >= 2 and names >= 0.3 or shape >= 0.45):
        return max(shape, (shape + names) / 2)
    return 0.0


def blocks(a, b, seeds):
    """Chains of common seeds that keep their order, as (first line, last line) in a and in b."""
    seeds.sort()
    chains = []
    for i, j in seeds:
        for chain in reversed(chains[-6:]):
            di, dj = i - chain[-1][0], j - chain[-1][1]
            if 0 < di <= GAP + K and 0 < dj <= GAP + K and abs(di - dj) <= GAP // 2:
                chain.append((i, j))
                break
        else:
            chains.append([(i, j)])
    for chain in chains:
        (i, j), (x, y) = chain[0], chain[-1]
        x, y = x + K, y + K
        while x < len(a.text) and y < len(b.text) and a.text[x] == b.text[y]:
            x, y = x + 1, y + 1
        la, lb = a.at[x - 1] - a.at[i] + 1, b.at[y - 1] - b.at[j] + 1
        if min(la, lb) < BLOCK_LINES or len(set(a.text[i:x])) < 8:
            continue
        one, two = ({t[n:n + 5] for n in range(s, e - 4)} for t, s, e in ((a.text, i, x), (b.text, j, y)))
        shape = jaccard(one, two)
        if shape >= 0.6 and len(one) * 3 >= x - i:
            yield shape, a.at[i], a.at[x - 1], b.at[j], b.at[y - 1]


def match(bounds):
    pairs, parts = [], []
    for me in range(*bounds):
        a = FUNCTIONS[me]
        seeds, near = collections.defaultdict(list), collections.Counter()
        for key, i in zip(a.grams[0], a.anchors):
            for other, j in INDEX.get(key, ()):
                if other < me:
                    seeds[other].append((i, j))
        for name in a.names:
            near.update(NAMES.get(name, ()))
        chosen = {other for other, count in near.items() if other < me and count >= 2}
        chosen.update(other for other in TITLES.get(plain(a.name), ()) if other < me)
        chosen.update(other for other in TEXTS.get(a.text, ()) if other < me)
        chosen.update(seeds)
        for other in chosen:
            b = FUNCTIONS[other]
            score = similarity(a, b)
            if score >= 0.4:
                pairs.append((score, me, other))
            elif len(seeds.get(other, ())) >= 2 and a.lines >= BLOCK_LINES and b.lines >= BLOCK_LINES:
                parts += [(shape, me, x, y, other, u, v) for shape, x, y, u, v in blocks(a, b, seeds[other])]
    return pairs, parts


def build_index(found):
    index, names, titles, texts = (collections.defaultdict(list) for _ in range(4))
    for me, f in enumerate(found):
        titles[plain(f.name)].append(me)
        texts[f.text].append(me)
        for key, i in zip(f.grams[0], f.anchors):
            if key:
                index[key].append((me, i))
        for name in f.names:
            names[name].append(me)
    return ({k: v for k, v in index.items() if 1 < len(v) <= COMMON}, {k: v for k, v in names.items() if 1 < len(v) <= COMMON},
            {k: v for k, v in titles.items() if 1 < len(v) <= COMMON}, {k: v for k, v in texts.items() if 1 < len(v) <= 5 * COMMON})


def function_groups(found, pairs):
    """Each function joins the longest function it is a copy of."""
    near = collections.defaultdict(list)
    for score, a, b in pairs:
        near[a].append((score, b))
        near[b].append((score, a))
    leader, groups = {}, collections.defaultdict(list)
    for me in sorted(near, key=lambda i: (-found[i].lines, found[i].path, found[i].start)):
        best = max(((score, -other) for score, other in near[me] if leader.get(other) == other), default=None)
        if best is None:
            best = max(((score, -leader[other]) for score, other in near[me] if other in leader and score >= 0.8), default=None)
        leader[me] = me if best is None else -best[1]
        groups[leader[me]].append((1.0 if best is None else best[0], me))
    return [[(score, found[i].lines, found[i].path, found[i].start, found[i].name) for score, i in g] for g in groups.values() if len(g) > 1]


def block_groups(found, parts):
    """Overlapping blocks of one function are one place; places joined by a match are one group."""
    spans = collections.defaultdict(set)
    for _, a, x, y, b, u, v in parts:
        spans[a].add((x, y))
        spans[b].add((u, v))
    place, parent, best = {}, {}, {}
    for f, rows in spans.items():
        last = None
        for x, y in sorted(rows):
            if last is None or x > last[1] - (last[1] - last[0]) // 2:
                last = [x, y, f]
            last[1] = max(last[1], y)
            place[f, x, y] = last
    def root(key):
        while parent.setdefault(key, key) != key:
            key = parent[key]
        return key
    where = {id(p): p for p in place.values()}
    for shape, a, x, y, b, u, v in parts:
        one, two = id(place[a, x, y]), id(place[b, u, v])
        best[one], best[two] = max(shape, best.get(one, 0)), max(shape, best.get(two, 0))
        parent[root(one)] = root(two)
    groups = collections.defaultdict(list)
    for key, (x, y, f) in where.items():
        groups[root(key)].append((best[key], y - x + 1, found[f].path, x, found[f].name))
    return [g for g in groups.values() if len(g) > 1]


def words_of(name):
    return frozenset(w for w in re.findall(r"[A-Z]?[a-z]+|[A-Z]+(?![a-z])|\d+", name) for w in [w.lower()] if w not in ("sift", "c", "k", "max", "min"))


def item_groups(parts):
    keyed = collections.defaultdict(list)
    for item in parts:
        keyed[item.kind if item.kind != "union" else "struct", item.key].append(item)
    for (kind, _), rows in keyed.items():
        if kind != "const":
            yield kind, rows
            continue
        rows.sort(key=lambda r: (r.name, r.path))
        words, sharing, taken = [words_of(r.name) for r in rows], collections.defaultdict(list), set()
        for i, row in enumerate(rows):
            for word in words[i] | {row.name}:
                sharing[word].append(i)
        for i, head in enumerate(rows):
            if i in taken:
                continue
            near = {j for word in words[i] | {head.name} for j in sharing[word] if j not in taken}
            same = sorted(j for j in near if rows[j].name == head.name or len(words[i]) > 1 and jaccard(words[i], words[j]) >= 0.6)
            taken.update(same)
            yield kind, [rows[j] for j in same]


def saved(group):
    return round(sum(score * lines for score, lines, *_ in group) - max(score * lines for score, lines, *_ in group))


def find(rev=None, root=ROOT, note=lambda text: None):
    global FUNCTIONS, INDEX, NAMES, TITLES, TEXTS
    jobs = min(8, os.cpu_count() or 1)
    gc.disable()
    drop_old_cache()
    fork = multiprocessing.get_context("fork")
    files = sources(rev, root)
    with fork.Pool(jobs) as pool:
        results = pool.map(lex, batches(files), 1)
    FUNCTIONS = sorted((Function(*f) for r in results for f in r[0]), key=lambda f: (f.path, f.start))
    parts = sorted((Item(*i) for r in results for i in r[1]), key=lambda i: (i.path, i.start, i.name))
    note(f"{len(FUNCTIONS)} functions, {len(parts)} other items")
    INDEX, NAMES, TITLES, TEXTS = build_index(FUNCTIONS)
    note("index built")
    step = 500
    with fork.Pool(jobs) as pool:
        results = pool.map(match, [(i, min(i + step, len(FUNCTIONS))) for i in range(0, len(FUNCTIONS), step)], 1)
    note("pairs matched")
    pairs = [p for r in results for p in r[0]]
    groups = [("fn", g) for g in function_groups(FUNCTIONS, [p for p in pairs if p[0] != SHAPE])]
    groups += [("shape", g) for g in function_groups(FUNCTIONS, [p for p in pairs if p[0] == SHAPE])]
    groups += [("block", g) for g in block_groups(FUNCTIONS, [p for r in results for p in r[1]])]
    groups += [(kind, [(1.0, i.lines, i.path, i.start, i.name) for i in rows]) for kind, rows in item_groups(parts) if len(rows) > 1]
    gc.enable()
    groups = [(kind, sorted(g, key=lambda place: (-place[0] * place[1], place[2:]))) for kind, g in groups]
    return sorted(groups, key=lambda g: (-saved(g[1]), g[1][0][2:]))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--rev")
    parser.add_argument("--tsv", type=pathlib.Path)
    parser.add_argument("--md", type=pathlib.Path)
    args, begin = parser.parse_args(), time.monotonic()
    groups = find(args.rev, note=lambda text: print(f"{time.monotonic() - begin:5.1f} s  {text}", file=sys.stderr))
    count, rows = collections.Counter(), []
    lines = collections.Counter()
    for kind, group in groups:
        count[kind] += 1
        lines[kind] += saved(group)
        rows.append((f"{kind}-{count[kind]}", kind, group))
    for kind in count:
        print(f"{kind}: {count[kind]:,} groups, {lines[kind]:,} lines to save")
    if args.tsv:
        args.tsv.write_text("group\tsimilarity\tlines\tpath\tline\tfunction\n" + "".join(
            f"{name}\t{score:.2f}\t{n}\t{path}\t{line}\t{title}\n" for name, _, group in rows for score, n, path, line, title in group), encoding="utf-8")
    if args.md:
        total = "".join(f"| {kind} | {count[kind]:,} | {lines[kind]:,} |\n" for kind in count)
        text = f"# Clones, sorted by the lines a merge would remove\n\n| kind | groups | lines |\n|---|---|---|\n{total}"
        for kind, limit in (("fn", 250), ("block", 200), ("shape", 40), ("struct", 80), ("enum", 40), ("const", 60), ("sql", 40), ("text", 40)):
            text += f"\n## {kind}\n"
            for name, _, group in [r for r in rows if r[1] == kind][:limit]:
                text += f"\n**{name}**: {saved(group)} lines, {len(group)} places\n" + "".join(f"- `{path}:{line}` {title} ({n} lines, {score:.2f})\n" for score, n, path, line, title in group[:12])
                text += f"- and {len(group) - 12} more\n" if len(group) > 12 else ""
        args.md.write_text(text, encoding="utf-8")


if __name__ == "__main__":
    main()
