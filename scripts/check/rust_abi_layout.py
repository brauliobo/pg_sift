"""rust-abi.py, part layout: a `#[repr(C)]` struct fixes the place of its fields, but Rust may order the fields of a struct
inside it as it likes unless that one has a layout of its own. C, or a process with another build, then reads the wrong field.
Reported is every struct of ours that lies by value, also through a wrapper such as `ShmLock<T>` or an array, in a struct with
`#[repr(C)]` and has no `repr`. A type behind a pointer or in a container of the heap does not count."""

import re
from bisect import bisect_right
from collections import defaultdict
from pathlib import Path

ITEM_RE = re.compile(r"^[ \t]*(?:pub(?:\([^)\n]*\))?[ \t]+)?(struct|union|enum)[ \t]+(\w+)", re.M)
ALIAS_RE = re.compile(r"^[ \t]*(?:pub(?:\([^)\n]*\))?[ \t]+)?type[ \t]+(\w+)", re.M)
REPR_RE = re.compile(r"#\[repr\((.*?)\)\]")
HEAP_RE = re.compile(r"\b(?:PhantomData|Box|Vec|VecDeque|HashMap|HashSet|BTreeMap|BTreeSet|Rc|Arc|Weak|NonNull)\b")
POINTER_RE = re.compile(r"^\s*(?:\*|&|(?:unsafe\s+|extern\s+)*fn\b|unsafe\b|extern\b)")


def closing(text, at):
    pairs, depth = {"{": "}", "(": ")", "<": ">"}, 0
    end = pairs[text[at]]
    for i in range(at, len(text)):
        depth += (text[i] == text[at]) - (text[i] == end and text[i - 1] != "-")
        if depth == 0:
            return i
    return len(text)


def split_commas(text):
    parts, depth, start = [], 0, 0
    for i, c in enumerate(text):
        depth += (c in "<([{") - (c in ")]}" or (c == ">" and text[i - 1] != "-"))
        if c == "," and depth == 0:
            parts.append(text[start:i])
            start = i + 1
    return parts + [text[start:]]


def held_types(ty):
    """The names of the types whose bytes lie in a field of type `ty`."""
    if POINTER_RE.match(ty):
        return
    head = re.match(r"\s*((?:\w+::)*\w+)\s*", ty)
    if not head:
        for part in re.findall(r"^\s*[\[(](.*)[\])]\s*$", ty, re.S):
            for item in split_commas(part.split(";")[0]):
                yield from held_types(item)
        return
    name = head[1].rsplit("::", 1)[-1]
    if HEAP_RE.fullmatch(name):
        return
    yield name
    if ty[head.end():head.end() + 1] == "<":
        for item in split_commas(ty[head.end() + 1:closing(ty, head.end())]):
            yield from held_types(item)


def scan(rust_dir):
    types, aliases = defaultdict(list), set()
    for path in sorted(Path(rust_dir).glob("crates/*/src/**/*.rs")):
        text = path.read_text(encoding="utf-8")
        lines = text.split("\n")
        aliases.update((path.relative_to(rust_dir).parts[1], m[1]) for m in ALIAS_RE.finditer(text))
        ends = [m.start() for m in re.finditer("\n", text)]
        for m in ITEM_RE.finditer(text):
            line = bisect_right(ends, m.start())
            above = line - 1
            while above >= 0 and re.match(r"\s*(?:#\[|//|\)\]|.*\)\]$)", lines[above]):
                above -= 1
            shape = REPR_RE.search("\n".join(lines[above + 1:line]))
            at = re.compile(r"[{(;]").search(text, m.end())
            body = text[at.start() + 1:closing(text, at.start())] if at and at[0] != ";" else ""
            body = re.sub(r"//[^\n]*|#\[[^\]\n]*\]", "", body)
            fields = [re.sub(r"^\s*(?:pub(?:\([^)]*\))?\s+)?", "", f) for f in split_commas(body)]
            if at and at[0] == "{":
                fields = [f.split(":", 1)[1] for f in fields if ":" in f]
            types[m[2]].append((str(path.relative_to(Path(rust_dir).parent)), line + 1, m[1], shape[1] if shape else "", fields, text))
    return types, aliases


def check_layout(rust_dir):
    (types, aliases), findings, seen = scan(rust_dir), [], set()
    crate = lambda file: file.split("/")[2]
    for outer, items in types.items():
        for file, _, kind, shape, fields, text in items:
            if kind == "enum" or not re.search(r"\bC\b", shape):
                continue
            for name in (n for f in fields for n in held_types(f)):
                aliased = (crate(file), name) in aliases # the name may stand for another type: only a struct of this file is sure
                near = [t for t in types.get(name, ()) if (t[0] == file if aliased else crate(t[0]) == crate(file))]
                imported = re.search(rf"^\s*(?:pub(?:\([^)]*\))? )?use [^;]*\b{name}\b", text, re.M)
                if not near and imported and not aliased and len(types.get(name, ())) == 1:
                    near = types[name]
                for at, line, inner_kind, inner_shape, _, _ in near:
                    if inner_kind == "enum" or inner_shape or (at, line) in seen:
                        continue
                    seen.add((at, line))
                    findings.append({"kind": "layout", "file": at, "line": line, "symbol": name, "rust": "fields in any order",
                                     "c": f"a fixed order, because {outer} holds it: give {name} #[repr(C)]", "header": file})
    return findings


def layout_selftest(folder):
    """Seeded structs: the rule reports `Users`, `Row` and `Far`, and none of the others."""
    for name, text in {
        "a/src/lib.rs": """
            pub struct Users { pinned: bool, users: u32 }
            struct Row(u8, u64);
            #[repr(C)]
            pub struct Good { a: u8 }
            pub struct Heap { a: u8, b: u64 }
            #[repr(C)]
            #[derive(Debug)]
            struct Shared<'a, T> { state: Lock<Users>, rows: [Row; 4], good: Good, heap: Vec<Heap>, next: *mut Heap,
                seen: &'a Heap, call: fn(Heap) -> Heap, any: T }
            struct Free { heap: Heap }
        """,
        "a/src/lock.rs": "#[repr(C)]\npub struct Lock<T> { value: UnsafeCell<T> }",
        "b/src/lib.rs": "use a::Users as _;\npub struct Far { a: u8, b: u64 }\ntype Users = u64;",
        "d/src/api.rs": "pub type Slot = *const u8;\n#[repr(C)]\nstruct Module { create: Slot }",
        "d/src/cache.rs": "struct Slot { used: bool, unit: u32 }",
        "c/src/lib.rs": "use b::Far;\n#[repr(C)]\nstruct Holds { far: Option<Far>, users: Users }",
    }.items():
        path = folder / "crates" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    found = sorted(f["symbol"] for f in check_layout(folder))
    if found != ["Far", "Row", "Users"]:
        raise SystemExit(f"rust-abi: the layout rule reports {found}")
