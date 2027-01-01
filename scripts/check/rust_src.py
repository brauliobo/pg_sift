"""Reads Rust source for lints: tokens, bracket pairs and functions with their parameters. No policy in it.

  f = File(path, text)   f.s (token texts), f.match (bracket pairs by token), f.fns
  Fn                     name, idx, params [(name, type start, type end)] and body (open, close) in tokens, macro
"""
import array, re, sys

LEX = re.compile(r"""(?P<ws>\s+|//[^\n]*)|(?P<bc>/\*)|(?P<raw>b?c?r(?P<h>\#*)")|(?P<str>[bc]?"(?:\\.|[^"\\])*")|(?P<chr>b?'(?:\\(?:x..|u\{[^}]*\}|.)|[^\\'])')|(?P<life>'[A-Za-z_]\w*)"""
                 r"""|(?P<id>(?:r\#)?[A-Za-z_]\w*)|(?P<num>\d[\w]*(?:\.\d[\w]*)?)|(?P<p>.)""", re.S)
OPEN, CLOSE = "([{", ")]}"
BRACKETS = frozenset(OPEN + CLOSE)
KEYWORDS = {"if", "match", "while", "return", "in", "for", "loop", "else", "break", "move", "let", "mut", "ref", "as", "where", "unsafe", "dyn", "impl"}


KINDS = ("id", "num", "str", "chr", "life", "p")
CODE = {k: i for i, k in enumerate(KINDS)}


class Tokens:
    """The tokens of a file as (kind, text, start, end), made when they are read: only flat arrays stay in memory."""
    __slots__ = ("kinds", "s", "starts", "ends")

    def __init__(self, text): self.kinds, self.s, self.starts, self.ends = lex(text)

    def __len__(self): return len(self.s)

    def __getitem__(self, i):
        if isinstance(i, slice): return [self[k] for k in range(*i.indices(len(self.s)))]
        return KINDS[self.kinds[i]], self.s[i], self.starts[i], self.ends[i]


class Pairs:
    """Bracket pairs: the partner of a token. Reads like a dict."""
    __slots__ = ("a",)

    def __init__(self, n): self.a = array.array("i", [-1]) * n

    def __getitem__(self, i):
        if self.a[i] < 0: raise KeyError(i)
        return self.a[i]

    def __contains__(self, i): return 0 <= i < len(self.a) and self.a[i] >= 0

    def get(self, i, default=None): return self.a[i] if i in self else default


def lex(text):
    kinds, texts, starts, ends = bytearray(), [], array.array("I"), array.array("I")
    i, n, intern = 0, len(text), sys.intern
    while i < n:
        m = LEX.match(text, i)
        kind, j = m.lastgroup, m.end()
        if kind == "h" or m["raw"]:
            j = text.index('"' + m["h"], j) + 1 + len(m["h"]); kind = "str"
        elif kind == "bc":
            depth = 1
            while depth:
                a, b = text.find("/*", j), text.find("*/", j)
                if a != -1 and a < b: depth += 1; j = a + 2
                else: depth -= 1; j = b + 2
            kind = "ws"
        if kind != "ws": kinds.append(CODE[kind]); texts.append(intern(text[i:j])); starts.append(i); ends.append(j)
        i = j
    return kinds, texts, starts, ends


class Fn:
    __slots__ = "file idx name params body macro".split()


class File:
    def __init__(self, path, text):
        self.path, self.text, self.t = path, text, Tokens(text)
        self.s = self.t.s
        self.match = Pairs(len(self.s))
        stack, pair = [], self.match.a
        for i, x in enumerate(self.s):
            if x in BRACKETS:
                if x in OPEN: stack.append(i)
                elif stack: j = stack.pop(); pair[i] = j; pair[j] = i
        self.fns = self.find_fns()

    def macro_ranges(self):
        """Token ranges inside a macro invocation or definition."""
        s, out = self.s, []
        for i, x in enumerate(s):
            if x == "!" and i and self.t[i - 1][0] == "id" and s[i - 1] not in KEYWORDS:
                j = i + 1 + (i + 1 < len(s) and self.t[i + 1][0] == "id")
                if j < len(s) and s[j] in OPEN and j in self.match: out.append((j, self.match[j]))
        return out

    def split(self, a, b):
        """Comma separated pieces of the token range [a, b), at depth 0, angle brackets counted."""
        out, i, start, angle = [], a, a, 0
        while i < b:
            x = self.s[i]
            if x in OPEN and i in self.match: i = self.match[i]
            elif x == "<" and self.s[i - 1] in ("::", ":", "Option", "Result", "Vec") or x == "<" and self.t[i - 1][0] == "id" and self.s[i - 1][:1].isupper(): angle += 1
            elif x == ">" and self.s[i - 1] not in "-=" and angle: angle -= 1
            elif x == "," and angle == 0:
                out.append((start, i)); start = i + 1
            i += 1
        if start < b: out.append((start, b))
        return out

    def find_fns(self):
        out, s, macros = [], self.s, self.macro_ranges()
        for i, x in enumerate(s):
            if x != "fn" or i + 1 >= len(s) or self.t[i + 1][0] != "id": continue
            f = Fn(); f.file, f.name = self, s[i + 1]
            j, angle = i + 2, 0
            while j < len(s) and not (s[j] == "(" and angle == 0):
                if s[j] == "<": angle += 1
                elif s[j] == ">" and s[j - 1] != "-": angle -= 1
                j += 1
            close = self.match.get(j)
            if close is None: continue
            f.params = []
            for a, b in self.split(j + 1, close):
                while s[a] == "#" and s[a + 1] == "[": a = self.match[a + 1] + 1
                colon = next((k for k in range(a, b) if s[k] == ":" and s[k + 1] != ":" and s[k - 1] != ":"), None)
                f.params.append((s[colon - 1] if colon else "self", colon + 1 if colon else a, b))
            k = close + 1
            while k < len(s) and s[k] not in "{;": k = self.match[k] + 1 if s[k] in "([" else k + 1
            if k >= len(s) or s[k] == ";": continue
            f.body = (k, self.match[k])
            f.macro = any(a < i < b for a, b in macros)
            f.idx = len(out); out.append(f)
        return out

    def line(self, i): return self.text.count("\n", 0, self.t[i][2]) + 1
