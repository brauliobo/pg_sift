#!/usr/bin/env python3
"""Check that C sources and headers follow PG style: one statement per line.

Flags:
  control-body-same-line  if/else/for/while with body statement on the same line
                          (do ... while (...); and } while (...); are excluded)
  single-line-block       { ... ; ... } opened and closed on one line
                          (brace initializers and compound literals are excluded)
  multiple-statements     two or more statements on one line outside for (...) headers

Usage:
  scripts/check/one-statement-per-line.py [--changed | --all | --selftest] [--summary] [PATH ...]
"""

import os
import re
import subprocess
import sys
from collections import Counter

MSG = (
    "one statement per line, PG style: if a file is near the size limit, "
    "split it by responsibility into a new file; do not pack lines"
)

CONTROL_PAREN_RE = re.compile(r"^(?:else\s+)?(if|for|while)\s*\(")
ELSE_STMT_RE = re.compile(r"^else\s+(?!if\b)(?!\{)(.+);\s*$")
HUNK_RE = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")


def strip_comments_and_strings(text):
    """Replace comments and string/char literal bodies with spaces, keeping newlines."""
    out = []
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if ch == "/" and nxt == "*":
            out.append("  ")
            i += 2
            while i < n:
                if text[i] == "*" and i + 1 < n and text[i + 1] == "/":
                    out.append("  ")
                    i += 2
                    break
                out.append("\n" if text[i] == "\n" else " ")
                i += 1
        elif ch == "/" and nxt == "/":
            out.append("  ")
            i += 2
            while i < n and text[i] != "\n":
                out.append(" ")
                i += 1
        elif ch == '"' or ch == "'":
            quote = ch
            out.append(quote)
            i += 1
            while i < n:
                c = text[i]
                if c == "\\" and i + 1 < n:
                    out.append(" ")
                    out.append("\n" if text[i + 1] == "\n" else " ")
                    i += 2
                elif c == quote:
                    out.append(quote)
                    i += 1
                    break
                else:
                    out.append("\n" if c == "\n" else " ")
                    i += 1
        else:
            out.append(ch)
            i += 1
    return "".join(out)


def find_matching_paren(s, open_idx):
    depth = 0
    for i in range(open_idx, len(s)):
        if s[i] == "(":
            depth += 1
        elif s[i] == ")":
            depth -= 1
            if depth == 0:
                return i
    return -1


def non_for_semicolons(s):
    """Count semicolons outside for (...) header parentheses."""
    for_ranges = []
    for m in re.finditer(r"\bfor\s*\(", s):
        open_idx = m.end() - 1
        close_idx = find_matching_paren(s, open_idx)
        for_ranges.append((open_idx, len(s) if close_idx == -1 else close_idx))

    count = 0
    for i, ch in enumerate(s):
        if ch != ";":
            continue
        if any(lo < i < hi for lo, hi in for_ranges):
            continue
        count += 1
    return count


def is_compound_literal_or_init(s, open_brace_idx):
    """Return True if '{' starts a brace initializer or (Type) { ... } compound literal."""
    prefix = s[:open_brace_idx].rstrip()
    if prefix.endswith(("=", ",", "{")):
        return True
    if prefix.endswith(")"):
        # Walk back to matching '(' and check it is not a control keyword header.
        depth = 0
        for i in range(len(prefix) - 1, -1, -1):
            if prefix[i] == ")":
                depth += 1
            elif prefix[i] == "(":
                depth -= 1
                if depth == 0:
                    before = prefix[:i].rstrip()
                    if re.search(r"\b(if|for|while|switch)\s*$", before):
                        return False
                    return True
    return False


def find_single_line_block(s):
    """Return True if line has a non-initializer { ... ; ... } block."""
    stack = []
    for i, ch in enumerate(s):
        if ch == "{":
            stack.append(i)
        elif ch == "}" and stack:
            open_idx = stack.pop()
            if ";" not in s[open_idx + 1 : i]:
                continue
            if is_compound_literal_or_init(s, open_idx):
                continue
            return True
    return False


def check_control_same_line(s):
    """Return True if line is if/else/for/while with its body statement on the same line."""
    m = CONTROL_PAREN_RE.match(s)
    if m:
        kw = m.group(1)
        open_idx = m.end() - 1
        close_idx = find_matching_paren(s, open_idx)
        if close_idx != -1:
            rest = s[close_idx + 1 :].strip()
            if rest and rest.endswith(";") and not rest.startswith("{"):
                # Empty body `while (...);` or `if (...) stmt;`
                if kw == "while" and rest == ";":
                    return True
                return True
    if ELSE_STMT_RE.match(s):
        return True
    return False


def check_text(text, path="<input>"):
    """Return list of (path, lineno, rule, line_text) violations."""
    violations = []
    stripped = strip_comments_and_strings(text)
    raw_lines = text.splitlines()
    stripped_lines = stripped.splitlines()
    in_macro = False

    for idx, s_raw in enumerate(stripped_lines):
        lineno = idx + 1
        s = s_raw.strip()

        if in_macro:
            in_macro = s_raw.rstrip().endswith("\\")
            continue
        if s.startswith("#"):
            in_macro = s_raw.rstrip().endswith("\\")
            continue
        if not s:
            continue

        raw_line = raw_lines[idx].strip() if idx < len(raw_lines) else s

        # Exclude `do ... while (...);` and `} while (...);` from all control/multi checks
        is_do_while = bool(re.match(r"^(?:\}\s*)?while\s*\(", s)) and s.startswith("}")

        if s.count("?") >= 4:
            violations.append((path, lineno, "nested-conditional", raw_line))
        elif len(re.sub(r" +", " ", s)) > 240:
            violations.append((path, lineno, "long-code-line", raw_line))
        elif not is_do_while and check_control_same_line(s):
            violations.append((path, lineno, "control-body-same-line", raw_line))
        elif find_single_line_block(s):
            violations.append((path, lineno, "single-line-block", raw_line))
        elif non_for_semicolons(s) >= 2:
            # Exclude `do stmt; while (...);`
            if not re.match(r"^do\b.*;\s*while\s*\(", s):
                violations.append((path, lineno, "multiple-statements", raw_line))

    return violations


def collect_files(paths):
    if paths:
        out = []
        for p in paths:
            if os.path.isdir(p):
                for root, _, files in os.walk(p):
                    for fn in sorted(files):
                        if fn.endswith((".c", ".h")):
                            out.append(os.path.join(root, fn))
            elif p.endswith((".c", ".h")):
                out.append(p)
        return sorted(out)

    return subprocess.check_output(
        ["git", "ls-files", "src/*.c", "src/*.h", "postgres/*.c", "postgres/*.h", "test/*.c"], text=True
    ).splitlines()


def parse_diff_added_lines(diff_text):
    """Parse `git diff -U0` output into {path: set of 1-based added line numbers}."""
    added = {}
    cur_path = None
    cur_line = 0
    for raw in diff_text.splitlines():
        if raw.startswith("+++ b/"):
            cur_path = raw[6:]
            cur_line = 0
        elif raw.startswith("+++ "):
            cur_path = None
        elif raw.startswith("@@ "):
            m = HUNK_RE.match(raw)
            if m:
                cur_line = int(m.group(1))
        elif cur_path and cur_line and raw.startswith("+") and not raw.startswith("+++"):
            added.setdefault(cur_path, set()).add(cur_line)
            cur_line += 1
    return added


def git_merge_base():
    """Return merge-base with origin/6.0, falling back to HEAD~1 if origin/6.0 is absent."""
    for ref in ("origin/6.0", "HEAD~1"):
        res = subprocess.run(
            ["git", "merge-base", "HEAD", ref],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        if res.returncode == 0 and res.stdout.strip():
            return res.stdout.strip()
    return None


def changed_added_lines():
    base = git_merge_base()
    if not base:
        return {}
    res = subprocess.run(
        ["git", "diff", "-U0", base, "--", "src", "postgres"],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    if res.returncode != 0:
        sys.stderr.write(res.stderr)
        sys.exit(res.returncode)
    return parse_diff_added_lines(res.stdout)


def selftest():
    bad_cases = [
        ("dispatch", "return a ? 1 : b ? 2 : c ? 3 : d ? 4 : 5;", "nested-conditional"),
        ("length", "return " + "x + " * 60 + "1;", "long-code-line"),
        ("packed", "typedef struct X { int a; int b; } X;", "single-line-block"),
        ("if-goto", "if (x) goto cleanup;\n", "control-body-same-line"),
        ("if-return", "if (err) return -1;\n", "control-body-same-line"),
        ("else-stmt", "else x = 1;\n", "control-body-same-line"),
        ("else-if-stmt", "else if (y) x = 2;\n", "control-body-same-line"),
        ("for-stmt", "for (i = 0; i < n; i++) sum += a[i];\n", "control-body-same-line"),
        ("while-inc", "while (*p) n++;\n", "control-body-same-line"),
        ("while-empty", "while (cond);\n", "control-body-same-line"),
        ("single-line-block", "if (x) { a = b; continue; }\n", "single-line-block"),
        ("bare-block", "{ a = b; c = d; }\n", "single-line-block"),
        ("multi-stmt", "a = 1; b = 2; continue;\n", "multiple-statements"),
        ("multi-stmt-two", "x++; y++;\n", "multiple-statements"),
    ]
    good_cases = [
        ("if-multiline", "if (x)\n\tgoto cleanup;\n"),
        ("for-multiline", "for (i = 0; i < n; i++)\n\tsum += a[i];\n"),
        ("do-while-close", "} while (0);\n"),
        ("do-while-oneliner", "do x++; while (x < 10);\n"),
        ("brace-init", "Foo f = {0};\n"),
        ("compound-lit", "bar((Foo) { .a = 1, .b = 2 });\n"),
        ("for-header", "for (i = 0; i < n; i++)\n{\n\tsum += a[i];\n}\n"),
        ("string-semis", 'elog(ERROR, "a; b; c");\n'),
        ("comment-semis", "a = 1; /* b = 2; c = 3; */\n"),
        ("line-comment", "// if (x) goto cleanup;\n"),
        ("macro-oneliner", "#define FOO(x) do { a = (x); b = 1; } while (0)\n"),
        ("macro-multiline", "#define BAR(x) \\\n\tif (x) goto cleanup;\n"),
    ]

    failures = 0
    for name, src, expected_rule in bad_cases:
        v = check_text(src, f"bad/{name}.c")
        if len(v) != 1 or v[0][2] != expected_rule:
            print(f"FAIL bad/{name}: expected {expected_rule}, got {v}")
            failures += 1
    for name, src in good_cases:
        v = check_text(src, f"good/{name}.c")
        if v:
            print(f"FAIL good/{name}: expected clean, got {v}")
            failures += 1

    # Changed-mode test: old violation on untouched line 1 is ignored; new line 3 is flagged.
    diff = (
        "diff --git a/src/foo.c b/src/foo.c\n"
        "--- a/src/foo.c\n"
        "+++ b/src/foo.c\n"
        "@@ -2,0 +3,1 @@\n"
        "+if (b) goto out;\n"
    )
    added = parse_diff_added_lines(diff)
    src = "if (a) goto old_out;\nint x = 0;\nif (b) goto out;\n"
    all_v = check_text(src, "src/foo.c")
    changed_v = [v for v in all_v if v[1] in added.get("src/foo.c", set())]
    if len(all_v) != 2 or len(changed_v) != 1 or changed_v[0][1] != 3:
        print(f"FAIL changed-mode: all={all_v}, changed={changed_v}")
        failures += 1

    if failures:
        sys.exit(1)
    print(f"one-statement-per-line selftest: {len(bad_cases)} bad, {len(good_cases)} good, 1 changed passed")


def main():
    args = sys.argv[1:]
    if "--selftest" in args:
        selftest()
        return

    summary_only = "--summary" in args
    check_all = "--all" in args
    paths = [a for a in args if not a.startswith("--")]

    all_violations = []
    if check_all or paths:
        files = collect_files(paths)
        for path in files:
            with open(path, "r", encoding="utf-8", errors="replace") as f:
                all_violations.extend(check_text(f.read(), path))
    else:
        added_map = changed_added_lines()
        for path in sorted(added_map):
            if not path.endswith((".c", ".h")) or not os.path.isfile(path):
                continue
            added_lines = added_map[path]
            with open(path, "r", encoding="utf-8", errors="replace") as f:
                file_v = check_text(f.read(), path)
            all_violations.extend(v for v in file_v if v[1] in added_lines)

    if summary_only:
        by_rule = Counter(v[2] for v in all_violations)
        by_file = Counter(v[0] for v in all_violations)
        print(f"TOTAL: {len(all_violations)} violations in {len(by_file)} files")
        print("\nBy pattern:")
        for rule, count in by_rule.most_common():
            print(f"  {rule}: {count}")
        print("\nBy file:")
        for path, count in by_file.most_common():
            print(f"  {count:4d}  {path}")
        sys.exit(1 if all_violations else 0)

    if all_violations:
        for path, lineno, rule, line in all_violations:
            print(f"{path}:{lineno}: [{rule}] {line}")
        print(f"\ncheck-one-statement-per-line: {len(all_violations)} violation(s) - {MSG}")
        sys.exit(1)

    print("check-one-statement-per-line: ok")


if __name__ == "__main__":
    main()
