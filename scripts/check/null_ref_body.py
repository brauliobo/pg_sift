"""For rust-null-ref: what one function body passes, tests against null and makes a reference of."""
from bisect import bisect_left
import re

from rust_src import OPEN, KEYWORDS

LITERAL, SERVER, BRANCH, TESTED = range(4)
OPPOSITE = {'==': '!=', '!=': '==', '<': '>=', '<=': '>', '>': '<=', '>=': '<'}
C_KEYWORDS = {'if', 'while', 'for', 'switch', 'return', 'sizeof', 'do', 'else', 'case', 'defined', '_Generic',
              'offsetof', '__attribute__', 'typeof', 'StaticAssertDecl', 'StaticAssertStmt'}
NULL_CALLS = {'null', 'null_mut'}
BRANCHING = {'map_or', 'unwrap_or', 'map_or_else', 'unwrap_or_else'}
CASTS = {'cast', 'cast_const', 'cast_mut'}
DIVERGES = {'return', 'continue', 'break', 'goto', 'panic', 'unreachable', 'ereport', 'elog', 'pg_unreachable', 'abort'}


class Source:
    """The tokens of one file, Rust or C, with the questions both languages are asked."""

    def __init__(self, f, c):
        self.f, self.s, self.c = f, f.s, c
        self.lines = [m.start() for m in re.finditer('\n', f.text)]

    def line(self, i):
        return bisect_left(self.lines, self.f.t[i][2]) + 1

    def ident(self, i):
        return 0 <= i < len(self.s) and self.f.t[i][0] == 'id'

    def text(self, a, b):
        out = ''
        for i in range(a, min(b, a + 24)):
            word = self.f.t[i][0] in ('id', 'num')
            out += (' ' if word and out and (out[-1].isalnum() or out[-1] in '_,') else '') + self.s[i]
        return out

    def after_generics(self, j):
        depth = 0
        while j < len(self.s):
            depth += self.s[j] == '<'
            depth -= self.s[j] == '>' and self.s[j - 1] != '-'
            j += 1
            if depth == 0:
                break
        return j

    def after_type(self, k, b):
        s = self.s
        while k < b:
            if s[k] == '<':
                k = self.after_generics(k)
            elif s[k] in ('[', '(') and k in self.f.match:
                k = self.f.match[k] + 1
            elif self.ident(k) and s[k] != 'as' or s[k] in (':', '*'):
                k += 1
            else:
                break
        return k

    def cast_type(self, close):
        """`<T as Trait>` when the `>` at `close` ends one: a call through it is not followed by name."""
        s, depth, k = self.s, 0, close
        while k > 0:
            depth += (s[k] == '>' and s[k - 1] != '-') - (s[k] == '<')
            if depth == 0:
                break
            k -= 1
        return '<as>' if 'as' in s[k:close] else None

    def path(self, a, b):
        """The variable or field that [a, b) names, through casts, dereferences and wrappers; else None."""
        s, match = self.s, self.f.match
        while a < b:
            if s[a] in ('unsafe', '&', 'mut', '*'):
                a += 1
            elif s[a] in ('(', '{') and match.get(a) == b - 1:
                a, b = a + 1, b - 1
            elif self.c and s[a] == '(' and a in match and match[a] < b - 1 and self.is_c_type(a + 1, match[a]):
                a = match[a] + 1
            else:
                break
        if a >= b:
            return None
        if s[a] == '(' and a in match and match[a] < b:
            words, k = self.path(a + 1, match[a]), match[a] + 1
        elif self.ident(a):
            words, k = s[a], a + 1
        else:
            return None
        while words and k < b:
            if s[k] == '.' and s[k + 1] in CASTS:
                k += 2
                if s[k:k + 3] == [':', ':', '<']:
                    k = self.after_generics(k + 2)
                if s[k:k + 1] != ['(']:
                    return None
                k = match[k] + 1
            elif s[k] == '.' and self.ident(k + 1) and s[k + 2:k + 3] != ['(']:
                words, k = f'{words}.{s[k + 1]}', k + 2
            elif s[k] == '-' and s[k + 1] == '>' and self.ident(k + 2):
                words, k = f'{words}.{s[k + 2]}', k + 3
            elif s[k] == 'as' and s[k + 1] == '*':
                k = self.after_type(k + 1, b)
            else:
                return None
        return words if k >= b else None

    def is_c_type(self, a, b):
        words = self.s[a:b]
        return bool(words) and all(self.ident(a + n) or w == '*' for n, w in enumerate(words)) and (
            '*' in words or len(words) == 1 and words[0][:1].isupper())

    def receiver(self, dot, low):
        """The first token of the expression that ends before the `.` at `dot`."""
        s, k = self.s, dot - 1
        while k > low:
            if s[k] in ')]' and k in self.f.match:
                k = self.f.match[k]
                if self.ident(k - 1) and s[k - 1] not in KEYWORDS or s[k - 1] == '>':
                    k -= 1
                    continue
                return k
            if s[k] == '>':
                depth = 0
                while k > low:
                    depth += (s[k] == '>') - (s[k] == '<')
                    if depth == 0:
                        break
                    k -= 1
                k -= 3 if s[k - 2:k] == [':', ':'] else 1
                continue
            if s[k - 1] == '.':
                k -= 2
            elif s[k - 2:k] == [':', ':']:
                k -= 3
            elif s[k - 2:k] == ['-', '>']:
                k -= 3
            else:
                return k
        return k

    def terms(self, a, b, operator):
        """The parts of the condition [a, b) that `operator` (`&&` or `||`) joins at depth 0."""
        s, out, i, start = self.s, [], a, a
        while i < b:
            if s[i] in OPEN and i in self.f.match:
                i = self.f.match[i]
            elif s[i] == operator and s[i + 1:i + 2] == [operator]:
                out.append((start, i))
                i += 1
                start = i + 1
            i += 1
        out.append((start, b))
        return out

    def test_of(self, a, b):
        """(path, true means null) of one term that is a null test, else None."""
        s, match, negated = self.s, self.f.match, False
        if b - a > 2 and self.ident(a) and s[a + 1] == ':' and s[a + 2] != ':':
            a += 2
        while a < b:
            if s[a] == '!' and s[a + 1:a + 2] != ['=']:
                negated, a = not negated, a + 1
            elif s[a] == '(' and match.get(a) == b - 1:
                a, b = a + 1, b - 1
            elif s[a] in ('unlikely', 'likely', 'unsafe'):
                a += 1
            else:
                break
        if a >= b:
            return None
        for i in range(a, b):
            if s[i] == '.' and s[i + 1] == 'is_null' and s[i + 2] == '(':
                path = self.path(a, i)
                return path and (path, not negated)
        if s[b - 2:b] == ['(', ')'] and s[b - 3] in ('is_some', 'is_none') and s[b - 8:b - 4] and s[b - 4] == '.':
            k = b - 5
            if s[k] == ')' and match[k] - 2 >= a and s[match[k] - 1] in ('as_ref', 'as_mut'):
                path = self.path(a, match[k] - 2)
                return path and (path, (s[b - 3] == 'is_none') != negated)
        for i in range(a, b - 6):
            if s[i] != '.' or s[i + 1] not in ('as_ref', 'as_mut') or s[i + 4] != '.':
                continue
            if s[i + 5] in ('is_some_and', 'is_none_or'):
                path = self.path(a, i)
                return path and (path, (s[i + 5] == 'is_none_or') != negated)
        for i in range(a, b - 1):
            if s[i] in ('=', '!') and s[i + 1] == '=':
                sides = [(a, i), (i + 2, b)]
                for (x, y), (p, q) in (sides, sides[::-1]):
                    if self.is_null_literal(x, y):
                        path = self.path(p, q)
                        return path and (path, (s[i] == '=') != negated)
                return None
        if self.c:
            if s[a] in ('PointerIsValid', 'RelationIsValid') and match.get(a + 1) == b - 1:
                path = self.path(a + 2, b - 1)
                return path and (path, negated)
            path = self.path(a, b)
            return path and (path, negated)
        return None

    def is_null_literal(self, a, b):
        s, match = self.s, self.f.match
        if a >= b:
            return False
        if s[a] in ('unsafe', '{', '(') and (s[a] == 'unsafe' or match.get(a) == b - 1):
            return self.is_null_literal(a + 1, b if s[a] == 'unsafe' else b - 1)
        if self.c:
            while s[a] == '(' and a in match and match[a] < b - 1 and self.is_c_type(a + 1, match[a]):
                a = match[a] + 1
            return s[a:b] in (['NULL'], ['NIL'], ['InvalidSnapshot'])
        k = a
        while k < b and (self.ident(k) or s[k] == ':' or s[k] == '<'):
            if s[k] == '<':
                k = self.after_generics(k)
                continue
            if s[k] in NULL_CALLS:
                j = self.after_generics(k + 3) if s[k + 1:k + 4] == [':', ':', '<'] else k + 1
                if s[j:j + 1] == ['(']:
                    return self.only_casts(match[j] + 1, b)
            k += 1
        return s[a:a + 3] == ['0', 'as', '*']

    def only_casts(self, k, b):
        s = self.s
        while k < b:
            if s[k] == '.' and s[k + 1] in CASTS:
                k += 2
                if s[k:k + 3] == [':', ':', '<']:
                    k = self.after_generics(k + 2)
                k = self.f.match[k] + 1
            elif s[k] == 'as' and s[k + 1] == '*':
                k = self.after_type(k + 1, b)
            else:
                return False
        return True

    def null_branch(self, a, b):
        """Can [a, b) be null: a null literal among its results?"""
        s, match = self.s, self.f.match
        if a >= b:
            return False
        if self.is_null_literal(a, b):
            return True
        if self.c:
            i = a
            while i < b:
                if s[i] == '?':
                    colon = next((k for k in range(i + 1, b) if s[k] == ':'), None)
                    return bool(colon) and (self.is_null_literal(i + 1, colon) or self.null_branch(colon + 1, b))
                i = match[i] + 1 if s[i] in OPEN and i in match else i + 1
            return s[a] == '(' and match.get(a) == b - 1 and self.null_branch(a + 1, b - 1)
        if s[a] == 'unsafe':
            return self.null_branch(a + 1, b)
        if s[a] in ('{', '(') and match.get(a) == b - 1:
            parts = self.f.split(a + 1, b - 1) if s[a] == '(' else [(self.tail(a + 1, b - 1), b - 1)]
            return len(parts) == 1 and self.null_branch(*parts[0])
        if s[a] == 'if':
            k = a + 1
            while k < b and s[k] != '{':
                k = match[k] + 1 if s[k] in '([' else k + 1
            while k < b and s[k] == '{':
                if self.null_branch(k, match[k] + 1):
                    return True
                k = match[k] + 1
                if s[k:k + 1] == ['else']:
                    k += 1
                    while k < b and s[k] != '{':
                        k = match[k] + 1 if s[k] in '([' else k + 1
            return False
        if s[a] == 'match':
            k = a + 1
            while k < b and s[k] != '{':
                k = match[k] + 1 if s[k] in '([' else k + 1
            for x, y in self.f.split(k + 1, match.get(k, k)):
                arrow = next((i for i in range(x, y - 1) if s[i] == '=' and s[i + 1] == '>'), None)
                if arrow and self.null_branch(arrow + 2, y):
                    return True
            return False
        if s[a] in ('|', 'move'):
            return False
        i = a
        while i < b:
            if s[i] in OPEN and i in match:
                i = match[i] + 1
                continue
            if s[i] == '.' and s[i + 1] in BRANCHING and s[i + 2] == '(':
                first = (self.f.split(i + 3, match[i + 2]) or [(0, 0)])[0]
                given = s[first[0]:first[1]]
                if given[:2] == ['|', '|']:
                    return self.null_branch(first[0] + 2, first[1])
                return self.null_branch(*first) or bool(given and given[-1] in NULL_CALLS)
            i += 1
        return False

    def tail(self, a, b):
        """The first token of the value of the block body [a, b)."""
        s, i, start = self.s, a, a
        while i < b:
            if s[i] in OPEN and i in self.f.match:
                i = self.f.match[i]
            elif s[i] == ';':
                start = i + 1
            i += 1
        return start


class Body:
    """One function: which parameters its expressions are, and where a null test protects a use."""

    def __init__(self, src, name, params, a, b):
        self.src, self.s, self.name, self.params, self.a, self.b = src, src.s, name, params, a, b
        self.index = {p[0]: n for n, p in enumerate(params)}
        self.lets = list(self.find_lets())
        self.flags = {name: test for name, _, _, (x, y) in self.lets if (test := src.test_of(x, y)) and not src.c
                      and any(w in ('is_null', 'null', 'null_mut') for w in self.s[x:y])}
        self.implies = dict(self.find_implied())
        self.ifs = list(self.find_ifs())
        self.asserts = list(self.find_asserts())
        self.cases = list(self.arms())
        self.tested = self.find_tested()

    def test(self, a, b):
        """The null test of a term, also when it is a flag that holds one."""
        s, negated = self.s, False
        while a < b and s[a] == '!':
            negated, a = not negated, a + 1
        if b - a == 1 and s[a] in self.flags:
            path, null = self.flags[s[a]]
            return path, null != negated
        return self.src.test_of(a - negated, b)

    def find_implied(self):
        """(flag, path): `let flag = if path.is_null() { false } else ..` holds only with a pointer."""
        s, src = self.s, self.src
        for name, _, _, (x, y) in self.lets:
            if s[x:x + 1] == ['if'] and not src.c:
                k = next((i for i in range(x + 1, y) if s[i] == '{'), None)
                test = k and src.test_of(x + 1, k)
                if test and test[1] and s[k + 1:k + 3] == ['false', '}']:
                    yield name, test[0]

    def binding(self, path, at):
        """The `let` that the head of `path` means at token `at`, as the first token of its scope."""
        head = path.split('.')[0]
        return max((x[1] for x in self.lets if x[0] == head and x[1] <= at <= x[2]), default=0)

    def find_lets(self):
        """(name, scope start, scope end, initializer range) of every local that is given a value."""
        s, match, src = self.s, self.src.f.match, self.src
        for i in range(self.a, self.b):
            if src.c:
                if not (s[i] == '=' and src.ident(i - 1) and s[i + 1] != '=' and s[i - 2] in ('*', ';', '{', '}')):
                    continue
                name, k = s[i - 1], i
            else:
                if s[i] != 'let':
                    continue
                j = i + 2 if s[i + 1] == 'mut' else i + 1
                name = s[j + 2] if s[j] == 'Some' and s[j + 1] == '(' else s[j]
                k = j
                while k < self.b and s[k] not in ('=', ';'):
                    k = match[k] + 1 if s[k] in '([' and k in match else k + 1
                if k >= self.b or s[k] != '=':
                    continue
            branch, e = s[i - 1] in ('if', 'while', '&'), k + 1
            stops = ('{',) if branch else (';', ',') if src.c else (';',)
            while e < self.b and not (s[e] in stops and s[e - 1] != 'unsafe' or s[e] == 'else' and s[k - 1] == ')'):
                e = match[e] + 1 if s[e] in OPEN and e in match else e + 1
            yield name, e, match[e] if branch and e in match else self.block_end(i), (k + 1, e)

    def enclosing(self, i):
        """The opening brace of the block that holds token i."""
        s, match, k = self.s, self.src.f.match, i - 1
        while k > self.a and s[k] != '{':
            k = match[k] - 1 if s[k] in ')]}' and k in match else k - 1
        return k

    def block_end(self, i):
        return self.src.f.match.get(self.enclosing(i), self.b)

    def find_ifs(self):
        """(keyword, condition, then range, else range or None, end of the block that holds it)."""
        s, match = self.s, self.src.f.match
        for i in range(self.a, self.b):
            if s[i] not in ('if', 'while'):
                continue
            if self.src.c:
                if s[i + 1] != '(' or i + 1 not in match:
                    continue
                condition, k = (i + 2, match[i + 1]), match[i + 1] + 1
            else:
                k = i + 1
                while k < self.b and s[k] != '{' and not (s[k] == '=' and s[k + 1] == '>'):
                    k = match[k] + 1 if s[k] in '([' and k in match else k + 1
                condition = (i + 1, k)
            if s[k] == '{' and k in match:
                then = (k, match[k])
            else:
                e = k
                while e < self.b and s[e] != ';':
                    e = match[e] + 1 if s[e] in OPEN and e in match else e + 1
                then = (k, e)
            after, other = then[1] + 1, None
            if after < self.b and s[after] == 'else':
                k = after + 1
                while k < self.b and s[k] != '{' and (not self.src.c or s[k] == 'if'):
                    k = match[k] + 1 if s[k] in '([' and k in match else k + 1
                end = match.get(k)
                while end is not None and s[end + 1:end + 2] == ['else']:
                    k = end + 2
                    while k < self.b and s[k] != '{':
                        k = match[k] + 1 if s[k] in '([' and k in match else k + 1
                    end = match.get(k)
                if end is None:
                    end = after + 1
                    while end < self.b and s[end] != ';':
                        end += 1
                other = (after, end)
            yield condition, then, other, self.block_end(i)

    def find_asserts(self):
        """(path, from, to): the token range where an assertion or a `let else` has excluded null."""
        s, match, src = self.s, self.src.f.match, self.src
        for i in range(self.a, self.b):
            if s[i] in ('assert', 'Assert'):
                k = i + 2 if s[i + 1] == '!' else i + 1
                if s[k] != '(' or k not in match:
                    continue
                first = src.f.split(k + 1, match[k])[:1]
                for x, y in first:
                    for term in src.terms(x, y, '&'):
                        test = src.test_of(*term)
                        if test and not test[1]:
                            yield test[0], match[k], self.block_end(i)
            elif s[i] == 'let' and not src.c:
                stop = i
                while stop < self.b and s[stop] not in ('=', ';'):
                    stop = match[stop] + 1 if s[stop] in '([' and stop in match else stop + 1
                e = stop + 1
                while e < self.b and s[e] not in (';', 'else'):
                    e = match[e] + 1 if s[e] in OPEN and e in match else e + 1
                refutable = 'Some' in s[i + 1:i + 3] and e < self.b and s[e] == 'else' and s[i - 1] != 'if'
                x, y = stop + 1, e
                if not refutable:
                    y = next((k for k in range(x, e) if s[k] == '?' and s[k - 1] == ')'), x)
                for k in range(x, y):
                    if s[k] == '.' and s[k + 1] in ('as_ref', 'as_mut'):
                        path = src.path(src.receiver(k, x - 1), k)
                        if path:
                            yield path, e, self.block_end(i)
                    elif s[k] == 'NonNull' and s[k + 1:k + 5] == [':', ':', 'new', '(']:
                        path = src.path(k + 5, match[k + 4])
                        if path:
                            yield path, e, self.block_end(i)

    def find_tested(self):
        """Paths that this function tests against null somewhere."""
        s, src, out = self.s, self.src, set()
        for condition, *_ in self.ifs:
            for term in src.terms(*condition, '&'):
                for part in src.terms(*term, '|'):
                    test = src.test_of(*part)
                    if test:
                        out.add((test[0], self.binding(test[0], part[0]), part[0]))
        for i in range(self.a, self.b):
            if s[i] == '.' and s[i + 1] in ('is_null', 'as_ref', 'as_mut') and s[i + 2] == '(' and s[i + 3] == ')':
                start = src.receiver(i, self.a)
                path = src.path(start, i)
                if path and (s[i + 1] == 'is_null' or self.matched(start, i + 4)):
                    out.add((path, self.binding(path, start), i))
            elif s[i] in ('=', '!') and s[i + 1] == '=' and s[i - 1] not in ('=', '<', '>'):
                if src.c and s[i + 2] == 'NULL':
                    path = src.path(self.operand_start(i), i)
                    if path:
                        out.add((path, self.binding(path, i), i))
            elif src.c and s[i] == '?':
                start = self.operand_start(i)
                test = src.test_of(start, i)
                if test:
                    out.add((test[0], self.binding(test[0], start), i))
        return out

    def matched(self, start, end):
        """Is the `Option` of `p.as_ref()` in [start, end) taken apart: by `match`, `if let`, `?` or a test of it?"""
        s = self.s
        before = s[max(start - 6, 0):start]
        if before[-1:] == ['match'] or before[-1:] == ['='] and 'Some' in before and 'let' in before:
            return True
        return s[end:end + 1] == ['?'] or s[end:end + 1] == ['.'] and s[end + 1] in ('is_some', 'is_none', 'and_then')

    def operand_start(self, end):
        s, match, k = self.s, self.src.f.match, end - 1
        while k > self.a:
            if s[k] in ')]' and k in match:
                k = match[k]
                if self.src.ident(k - 1):
                    k -= 1
            if s[k - 1] == '.' or s[k - 2:k] == ['-', '>']:
                k -= 2 if s[k - 1] == '.' else 3
            elif s[k - 1] == '!':
                return k - 1
            else:
                return k
        return k

    def value(self, a, b, at, depth=0):
        """(parameter number or None, path) of the expression [a, b) read at token `at`."""
        path = self.src.path(a, b)
        if path is None:
            return None, None
        head = path.split('.')[0]
        if local := self.local_binding(head, at):
            if head != path or depth > 6:
                return None, path
            start, stop = local[3]
            if not self.src.c and self.s[start - 4:start - 1] == ['(', head, ')']:
                return None, path
            n, source = self.value(start, stop, start, depth + 1)
            return n, source if n is not None else path
        return self.index.get(path), path

    def guarded(self, paths, at):
        """Does a null test keep null away from token `at` for any of the names in `paths`?"""
        s, src, match = self.s, self.src, self.src.f.match
        for condition, then, other, block in self.ifs:
            inside = then[0] <= at <= then[1]
            otherwise = other and other[0] <= at <= other[1]
            end = other[1] if other else then[1]
            after = end < at <= block and (not other or self.reassigns(paths, then))
            if not (inside or otherwise or after):
                continue
            if inside:
                for term in src.terms(*condition, '&'):
                    test = self.test(*term)
                    if test and test[0] in paths and not test[1]:
                        return True
                    if term[1] - term[0] == 1 and self.implies.get(s[term[0]]) in paths:
                        return True
                    if test and test[0] in paths and test[1] and self.reassigns(paths, (then[0], at)):
                        return True
            else:
                leaves = after and (DIVERGES & set(s[then[0]:then[1] + 1]) or self.reassigns(paths, then))
                if otherwise or leaves:
                    for term in src.terms(*condition, '|'):
                        test = self.test(*term)
                        if test and test[0] in paths and test[1]:
                            return True
        if any(path in paths and a <= at <= b for path, a, b in self.asserts):
            return True
        k = at - 1
        while k > self.a:
            if s[k] in ')]}' and k in match:
                k = match[k] - 1
                continue
            if s[k] == ';':
                while k > self.a and s[k] not in OPEN:
                    k = match[k] - 1 if s[k] in ')]}' and k in match else k - 1
                k -= 1
                continue
            if s[k] in ('&', '|') and s[k - 1] == s[k] or s[k] == '?' and src.c:
                if self.tests_before(paths, k - (s[k] != '?'), s[k]):
                    return True
            if s[k] == '.' and s[k + 1] in ('then', 'then_some') and k > 0:
                if self.tests_before(paths, k, '&'):
                    return True
            k -= 1
        return False

    def tests_before(self, paths, end, operator):
        s, src, match, k = self.s, self.src, self.src.f.match, end - 1
        while k > self.a and s[k] not in (';', '{', ',', '(', '[') and s[k] not in ('if', 'while', 'return'):
            if s[k] == '=' and s[k - 1] not in ('=', '!') and s[k + 1] != '=':
                break
            if s[k] == '}' and s[k + 1] not in ('.', '&', '|', ')'):
                break
            k = match[k] - 1 if s[k] in ')]}' and k in match else k - 1
        for part in src.terms(k + 1, end, '|' if operator == '|' else '&'):
            test = self.test(*part)
            if test and test[0] in paths and test[1] == (operator == '|'):
                return True
        return False

    def literal(self, a, b):
        """The number, boolean or constant that [a, b) is written as."""
        s = self.s
        while b - a > 2 and s[b - 2] == 'as':
            b -= 2
        while b - a > 3 and s[b - 3:b - 1] == [':', ':']:
            a += 3
        word = b - a == 1 and s[a]
        if word and (word in ('true', 'false') or self.src.f.t[a][0] == 'num' or word.isupper() and len(word) > 2):
            return word
        return None

    def param_of(self, a, b, at):
        s = self.s
        while a < b and s[a] in ('(', '*') and (s[a] == '*' or self.src.f.match.get(a) == b - 1):
            a, b = (a + 1, b - 1) if s[a] == '(' else (a + 1, b)
        while b - a > 2 and s[b - 2] == 'as':
            b -= 2
        return self.value(a, b, at)[0] if a < b else None

    def choice(self, a, b):
        """(parameter, comparison, literals) that the term [a, b) of a condition asks of a value parameter."""
        s, equal = self.s, True
        while a < b and s[a] == '!' and s[a + 1:a + 2] != ['=']:
            equal, a = not equal, a + 1
        for i in range(a + 1, b - 1):
            if s[i] in ('=', '!') and s[i + 1] == '=':
                n, value = self.param_of(a, i, i), self.literal(i + 2, b)
                return None if n is None or value is None else (n, '==' if (s[i] == '=') == equal else '!=', (value,))
            if s[i] in ('<', '>') and s[i - 1] not in (':', '-', '=') and s[i + 1] not in ('<', '>'):
                wide = s[i + 1] == '='
                n, value = self.param_of(a, i, i), self.literal(i + 1 + wide, b)
                if n is None or value is None or not value[0].isdigit():
                    return None
                op = s[i] + ('=' if wide else '')
                return n, op if equal else OPPOSITE[op], (value,)
        n = self.param_of(a, b, a)
        return None if n is None else (n, '==', ('true' if equal else 'false',))

    def arms(self):
        """(first token, last token, need) of the arms of every `match` and `switch` on a value parameter."""
        s, src, match = self.s, self.src, self.src.f.match
        for i in range(self.a, self.b):
            if s[i] not in ('match', 'switch'):
                continue
            k = i + 1
            while k < self.b and s[k] != '{':
                k = match[k] + 1 if s[k] in '([' and k in match else k + 1
            n = self.param_of(i + 1, k, i)
            if n is None or k not in match:
                continue
            if src.c:
                marks = [j for j in range(k + 1, match[k]) if s[j] in ('case', 'default') and self.enclosing(j) == k]
                listed = tuple(s[j + 1] for j in marks if s[j] == 'case')
                pending = []
                for m, j in enumerate(marks):
                    end = marks[m + 1] if m + 1 < len(marks) else match[k]
                    pending.append(s[j + 1] if s[j] == 'case' else None)
                    if end - j <= 3 and m + 1 < len(marks):
                        continue
                    need = (n, '!=', listed) if None in pending else (n, '==', tuple(pending))
                    yield j, end, need
                    pending = []
                continue
            found, listed = [], []
            j = k + 1
            while j < match[k]:
                arrow = j
                while arrow < match[k] and not (s[arrow] == '=' and s[arrow + 1] == '>'):
                    arrow = match[arrow] + 1 if s[arrow] in OPEN and arrow in match else arrow + 1
                e = arrow + 2
                if s[e:e + 1] == ['{'] and e in match:
                    e = match[e] + 1
                else:
                    while e < match[k] and s[e] != ',':
                        e = match[e] + 1 if s[e] in OPEN and e in match else e + 1
                values = self.patterns(j, arrow)
                found.append((arrow, e, values))
                listed += values or []
                j = e + 1 if s[e:e + 1] == [','] else e
            for x, y, values in found:
                if values is None:
                    yield x, y, (n, '!=', tuple(listed))
                elif values:
                    yield x, y, (n, '==', tuple(values))

    def patterns(self, a, b):
        """The literals of a match pattern; None for `_` or a binding; [] when it cannot be read."""
        s = self.s
        if b - a == 1 and self.src.ident(a) and (s[a] == '_' or s[a].islower() and s[a] not in ('true', 'false')):
            return None
        out, start = [], a
        for i in range(a, b + 1):
            if i == b or s[i] == '|':
                if s[start + 1:start + 3] == ['.', '.'] and s[start] .isdigit() and s[i - 1].isdigit():
                    last = int(s[i - 1]) + (s[start + 3] == '=')
                    out += [str(v) for v in range(int(s[start]), min(last, int(s[start]) + 64))]
                else:
                    value = self.literal(start, i)
                    if value is None:
                        return []
                    out.append(value)
                start = i + 1
        return out

    def needs(self, at):
        """What the value parameters must be for control to reach token `at`."""
        src, out = self.src, [need for a, b, need in self.cases if a <= at <= b]
        for condition, then, other, block in self.ifs:
            if then[0] <= at <= then[1]:
                out += [c for term in src.terms(*condition, '&') if (c := self.choice(*term))]
                continue
            left = then[1] < at <= block and not other and DIVERGES & set(self.s[then[0]:then[1] + 1])
            if left or other and other[0] <= at <= other[1]:
                asked = [c for term in src.terms(*condition, '|') if (c := self.choice(*term))]
                out += [(n, OPPOSITE[op], values) for n, op, values in asked]
        return tuple(out)

    def apart(self, i, j):
        """Are the tokens i and j in two branches of which only one runs?"""
        if any(a <= i <= b and c <= j <= d or a <= j <= b and c <= i <= d
               for (a, b), (c, d) in ((then, other) for _, then, other, _ in self.ifs if other)):
            return True
        for a, b, need in self.cases:
            if a <= i <= b and not a <= j <= b:
                if any(x <= j <= y and other[0] == need[0] for x, y, other in self.cases):
                    return True
        return False

    def reassigns(self, paths, then):
        s = self.s
        return any(s[i] in paths and s[i + 1] == '=' and s[i + 2] != '=' for i in range(*then))

    def optional(self, a, b, at):
        """The `Option` parameter that [a, b) turns into a pointer, null for `None`."""
        s, match = self.s, self.src.f.match
        for i in range(a, b - 2):
            if s[i] == '.' and s[i + 1] in ('map_or', 'unwrap_or', 'map_or_else'):
                k = next((j for j in range(a, i) if s[j] == '.'), i)
                n = self.value(a, k, at)[0]
                if n is not None and len(self.params[n]) > 2 and self.params[n][2]:
                    first = self.src.f.split(i + 3, match[i + 2])[:1]
                    if first and (self.src.is_null_literal(*first[0]) or s[first[0][1] - 1] in NULL_CALLS):
                        return n
        return None

    def local_binding(self, name, at):
        here = (x for x in self.lets if x[0] == name and x[1] <= at <= x[2])
        return max(here, key=lambda v: v[1], default=None)

    def nullness(self, a, b, at):
        """(origin kind or None, parameter forwarded or None) of the argument [a, b) of the call at `at`."""
        s, src = self.s, self.src
        if not src.c:
            if s[a:b] == ['None']:
                return LITERAL, None
            if b - a > 4 and s[b - 4:b] in (['.', 'as_ref', '(', ')'], ['.', 'as_mut', '(', ')']):
                return self.nullness(a, b - 4, at)
            n = self.optional(a, b, at)
            if n is not None:
                return None, n
        if src.is_null_literal(a, b):
            return LITERAL, None
        if src.null_branch(a, b):
            return BRANCH, None
        if s[a] == '&' and s[a + 1:a + 2] != ['*']:
            return None, None
        n, path = self.value(a, b, at)
        if path is None:
            return None, None
        head = src.path(a, b)
        paths = {head, path}
        if self.guarded(paths, at):
            return None, None
        if n is None and (local := self.local_binding(head, at)):
            _, scope, _, (x, y) = local
            n = None if src.c else self.optional(x, y, x)
            if n is not None:
                return None, n
            if src.null_branch(x, y) and not self.filled(head, scope, at):
                certain = src.is_null_literal(x, y) and not self.written(head, scope, at)
                return (LITERAL if certain else BRANCH), None
        wanted = {(name, self.binding(name, at)) for name in paths if name}
        if any((name, scope) in wanted and not self.apart(i, at) for name, scope, i in self.tested):
            return TESTED, n
        return None, n

    def written(self, name, start, at):
        return any(self.s[i] == name and self.s[i + 1] == '=' and self.s[i + 2] != '=' for i in range(start, at))

    def filled(self, name, start, at):
        """Is the local written, as itself or as an out parameter, between its declaration and its use?"""
        s, match = self.s, self.src.f.match
        home = self.enclosing(start)
        for i in range(start, at):
            if s[i] != name:
                continue
            if s[i - 1] == '&' or s[i - 2:i] in (['&', 'mut'], ['raw', 'mut']) or s[i - 1] == 'mut' and s[i - 3] == '&':
                return True
            if s[i + 1] == '=' and s[i + 2] != '=' and s[i - 1] != 'let':
                block = self.enclosing(i)
                if block == home or at <= match.get(block, 0) or s[block - 1] == '|':
                    return True
        return False


def sinks(body):
    """Unguarded references to raw parameters or locals with nullable initializers."""
    src, s, match = body.src, body.s, body.src.f.match
    for i in range(body.a, body.b):
        a = b = None
        if s[i] == '&' and s[i - 1] != '&':
            k = i + 2 if s[i + 1] == 'mut' else i + 1
            if s[k] == '*' and k > 0:
                a, b = k + 1, operand_end(src, k + 1, body.b)
                end = b
            elif s[k] == '(' and s[k + 1] == '*' and k in match and s[match[k] + 1:match[k] + 2] in (['.'], ['[']):
                a, b = k + 2, match[k]
                end = match[k] + 3
            else:
                continue
        elif s[i] == '.' and s[i + 1] in ('as_ref', 'as_mut') and s[i + 2:i + 5] == ['(', ')', '.']:
            if s[i + 5] not in ('unwrap', 'expect', 'unwrap_unchecked'):
                continue
            a, b = src.receiver(i, body.a), i
            end = i + 6
        else:
            continue
        n, path = body.value(a, b, i)
        if n is not None and body.params[n][1]:
            if not body.guarded({path, src.path(a, b)}, i):
                yield n, i, f'{body.params[n][0]} > {src.text(i, end)}'
        elif n is None and path and not src.c and (local := body.local_binding(path, i)):
            _, scope, _, (x, y) = local
            if src.null_branch(x, y) and not body.filled(path, scope, i) and not body.guarded({path}, i):
                yield None, i, f'{path} = {src.text(x, y)} > {src.text(i, end)}'


def operand_end(src, a, b):
    """The end of the operand of the `*` before token a, through casts; a when it goes on to a field or method."""
    s, match = src.s, src.f.match
    k = match[a] + 1 if s[a] == '(' and a in match else a + 1
    while k < b:
        if s[k] == '.' and s[k + 1] in CASTS:
            k += 2
            if s[k:k + 3] == [':', ':', '<']:
                k = src.after_generics(k + 2)
            k = match[k] + 1 if s[k] == '(' else k
        else:
            break
    return a if s[k:k + 1] == ['.'] else k


def calls(body):
    """(name, qualifier, how, [argument ranges], token) of every call; `how` is 'fn', 'method' or 'field'."""
    src, s, match = body.src, body.s, body.src.f.match
    keywords = C_KEYWORDS if src.c else KEYWORDS
    fields = {}
    for name, _, _, (x, y) in body.lets:
        words = s[x:y]
        if words[-4:] == ['.', 'unwrap', '(', ')']:
            words = words[:-4]
        if len(words) > 2 and words[-2] == '.' and re.match(r'[A-Za-z_]\w*$', words[-1]):
            fields[name] = words[-1]
    for i in range(body.a, body.b):
        if s[i] == '(' and i in match:
            k = i - 1
            if s[k] == ')' and s[k - 3:k + 1] == ['.', 'unwrap', '(', ')'] and src.ident(k - 4):
                yield s[k - 4], None, 'field', src.f.split(i + 1, match[i]), i
            elif s[k] == ')' and k in match and match[k] + 1 < k:
                o = match[k]
                if src.ident(k - 1) and (s[k - 2] == '.' or s[k - 3:k - 1] == ['-', '>']):
                    yield s[k - 1], None, 'field', src.f.split(i + 1, match[i]), i
                elif s[o + 1] == '*' and src.ident(k - 1) and k - 1 == o + 2 and s[k - 1] in fields:
                    yield fields[s[k - 1]], None, 'field', src.f.split(i + 1, match[i]), i
            continue
        if not src.ident(i) or s[i] in keywords or s[i - 1] == 'fn':
            continue
        j = i + 1
        if s[j:j + 3] == [':', ':', '<']:
            j = src.after_generics(j + 2)
        if j >= len(s) or s[j] != '(' or j not in match:
            continue
        args = src.f.split(j + 1, match[j])
        if s[i - 1] == '.':
            yield s[i], None, 'method', args, i
        elif src.c and s[i - 2:i] == ['-', '>']:
            yield s[i], None, 'field', args, i
        elif s[i] in fields:
            yield fields[s[i]], None, 'field', args, i
        else:
            qualifier = s[i - 3] if s[i - 2:i] == [':', ':'] else None
            yield s[i], src.cast_type(i - 3) if qualifier == '>' else qualifier, 'fn', args, i
