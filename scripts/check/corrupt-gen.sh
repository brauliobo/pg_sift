#!/usr/bin/env bash
# Quarantine queues a background worker that can drop an index's leased generations. Tests that print the generation of a damaged segment need sift.on_corruption = error there.
#
#   scripts/check/corrupt-gen.sh
#   scripts/check/corrupt-gen.sh --selftest
set -euo pipefail
cd "$(dirname "$0")/../.."
exec python3 -I - "$@" <<'PY'
from collections import defaultdict
from os import environ, fsdecode, walk
from os.path import isfile, join, relpath
import re
from subprocess import PIPE, run
import sys


TOKEN = re.compile(
    r"(?P<trivia>\s+|--[^\n]*)|(?P<comment>/\*)"
    r"""|(?P<quote>[eE]?'|"|\$(?:[A-Za-z_]\w*)?\$)"""
    r"""|(?P<meta_end>\\\\)|(?P<meta>\\[^\\\s]*)(?:[^\\'`\n]|'(?:\\.|[^\\'\n])*'|`(?:\\.|[^\\`\n])*`)* """
    r"|(?P<word>[A-Za-z_][\w$]*)|.",
    re.DOTALL | re.VERBOSE,
)
COMMENT_END = re.compile(r"/\*|\*/")
QUOTE_END = {
    "'": re.compile(r"(?:''|[^'])*'(?!')"),
    '"': re.compile(r'(?:""|[^"])*"(?!")'),
    "e'": re.compile(r"(?:''|\\.|[^'\\])*'(?!')", re.DOTALL),
}
COPY_END = re.compile(r"^\\\.(?:\n|$)", re.MULTILINE)
ESCAPE = re.compile(r"''|\\(u[0-9a-fA-F]{4}|U[0-9a-fA-F]{8}|x[0-9a-fA-F]{1,2}|[0-7]{1,3}|.)", re.DOTALL)
ESCAPE_CHAR = dict(zip("bfnrt", "\b\f\n\r\t"))
DAMAGE = re.compile(r"segment [0-9]+ is corrupted")
DIAGNOSTIC = re.compile(r"(?:ERROR|WARNING|NOTICE|INFO|DETAIL|HINT|CONTEXT|LINE \d+):")
TABLE_RULE = re.compile(r"[-+]+")
ROW_COUNT = re.compile(r"\(\d+ rows?\)")
GUC = ["sift", ".", "on_corruption"]
CONDITIONALS = (r"\if", r"\elif", r"\else", r"\endif")
CONDITIONAL_TOKEN = re.compile("|".join(map(re.escape, CONDITIONALS)))
RECONNECTS = (r"\c", r"\connect")
BUFFER_RESETS = (r"\r", r"\reset")
CONDITIONAL_ERROR = "write the test without psql conditionals so the effect of SET sift.on_corruption is statically clear"


def copy_from_stdin(tokens):
    if tokens[0] != "copy" or tokens[1:2] == ["("]:
        return False
    for at, word in enumerate(tokens[2:], 2):
        if word in ("from", "to"):
            return tokens[at:at + 2] == ["from", "stdin"]
    return False


def meta_copy_from_stdin(meta):
    words = meta.lower().replace("(", " ( ").split()
    if words[:1] != [r"\copy"] or words[1:2] == ["("]:
        return False
    at = next((at for at, word in enumerate(words) if word in ("from", "to")), None)
    return at is not None and words[at:at + 2] in (["from", "stdin"], ["from", "pstdin"])


def quote_end(sql, cursor, limit, quote):
    if quote.startswith("$"):
        close = sql.find(quote, cursor, limit)
        return close + len(quote) if close >= 0 else None
    match = QUOTE_END[quote.lower()].match(sql, cursor, limit)
    return match.end() if match else None


def statements(sql, copy_lines):
    tokens = previous = []
    cursor = line = 0
    size = limit = len(sql)
    copies = 0

    def skip_copy():
        nonlocal cursor, line, limit, copies
        line += sql.count("\n", cursor, limit)
        cursor = limit
        start = line
        for _ in range(copies):
            marker = COPY_END.search(sql, cursor)
            end = marker.end() if marker else size
            line += sql.count("\n", cursor, end) + (cursor < end == size and not sql.endswith("\n"))
            cursor = end
        copy_lines[start] = line
        limit, copies = size, 0

    comment_depth = 0
    while cursor < size:
        if cursor == limit:
            skip_copy()
            continue
        token = TOKEN.match(sql, cursor, limit) if not comment_depth else None
        end = token.end() if token else cursor
        if comment_depth or token.lastgroup == "comment":
            comment_depth = comment_depth or 1
            for edge in COMMENT_END.finditer(sql, end, limit):
                comment_depth += 1 if edge[0] == "/*" else -1
                if comment_depth == 0:
                    end = edge.end()
                    break
            else:
                end = limit
        elif token.lastgroup == "quote":
            word = token[0]
            close = quote_end(sql, end, limit, word)
            prefix = ""
            if close is None and copies:
                prefix = sql[cursor:limit]
                skip_copy()
                close = quote_end(sql, cursor, limit, word)
            if close is None:
                raise ValueError("unterminated SQL quote")
            end = close
            tokens.append(prefix + sql[cursor:end])
        elif token.lastgroup in ("trivia", "meta_end"):
            pass
        elif token[0] == ";" or token.lastgroup == "meta":
            command = token["meta"] if token.lastgroup == "meta" else token[0]
            if command in CONDITIONALS or command in RECONNECTS:
                yield line, [command]
            elif command in BUFFER_RESETS:
                tokens = []
            elif command in (";", r"\g", r"\gset", r"\gx") and (tokens or command != ";" and previous):
                tokens = tokens or previous
                yield line, tokens
                if copy_from_stdin(tokens):
                    copies += 1
                previous, tokens = tokens, []
            elif meta_copy_from_stdin(token[0]):
                copies += 1
            if copies and limit == size:
                newline = sql.find("\n", end)
                limit = newline + 1 if newline >= 0 else size
        else:
            tokens.append(token[0].lower() if token.lastgroup == "word" else token[0])
        line += sql.count("\n", cursor, end)
        cursor = end
    if comment_depth:
        raise ValueError("unterminated SQL comment")
    if tokens:
        yield line - sql.endswith("\n"), tokens


def escape_char(match):
    escape = match[1]
    if escape is None:
        return "'"
    if len(escape) > 1 and escape[0] in "xuU":
        return chr(int(escape[1:], 16))
    if escape[0] in "01234567":
        return chr(int(escape, 8) & 255)
    return ESCAPE_CHAR.get(escape, escape)


def unquote(word):
    if word[:2] in ("E'", "e'"):
        return ESCAPE.sub(escape_char, word[2:-1])
    if word[0] in "'\"" and word[-1] == word[0]:
        return word[1:-1].replace(word[0] * 2, word[0])
    return word


def corruption_setting(args):
    if args and unquote(args[0]).lower() == "".join(GUC):
        return args[1:]
    if [unquote(word).lower() for word in args[:3]] == GUC:
        return args[3:]
    return None


def corruption_set(args):
    if args and args[0] in ("session", "local"):
        return args[0], corruption_setting(args[1:])
    return "session", corruption_setting(args)


class CorruptionMode:
    def __init__(self):
        self.session = False
        self.local = None
        self.savepoints = []
        self.failed = False

    def execute(self, tokens):
        command, *args = tokens
        if command in RECONNECTS:
            self.__init__()
            return None
        effective = self.session if self.local is None else self.local
        if self.failed and command not in ("commit", "end", "rollback", "abort"):
            return None
        if command == "set":
            scope, setting = corruption_set(args)
            if setting is not None:
                value = effective if setting == ["from", "current"] else unquote(setting[1]).lower() == "error"
                if scope == "session":
                    self.session, self.local = value, None
                elif self.savepoints:
                    self.local = value
        elif command in ("reset", "discard"):
            if args == ["all"] or (command == "reset" and corruption_setting(args) == []):
                self.session, self.local = False, None
        elif command == "begin" or (command == "start" and args[:1] == ["transaction"]):
            if not self.savepoints:
                self.savepoints.append((None, self.session, self.local))
        elif command == "savepoint":
            self.savepoints.append((unquote(args[0]), self.session, self.local))
        elif command in ("commit", "end", "rollback", "abort", "release"):
            if args and args[0] in ("work", "transaction"):
                args.pop(0)
            if command == "release" or args[:1] == ["to"]:
                if command != "release":
                    args.pop(0)
                if args[:1] == ["savepoint"]:
                    args.pop(0)
                name = unquote(args[0])
                at = next(i for i in reversed(range(1, len(self.savepoints))) if self.savepoints[i][0] == name)
                if command == "release":
                    del self.savepoints[at:]
                else:
                    _, self.session, self.local = self.savepoints[at]
                    del self.savepoints[at + 1:]
            else:
                if self.savepoints and (self.failed or command in ("rollback", "abort")):
                    self.session = self.savepoints[0][1]
                self.local = None
                self.savepoints = [(None, self.session, None)] if args == ["and", "chain"] else []
            self.failed = False
        else:
            return effective
        return None


def result_lines(lines, commands):
    """Read psql diagnostics and aligned query rows following an input echo."""
    at = 0
    while commands and at < len(lines):
        number, line = lines[at]
        if not line.strip() or DIAGNOSTIC.match(line):
            yield number
            at += 1
            if line.startswith("ERROR:"):
                while at < len(lines) and DIAGNOSTIC.match(lines[at][1]) and not lines[at][1].startswith("ERROR:"):
                    yield lines[at][0]
                    at += 1
                commands -= 1
        elif at + 1 < len(lines) and TABLE_RULE.fullmatch(lines[at + 1][1]):
            at += 2
            while at < len(lines) and not ROW_COUNT.fullmatch(lines[at][1]):
                yield lines[at][0]
                at += 1
            at += 1
            commands -= 1
        else:
            return


def violations(sql, outputs):
    commands = defaultdict(list)
    copy_lines = {}
    conditional = None
    sets_mode = False
    invalid = False
    for line, tokens in statements(sql, copy_lines):
        if tokens[0] in CONDITIONALS:
            if conditional is None:
                conditional = line
            continue
        if not sets_mode:
            sets_mode = any(word == "set" and corruption_set(tokens[at + 1:])[1] is not None for at, word in enumerate(tokens))
        if outputs and any(
            word in ("set_config", '"set_config"') and following == "(" for word, following in zip(tokens, tokens[1:])
        ):
            yield "sql", line + 1, "replace set_config with SET so the corruption mode is explicit in the test"
            invalid = True
        if outputs:
            commands[line].append(tokens)
    if conditional is not None and sets_mode:
        yield "sql", conditional + 1, CONDITIONAL_ERROR
        return
    if not invalid:
        for name, expected in outputs.items():
            for number, message in result_violations(sql, expected, commands, copy_lines):
                yield name, number, message


def sql_echo(sql, copy_lines):
    lines = sql.split("\n")
    at = 0
    while at < len(lines):
        at = copy_lines.get(at, at)
        if at < len(lines) and lines[at].strip():
            yield at, lines[at]
        at += 1


def result_violations(sql, expected, commands, copy_lines):
    source = sql_echo(sql, copy_lines)
    next_echo = next(source, None)
    mode = CorruptionMode()
    executed, output = [], []
    # pg_regress runs psql with -a. Keep the entire echo in order so removed or edited SQL cannot inherit an earlier assertion's mode.
    for number, line in enumerate(expected.split("\n"), 1):
        if next_echo is not None and line == next_echo[1]:
            yield from bad_results(executed, output, mode)
            executed = [mode.execute(tokens) for tokens in commands[next_echo[0]]]
            output = []
            next_echo = next(source, None)
        else:
            output.append((number, line))
    yield from bad_results(executed, output, mode)


def bad_results(executed, output, mode):
    active = [effective for effective in executed if effective is not None]
    matched = set(result_lines(output, len(active)))
    for number, line in output:
        if number in matched and line.startswith("ERROR:") and mode.savepoints:
            mode.failed = True
        if DAMAGE.search(line):
            if number not in matched:
                yield number, "use aligned psql output and keep the damage result after its echoed SQL statement"
            elif not all(active):
                yield number, "put SET sift.on_corruption = error in effect at the statement that prints the damaged segment generation"


def files(directory, suffix):
    return {join(parent, name) for parent, _, names in walk(directory) for name in names if name.endswith(suffix)}


def matching_texts(pattern, paths, *options):
    if not paths:
        return
    # Treat each text file as one record so grep can hand over matching files intact.
    result = run(["grep", "-aHzZF", *options, "-e", pattern, "--", *paths], stdout=PIPE,
                 env={**environ, "LC_ALL": "C"})
    if result.returncode != 1:
        result.check_returncode()
    records = iter(result.stdout.split(b"\0"))
    for path, content in zip(records, records):
        yield fsdecode(path), text(content)


def text(raw):
    return raw.decode().replace("\r\n", "\n").replace("\r", "\n")


def check(root):
    expected_dir, sql_dir = join(root, "expected"), join(root, "sql")
    outputs = defaultdict(dict)
    for out, expected in sorted(matching_texts(" is corrupted", files(expected_dir, ".out"))):
        if not DAMAGE.search(expected):
            continue
        sql = join(sql_dir, relpath(out, expected_dir)[:-4] + ".sql")
        if not isfile(sql):
            sql = re.sub(r"_\d+\.sql$", ".sql", sql)
        outputs[sql][out] = expected

    sources = {
        sql: source for sql, source in matching_texts("on_corruption", files(sql_dir, ".sql") - outputs.keys(), "-i")
        if CONDITIONAL_TOKEN.search(source)
    }
    for sql in outputs:
        with open(sql, encoding="utf-8") as file:
            sources[sql] = file.read()

    valid = True
    for sql, source_sql in sorted(sources.items()):
        for source, number, message in violations(source_sql, outputs.get(sql, {})):
            print(f"{sql if source == 'sql' else source}:{number}: {message}")
            valid = False
    return valid


def selftest():
    from pathlib import Path
    from tempfile import TemporaryDirectory

    def probe(sql, expected=None):
        return list(violations(sql, {} if expected is None else {"expected": expected}))

    set_error = "SET sift.on_corruption = error;\n"
    local = "SET LOCAL sift.on_corruption = error;\n"
    reset = "RESET sift.on_corruption;\n"
    assertion = "SELECT sift.verify('i');\n"
    damage = 'ERROR:  sift index "i" segment 12 is corrupted\n'
    base = "BEGIN;\n"
    cases = {
        "active": (set_error, True),
        "late": ("", False),
        "reset": (set_error + reset, False),
        "reset all": (set_error + "RESET ALL;\n", False),
        "discard all": (set_error + "DISCARD ALL;\n", False),
        "set default": (set_error + "SET sift.on_corruption = DEFAULT;\n", False),
        "rolled back": (base + set_error + "ROLLBACK;\n", False),
        "session commit": (base + set_error + "COMMIT;\n", True),
        "restore session": (set_error + base + reset + "ROLLBACK;\n", True),
        "local": (base + local, True),
        "local outside transaction": (local, False),
        "local commit": (base + local + "COMMIT;\n", False),
        "local over session": (set_error + base + local.replace("error", "quarantine") + "COMMIT;\n", True),
        "session over local": (base + local + reset, False),
        "rollback to": (base + "SAVEPOINT base;\n" + local + "ROLLBACK TO base;\n", False),
        "restore savepoint": (base + local + 'SAVEPOINT "S";\n' + reset + 'ROLLBACK TO SAVEPOINT "S";\n', True),
        "release savepoint": (base + "SAVEPOINT s;\n" + local + "RELEASE SAVEPOINT s;\n", True),
        "nested rollback": (base + "SAVEPOINT s;\n" + local + "SAVEPOINT s;\n" + reset + "ROLLBACK TO s;\n", True),
        "chained commit": (base + "COMMIT AND CHAIN;\n" + local, True),
        "quoted multiline set": ('sEt /* outer /* inner */ */ SESSION "sift".on_corruption\ntO \'ERROR\';\n', True),
        "quoted GUC": ('SET "sift.on_corruption" = error;\n', True),
        "escape string": ("SET sift.on_corruption = E'error';\n", True),
        "escaped value": (r"SET sift.on_corruption = E'\x65\162r\u006fr';" + "\n", True),
        "conditional text": (r"/* \if false */ \echo '\else'" + "\n" + set_error + r"SELECT E'\\endif';" + "\n", True),
        "set in comment": ("/* " + set_error + " */\n", False),
        "set in dollar quote": ("DO $$\n" + set_error + "$$;\n", False),
        "same line rollback": ("BEGIN; " + set_error.strip() + " ROLLBACK;\n", False),
        "query buffer reset": (set_error.rstrip(";\n") + "\n\\r\n", False),
    }
    for name, (prefix, valid) in cases.items():
        sql = prefix + assertion + set_error
        expected = prefix + assertion + damage + set_error
        if (not probe(sql, expected)) != valid:
            sys.exit(f"check-corrupt-gen: selftest failed: {name}")
        print(f"check-corrupt-gen: selftest: {name}: {'accepted' if valid else 'rejected'}")

    conditional_cases = {
        **{command: set_error + command + "\n" for command in CONDITIONALS},
        "if with block comment": "\\if false\n/* Set the failure mode for this branch. */\n" + set_error + "\\endif\n",
        "skipped begin": "\\if false\n" + base + "\\endif\n" + local,
        "skipped partial statement": "\\if false\nSELECT 1\n\\endif\n" + set_error,
        "chained conditional": r"\echo before \if false" + "\n" + set_error + "\\endif\n",
    }
    for name, sql in conditional_cases.items():
        for expected in (None, sql + assertion + damage):
            found = probe(sql + assertion, expected)
            if len(found) != 1 or found[0][0] != "sql" or found[0][2] != CONDITIONAL_ERROR:
                sys.exit(f"check-corrupt-gen: selftest failed: {name}: {found}")
        print(f"check-corrupt-gen: selftest: {name}: rejected")

    copy = "COPY messages (message)\n  FROM STDIN WITH (FORMAT csv);"
    data = "\\if false\nRESET sift.on_corruption;\n\\.\n"
    for name, (header, tail) in {
        "COPY data": (copy, ""),
        "COPY followed by a block comment": (copy + " /* comment", "/* \\endif */ */\n"),
        "COPY followed by an escape string": (copy + " SELECT E'continued", "\\endif '' text';\n"),
    }.items():
        sql = set_error + header + "\n" + data + tail + assertion
        for expected in (None, set_error + header + "\n" + tail + assertion + damage):
            if found := probe(sql, expected):
                sys.exit(f"check-corrupt-gen: selftest failed: {name}: {found}")
        print(f"check-corrupt-gen: selftest: {name}: accepted")

    meta_copy = "\\copy messages FROM STDIN WITH (FORMAT csv)\n"
    for name, (sql, echo) in {
        "COPY reissued with \\g": (copy + "\n" + data + "\\g\n" + data, copy + "\n\\g\n"),
        "\\copy from stdin": (meta_copy + data, meta_copy),
        "\\copy from pstdin": (meta_copy.replace("STDIN", "pstdin") + data, meta_copy.replace("STDIN", "pstdin")),
    }.items():
        for expected in (None, set_error + echo + assertion + damage):
            if found := probe(set_error + sql + assertion, expected):
                sys.exit(f"check-corrupt-gen: selftest failed: {name}: {found}")
        print(f"check-corrupt-gen: selftest: {name}: accepted")

    for name, (sql, line) in {
        "conditional after \\copy TO": (set_error + "\\copy (SELECT 'from stdin') TO STDOUT\n\\if false\n", 3),
        "conditional after COPY data": (set_error + copy + "\n" + data + "\\if false\n", 7),
        "conditional on the COPY command line": (set_error + copy + " \\if false\n" + data, 3),
        "conditional after COPY TO": (set_error + "COPY (SELECT * FROM stdin) TO STDOUT;\n\\if false\n", 3),
    }.items():
        if probe(sql) != [("sql", line, CONDITIONAL_ERROR)]:
            sys.exit(f"check-corrupt-gen: selftest failed: {name}")
        print(f"check-corrupt-gen: selftest: {name}: rejected")

    sql = set_error + "SELECT pg_catalog.set_config('sift.on_corruption', 'quarantine', false);\n" + assertion
    found = probe(sql, sql + damage)
    if len(found) != 1 or found[0][0] != "sql" or not found[0][2].startswith("replace set_config with SET"):
        sys.exit(f"check-corrupt-gen: selftest failed: set_config: {found}")
    print("check-corrupt-gen: selftest: set_config: rejected")

    stale = {
        "missing reset and changed assertion": (set_error + reset + assertion, set_error + assertion.replace("'i'", "'old'")),
        "removed assertion": (set_error + assertion, set_error + assertion + "  SELECT sift.verify('old');\n"),
        "reconnect": (set_error + "\\c -\n" + assertion, set_error + "\\c -\n" + assertion),
        "second assertion after reset": (set_error + assertion + reset + assertion, set_error + assertion + damage + assertion),
        "missing assertion echo": (set_error + assertion + reset + assertion, set_error + assertion + " result\n--------\n ok\n(1 row)\n"),
        "commit of aborted transaction": (base + set_error + assertion + "COMMIT;\n" + assertion,
                                          base + set_error + assertion + damage + "COMMIT;\n" + assertion),
    }
    for name, (sql, echo) in stale.items():
        if not probe(sql, echo + damage):
            sys.exit(f"check-corrupt-gen: selftest failed: {name}")
        print(f"check-corrupt-gen: selftest: {name}: rejected")

    with TemporaryDirectory() as directory:
        root = Path(directory)
        (root / "sql").mkdir()
        (root / "expected").mkdir()
        sql = set_error + "SELECT\n  sift.verify('i') \\g\n"
        (root / "sql/ok.sql").write_text(sql)
        (root / "expected/ok_1.out").write_text(sql + ' result\n--------\n ' + damage + '(1 row)\n')
        (root / "expected/plain.out").write_text("ok\n")
        if not check(root):
            sys.exit("check-corrupt-gen: selftest failed: multiline assertion with aligned output")
    print("check-corrupt-gen: selftest ok")


if sys.argv[1:] == ["--selftest"]:
    selftest()
elif check("test"):
    print("check-corrupt-gen: every test that prints a damaged segment generation raises damage as an error")
else:
    sys.exit(1)
PY
