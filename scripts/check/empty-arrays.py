#!/usr/bin/env python3
"""Reject an unguarded expansion of a possibly-empty array in the scripts CI runs.

Under set -u, bash before 4.4 reads an empty array as unset: "${X[@]}", ${X[*]} and every operator on them ("${X[@]:n}", "${X[@]##*/}",
"${X[@]/#/-c}", ...) fail with "X[@]: unbound variable" (a CI shard with no job failed so). Every CI runner has bash 5, so only this check keeps
the scripts CI runs working on 4.3. Guard each expansion: ${X[@]+"${X[@]}"} or ${X[@]+"${X[@]##*/}"} for words, ${X[*]-} for a string;
${#X[@]}, ${!X[@]} and the - + = ? :- :+ := :? forms are safe. A ${X[@]+word} guard covers the expansions of X in its word at any depth, and
nothing else. The files are read with a small lexer that quotes the way bash does: '..', $'..', "..", $( ), $(( )), ${ }, backticks, here
documents, backslash escapes and comments.

    scripts/check/empty-arrays.py             scripts/ci.sh, its parts in scripts/ci/ and the scripts under set -u that a workflow runs
    scripts/check/empty-arrays.py --selftest  each line of CASES and SCRIPTS gets its expected verdict (flag, ok or lexerr); the bash 4.3 column
                                              records what bash 4.3 does with A=() under set -u (FAIL is an unbound variable)
"""
import bisect
import glob
import os
import re
import subprocess
import sys

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SAFE_OPS = re.compile(r':?[-+=?]')
PARAM = re.compile(r'([#!]?)(\w+|[@*#?$!-])(?:\[([^\]]*)\])?')
WORD_START = ' \t\n;&|()<>'
RESERVED = re.compile(r'(if|elif|then|else|while|until|do|time|!|\{|fi|done|\}|case|esac)(?=[\s;&|()<>]|$)')
FUNCTION = re.compile(r'function\s+[^\s;&|()<>]+(?:\s*\(\s*\))?')
CASE_IN = re.compile(r'in(?=[\s;]|$)')
EMPTY_PARENS = re.compile(r'\(\s*\)')
HEREDOC_WORD = re.compile(r'[^\s;&|<>()]+')


class LexError(Exception):
    pass


class NotArith(Exception):
    """$(( or (( whose parens do not close as )): bash reads it as $( ( or ( ( instead"""


class Lexer:
    """Walks a bash text the way bash quotes it and records the offset of each unguarded array expansion in hits."""

    def __init__(self, text):
        self.s, self.i, self.hits, self.heredocs = text, 0, [], []

    def peek(self, n=0):
        return self.s[self.i + n] if self.i + n < len(self.s) else ''

    def need(self, what):
        if self.i >= len(self.s):
            raise LexError(f'unterminated {what}')

    def squote(self):
        end = self.s.find("'", self.i + 1)
        if end < 0:
            raise LexError("unterminated '")
        self.i = end + 1

    def ansi(self):
        self.i += 2
        while self.peek() != "'":
            self.need("$'")
            self.i += 2 if self.peek() == '\\' else 1
        self.i += 1

    def dquote(self, guards):
        self.i += 1
        while self.peek() != '"':
            self.need('"')
            self.text_char(guards, True)
        self.i += 1

    def text_char(self, guards, dq):
        c = self.peek()
        if c == '\\':
            self.i += 2
        elif c == '$':
            self.dollar(guards, dq)
        elif c == '`':
            self.backtick(guards)
        else:
            self.i += 1

    def dollar(self, guards, dq):
        nxt = self.peek(1)
        if nxt == '[':
            self.i += 2
            self.arith(guards, '[', ']')
        elif self.s.startswith('$((', self.i):
            if not self.arith_at(guards):
                self.i += 2
                self.command(guards, ')')
        elif nxt == '(':
            self.i += 2
            self.command(guards, ')')
        elif nxt == '{':
            self.param(guards)
        elif nxt == "'" and not dq:
            self.ansi()
        elif nxt == '"' and not dq:
            self.i += 1
            self.dquote(guards)
        else:
            self.i += 1

    def backtick(self, guards):
        start, self.i, body = self.i, self.i + 1, []
        while self.peek() != '`':
            self.need('`')
            if self.peek() == '\\' and self.peek(1) in '$`\\':
                self.i += 1
            body.append(self.peek())
            self.i += 1
        self.i += 1
        sub = Lexer(''.join(body))
        sub.command(guards, None)
        self.hits += [start] * len(sub.hits)

    def param(self, guards):
        start = self.i
        self.i += 2
        m = PARAM.match(self.s, self.i)
        if not m:
            raise LexError('bad ${')
        prefix, name, sub = m.groups()
        self.i = m.end()
        op = SAFE_OPS.match(self.s, self.i)
        array = sub in ('@', '*') and not prefix
        if array and not op and name not in guards:
            self.hits.append(start)
        if array and op and op.group().endswith('+'):
            guards = guards | {name}
        self.word(guards)

    def word(self, guards):
        while self.peek() != '}':
            self.need('${')
            c = self.peek()
            if c == "'":
                self.squote()
            elif c == '"':
                self.dquote(guards)
            else:
                self.text_char(guards, False)
        self.i += 1

    def arith(self, guards, opening, closing):
        """The body of $(( )) or (( )) (it closes on )), else NotArith) or of $[ ]."""
        depth = 0
        while True:
            self.need('$' + opening)
            c = self.peek()
            if c == opening:
                depth, self.i = depth + 1, self.i + 1
            elif c == closing and depth:
                depth, self.i = depth - 1, self.i + 1
            elif c == closing:
                if closing == ')' and self.peek(1) != ')':
                    raise NotArith
                self.i += 1 + (closing == ')')
                return
            elif c == '"':
                self.dquote(guards)
            elif c == "'":
                self.squote()
            else:
                self.text_char(guards, False)

    def arith_at(self, guards):
        """At $(( or ((: lex the arithmetic and say yes when its parens close as )), else stay put (bash reads $( ( or ( ( there)."""
        start, hits = self.i, len(self.hits)
        try:
            self.i += 2 + (self.peek() == '$')
            self.arith(guards, '(', ')')
            return True
        except NotArith:
            self.i, self.hits[hits:] = start, []
            return False

    def heredoc_op(self):
        self.i += 2
        strip = self.peek() == '-'
        self.i += strip
        while self.peek() in ' \t':
            self.i += 1
        m = HEREDOC_WORD.match(self.s, self.i)
        if not m:
            raise LexError('bad <<')
        self.i = m.end()
        word = m.group()
        self.heredocs.append((re.sub(r'[\'"\\]', '', word), bool(re.search(r'[\'"\\]', word)), strip))

    def heredoc_bodies(self, guards):
        pending, self.heredocs = self.heredocs, []
        for delim, quoted, strip in pending:
            while self.i < len(self.s):
                end = self.s.find('\n', self.i)
                end = len(self.s) if end < 0 else end
                line = self.s[self.i:end]
                if (line.lstrip('\t') if strip else line) == delim:
                    self.i = end + 1
                    break
                while not quoted and self.i < end:
                    self.text_char(guards, True)
                self.i = max(self.i, end + 1)

    def command(self, guards, close):
        """Commands up to close (or the end): start says a command begins here, where (( is arithmetic and reserved words count."""
        depth, cases, start, case_in = 0, [], True, False
        while self.i < len(self.s):
            c, at_word = self.peek(), self.i == 0 or self.s[self.i - 1] in WORD_START
            if c in ' \t':
                self.i += 1
            elif c == '#' and at_word:
                end = self.s.find('\n', self.i)
                self.i = len(self.s) if end < 0 else end
            elif c == '\n':
                self.i += 1
                self.heredoc_bodies(guards)
                start = True
            elif c in ';&|':
                self.i, start = self.i + 1, True
            elif start and self.s.startswith('((', self.i) and self.arith_at(guards):
                start = False
            elif self.s.startswith('<<<', self.i):
                self.i += 3
            elif self.s.startswith('<<', self.i):
                self.heredoc_op()
            elif c == '(':
                m = EMPTY_PARENS.match(self.s, self.i)
                depth += not m
                self.i, start = m.end() if m else self.i + 1, True
            elif c == ')':
                self.i += 1
                if cases and cases[-1] == depth:
                    start = True
                    continue
                if depth == 0 and close == ')':
                    return
                depth, start = depth - 1, False
            elif case_in and at_word and CASE_IN.match(self.s, self.i):
                self.i, start, case_in = self.i + 2, True, False
            elif start and at_word and FUNCTION.match(self.s, self.i):
                self.i = FUNCTION.match(self.s, self.i).end()
            elif start and at_word and RESERVED.match(self.s, self.i):
                word = RESERVED.match(self.s, self.i).group(1)
                self.i += len(word)
                if word == 'case':
                    cases.append(depth)
                    case_in = True
                elif word == 'esac':
                    if not cases:
                        raise LexError('esac without case')
                    cases.pop()
                start = word not in ('fi', 'done', '}', 'case', 'esac')
            else:
                start = False
                if c == "'":
                    self.squote()
                elif c == '"':
                    self.dquote(guards)
                else:
                    self.text_char(guards, False)
        if close:
            raise LexError(f'unterminated $({close}')


def violations(text):
    """The 1-based line numbers of the unguarded array expansions in a bash text."""
    lexer = Lexer(text)
    lexer.command(frozenset(), None)
    starts = [m.end() for m in re.finditer('\n', text)]
    return sorted({bisect.bisect_right(starts, pos) + 1 for pos in lexer.hits})


def ci_files():
    os.chdir(REPO)
    run = set()
    for wf in glob.glob('.github/workflows/*.yml'):
        with open(wf) as f:
            run |= set(re.findall(r'scripts/[A-Za-z0-9/._-]+\.sh', f.read()))
    tracked = subprocess.run(['git', 'ls-files', 'scripts/ci.sh', 'scripts/ci/*.sh', *sorted(run)], capture_output=True, text=True, check=True)
    files = set()
    for path in tracked.stdout.split():
        with open(path) as f:
            text = f.read()
        if path.startswith('scripts/ci') or re.search(r'^[^#\n]*set -[a-z]*u', text, re.M):
            files.add(path)
    return sorted(files)


# expected verdict (flag or ok), what bash 4.3 does with A=() under set -u (FAIL or ok), and the line. Lines that bash 4.3 runs but the check flags
# expand X inside the guard of another array (the guard does not cover them); ${A[0]}, $A and ${!x} are not array expansions this check reads, and
# ${A[@]=} and ${A[@]?} fail on purpose with their own errors.
CASES = r'''
flag	FAIL	echo "${A[@]}"
flag	FAIL	echo ${A[*]}
flag	FAIL	echo "${A[*]}"
flag	FAIL	echo "${A[@]:1}"
flag	FAIL	echo "${A[@]:0:2}"
flag	FAIL	echo "${A[@]: -1}"
flag	FAIL	echo "${A[@]:(-1)}"
flag	FAIL	n=0; echo "${A[@]:$n}"
flag	FAIL	echo "${A[@]#x}"
flag	FAIL	echo "${A[@]##*/}"
flag	FAIL	echo "${A[@]%x}"
flag	FAIL	echo "${A[@]%%x}"
flag	FAIL	echo "${A[@]/a/b}"
flag	FAIL	echo "${A[@]//a/b}"
flag	FAIL	echo "${A[@]/#/-c}"
flag	FAIL	echo "${A[@]/%/-c}"
flag	FAIL	echo "${A[@]^}"
flag	FAIL	echo "${A[@]^^}"
flag	FAIL	echo "${A[@],}"
flag	FAIL	echo "${A[@],,}"
flag	FAIL	echo "${A[@]~}"
flag	FAIL	echo "${A[@]~~}"
flag	FAIL	echo "${A[*]##*/}"
flag	FAIL	echo "${A[*]:1}"
ok	ok	echo "${!A[@]}"
ok	ok	echo "${!A[*]}"
ok	ok	echo "${#A[@]}"
ok	ok	echo "${#A[*]}"
ok	ok	echo "${A[@]-}"
ok	ok	echo "${A[@]:-x}"
ok	ok	echo "${A[@]+x}"
ok	ok	echo "${A[@]:+x}"
ok	ok	echo "${A[*]-}"
ok	ok	echo ${A[@]+"${A[@]}"}
ok	ok	echo ${A[@]+"${A[@]##*/}"}
ok	ok	echo ${A[@]:+"${A[@]:1}"}
ok	ok	echo ${A[*]+"${A[@]/#/-c}"}
ok	ok	echo ${A[@]+${A[@]+"${A[@]%x}"}}
flag	FAIL	[[ -n "${A[@]}" ]] || true
flag	FAIL	[[ -n "${A[*]}" ]] || true
flag	FAIL	[[ "${A[*]}" == x ]] || true
flag	FAIL	[[ ${A[@]##*/} == x ]] || true
ok	ok	echo $(( ${#A[@]} + 1 ))
ok	ok	echo $(( ${A[@]:-0} + 1 ))
ok	ok	(( ${#A[@]} == 0 ))
flag	FAIL	echo $(( ${A[*]} + 0 ))
flag	FAIL	cat <<< "${A[@]}"
flag	FAIL	cat <<< "${A[@]##*/}"
flag	FAIL	x=$(echo "${A[@]}")
flag	FAIL	x=`echo "${A[@]}"`
flag	FAIL	x=$(printf '%s' "${A[@]%%x}")
flag	FAIL	x="pre${A[@]}post"
flag	FAIL	x=${A[*]}
flag	FAIL	for i in "${A[@]}"; do :; done
flag	FAIL	case "${A[*]}" in *) ;; esac
flag	FAIL	B=("${A[@]}")
ok	ok	B=(${A[@]+"${A[@]}"})
flag	FAIL	f() { local b=("${A[@]}"); }; f
flag	FAIL	declare -a C=("${A[@]}")
flag	FAIL	printf -v y '%s' "${A[@]}"
flag	FAIL	echo "${AB[@]+x}${A[@]}"
flag	ok	AB=(); echo ${AB[@]+"${A[@]}"}
flag	ok	AB=(); echo ${A[@]+"${AB[@]}"}
flag	FAIL	echo ${A[@]+"${A[@]}"} "${A[@]}"
ok	ok	echo ${A[@]+"${A[@]/#/${p-}}"}
flag	ok	echo ${A[@]+"${A[@]}" "${B2[@]}"}
flag	ok	B2=(); echo ${A[@]+"${A[@]}" "${B2[@]}"}
flag	FAIL	echo ${A[@]+"}"}"${A[@]}"
ok	ok	echo ${A[@]+"${A[@]/x/\}}"}
ok	FAIL	echo "${A[0]}"
ok	FAIL	echo "${A[-1]}"
ok	FAIL	echo "$A"
ok	FAIL	x=A[@]; echo "${!x}"
flag	FAIL	echo ${A[@]+"{"} "${A[@]}" }
flag	FAIL	echo ${A[@]+'{'} "${A[@]}" }
flag	FAIL	echo ${A[@]+"}"} "${A[@]}" {
flag	FAIL	echo ${A[@]+'}'} "${A[@]}" {
ok	ok	echo ${A[@]+"{${A[@]}}"}
ok	ok	echo ${A[@]+'{'"${A[@]}"}
flag	FAIL	echo ${A[@]+"a\"{"} "${A[@]}" }
flag	FAIL	echo ${A[@]+"a\"}"} "${A[@]}" {
flag	FAIL	echo ${A[@]+"a\\"} "${A[@]}"
flag	FAIL	echo ${A[@]+"x'{"} "${A[@]}" }
flag	FAIL	echo ${A[@]+'x"{'} "${A[@]}" }
flag	FAIL	echo ${A[@]+\{} "${A[@]}" }
flag	FAIL	echo ${A[@]+\}} "${A[@]}"
flag	FAIL	echo ${A[@]+\"{} "${A[@]}" }
flag	FAIL	echo ${A[@]+\'{} "${A[@]}" }
flag	FAIL	echo ${A[@]+$'{'} "${A[@]}" }
flag	FAIL	echo ${A[@]+$'\'{'} "${A[@]}" }
flag	FAIL	echo ${A[@]+$'\''} "${A[@]}"
flag	FAIL	echo ${A[@]+$'\'}'} "${A[@]}"
ok	ok	echo ${A[@]+$'\''"${A[@]}"}
flag	FAIL	echo ${A[@]+"$(echo "{")"} "${A[@]}" }
flag	FAIL	echo ${A[@]+"$(echo "}")"} "${A[@]}" {
flag	FAIL	echo ${A[@]+"$(echo '{')"} "${A[@]}" }
flag	FAIL	echo ${A[@]+$(echo "{")} "${A[@]}" }
flag	FAIL	echo ${A[@]+$(echo '}')} "${A[@]}"
ok	ok	echo ${A[@]+"$(echo "}")${A[@]}"}
ok	ok	echo ${A[@]+"${A[@]/#/"{"}"}
flag	FAIL	echo ${A[@]+"${A[@]/#/"{"}"} "${A[@]}" }
flag	FAIL	echo ${A[@]+"${A[@]/#/'}'}"} "${A[@]}"
flag	FAIL	echo ${A[@]+`echo "{"`} "${A[@]}" }
ok	FAIL	: ${#A[@]} ${!A[@]} ${A[0]}
ok	ok	: ${A[@]+"${A[@]}"} ${A[*]+x} ${A[@]:+"${A[@]:1}"}
ok	ok	: "${A[*]-}" ${A[*]:-x} ${A[@]=} ${A[@]?} ${A[@]:=x}
ok	ok	: ${A[@]+"${A[@]/#/${p}}"} ${A[@]+"${A[@]/#/${B[*]-}}"}
ok	ok	: ${A[@]+${B[@]+"${A[@]##*/}" "${B[@]%%x}"}}
flag	ok	: ${A[@]+"${B[@]}"}
flag	ok	: ${A[@]+"${A[@]/#/${p}}" "${B[@]}"}
ok	ok	# echo "${A[@]}"
ok	ok	echo x # "${A[@]}"
flag	FAIL	echo x#"${A[@]}"
ok	ok	echo '"${A[@]}"'
flag	FAIL	echo $'\''"${A[@]}"
flag	FAIL	echo \'"${A[@]}"
ok	ok	echo \"'"${A[@]}"'
ok	ok	echo $(case a in (a) echo ${A[@]+"${A[@]}"};; esac)
flag	FAIL	echo $(case a in (a) echo "${A[@]}";; esac)
ok	ok	echo $(( 1 << 2 )) ${A[@]+"${A[@]}"}
flag	FAIL	x=$(if true; then case a in (a) echo "${A[@]}";; esac; fi)
ok	ok	echo case; x=$(echo "${A[@]-}")
ok	ok	echo $(echo "a)" ) ${A[@]+"${A[@]}"}
flag	FAIL	cat <((echo a) | cat) <(echo "${A[@]}")
flag	FAIL	echo $(((1)) && echo "${A[@]}")
ok	ok	echo $(((1)) && echo ${A[@]+"${A[@]}"})
'''.strip('\n')

# whole scripts: (name, verdict, bash 4.3, text). bash 4.3 "syntax" is a parse error of bash itself: time-case trips the bash 4.3 parser (an
# unparenthesized case pattern inside $( ), which bash 5 reads), and arith-cmd-comment-quote is invalid in every bash, so its verdict is lexerr
SCRIPTS = [
    ('heredoc-quoted-body', 'ok', 'ok', 'cat <<\'EOF\'\n"${A[@]}" }\nEOF\necho ${A[@]+"${A[@]}"}'),
    ('heredoc-unquoted-body', 'flag', 'FAIL', 'cat <<EOF\n${A[@]}\nEOF'),
    ('heredoc-dash-apostrophe', 'flag', 'FAIL', "cat <<-EOF; echo ok\n\tdon't ${A[*]}\n\tEOF"),
    ('heredoc-quoted-in-pipe', 'ok', 'ok', 'cat <<"EOF" | cat\n${A[@]} \'\nEOF\n: "${A[@]-}"'),
    ('heredoc-in-$()-in-$()', 'flag', 'FAIL', 'x=$(cat <<EOF\n$(echo "${A[@]}")\nEOF\n)'),
    ('quoted-heredoc-in-$()', 'ok', 'ok', 'x=$(cat <<\'EOF\'\n$(echo "${A[@]}")\nEOF\n)'),
    ('heredoc-in-$()-in-heredoc', 'flag', 'FAIL', 'cat <<EOF\n$(cat <<X\n${A[@]}\nX\n)\nEOF'),
    ('guard-around-heredoc-$()', 'ok', 'ok', 'echo ${A[@]+"$(cat <<EOF\n${A[@]}\nEOF\n)"}'),
    ('colon-dash-empty', 'ok', 'ok', 'echo "${A[@]:-}"'),
    ('count', 'ok', 'ok', 'echo "${#A[@]}"'),
    ('star-quoted', 'flag', 'FAIL', 'echo "${A[*]}"'),
    ('assoc-values', 'flag', 'FAIL', 'declare -A H=(); echo "${H[@]}"'),
    ('assoc-keys', 'ok', 'ok', 'declare -A H=(); echo "${!H[@]}"'),
    ('assoc-guarded', 'ok', 'ok', 'declare -A H=(); echo ${H[@]+"${H[@]}"}'),
    ('local-a-empty', 'flag', 'FAIL', 'f() { local -a A=(); echo "${A[@]}"; }; f'),
    ('declare-a-empty', 'flag', 'FAIL', 'declare -a B=(); echo "${B[@]}"'),
    ('for-in-guarded', 'ok', 'ok', 'for x in ${A[@]+"${A[@]}"}; do :; done'),
    ('for-in-unguarded-star', 'flag', 'FAIL', 'for x in ${A[*]}; do :; done'),
    ('[[-guard]]', 'ok', 'ok', '[[ -z ${A[*]-} ]]'),
    ('[[-regex-paren]]', 'flag', 'FAIL', '[[ a =~ ^(a|b)$ ]] && echo "${A[@]}"'),
    ('function-body', 'flag', 'FAIL', 'g() {\n\techo "${A[@]}"\n}; g'),
    ('func-guarded', 'ok', 'ok', 'g() { printf "%s\\n" ${A[@]+"${A[@]}"}; }; g'),
    ('line-cont-unguarded', 'flag', 'FAIL', 'echo a \\\n\t"${A[@]}"'),
    ('line-cont-in-guard', 'ok', 'ok', 'echo ${A[@]+\\\n"${A[@]}"}'),
    ('bang-at', 'ok', 'ok', 'echo "${!A[@]}"'),
    ('replace', 'flag', 'FAIL', 'echo "${A[@]/x/y}"'),
    ('replace-guarded', 'ok', 'ok', 'echo ${A[@]+"${A[@]/x/y}"}'),
    ('procsub', 'flag', 'FAIL', 'cat <(printf "%s" "${A[@]}")'),
    ('procsub-guarded', 'ok', 'ok', 'cat <(printf "%s" ${A[@]+"${A[@]}"})'),
    ('outsub', 'flag', 'FAIL', 'echo hi > >(cat; : "${A[*]}")'),
    ('crlf-line', 'flag', 'FAIL', 'echo ok\r\necho "${A[@]}"\r'),
    ('crlf-heredoc-quoted', 'ok', 'ok', 'cat <<\'EOF\'\r\n${A[@]}\r\nEOF\r\necho ${A[@]+"${A[@]}"}\r'),
    ('crlf-heredoc-unquoted', 'flag', 'FAIL', 'cat <<EOF\r\n${A[@]}\r\nEOF\r'),
    ('if-arith-shift', 'ok', 'ok', 'if (( 1 << 2 )); then :; fi; echo ${A[@]+"${A[@]}"}'),
    ('while-arith-shift', 'flag', 'FAIL', 'i=1; while (( (i << 1) < 2 )); do i=4; done; echo "${A[@]}"'),
    ('if-case-in-$()', 'ok', 'ok', 'x=$(if case a in a) true;; esac; then :; fi); echo ${A[@]+"${A[@]}"}'),
    ('&&-case-in-$()', 'flag', 'FAIL', 'x=$(true && case a in a) echo hi;; esac; echo "${A[@]}")'),
    ('scalar-default-unset', 'flag', 'FAIL', 'echo ${zz:-"${A[@]}"}'),
    ('dash-word-evaluated', 'flag', 'FAIL', 'echo "${A[@]-"${A[@]}"}"'),
    ('guard-around-$()', 'ok', 'ok', 'echo ${A[@]+"$(echo "${A[@]}")"}'),
    ('$((-subshell', 'flag', 'FAIL', 'echo $( (echo "${A[@]}") )'),
    ('posargs', 'ok', 'ok', 'set --; echo "$@" "${@}" "${@:1}" "$*"'),
    ('prefix-names', 'ok', 'ok', 'echo "${!A@}" "${!A*}"'),
    ('read-a-empty', 'flag', 'FAIL', 'read -ra C <<< ""; echo "${C[@]}"'),
    ('mapfile-empty', 'flag', 'FAIL', 'mapfile -t M < /dev/null; printf "%s" "${M[@]}"'),
    ('two-heredocs', 'flag', 'FAIL', "cat <<A1 <<'B1'\n${A[@]}\nA1\n${A[@]}\nB1"),
    ('heredoc-dash-quoted', 'ok', 'ok', 'cat <<-\'END_X\'\n\t${A[@]}\n\tEND_X\n: ${A[@]+"${A[@]}"}'),
    ('comment-apostrophe', 'flag', 'FAIL', '# don\'t\necho "${A[@]}"'),
    ('arith-in-dq', 'ok', 'ok', 'echo "$(( ${#A[@]} + 1 ))"'),
    ('dollar-bracket-arith', 'ok', 'ok', 'echo $[1<<2] ${A[@]+"${A[@]}"}'),
    ('arith-cmd-comment-quote', 'lexerr', 'syntax', 'x=$((echo a # don\'t\n) ); echo ${A[@]+"${A[@]}"}'),
    ('esac-word-as-arg', 'flag', 'FAIL', 'echo esac; echo "${A[@]}"'),
    ('backtick-nested-guard', 'ok', 'ok', 'echo ${A[@]+`echo "${A[@]}"`}'),
    ('backtick-unguarded-in-dq', 'flag', 'FAIL', 'echo "`echo ${A[*]}`"'),
    ('subscript-quoted-at', 'ok', 'ok', 'echo "${A["@"]-}"'),
    ('case-toplevel', 'flag', 'FAIL', 'case x in x) echo "${A[@]}";; esac'),
    ('case-toplevel-guarded', 'ok', 'ok', 'case x in (x) echo ${A[@]+"${A[@]}"};; esac'),
    ('if-arith-shift-nl', 'ok', 'ok', 'if (( 1 << 2 )); then :; fi\necho ${A[@]+"${A[@]}"}\n'),
    ('while-arith-shift-nl', 'ok', 'ok', 'i=1; while (( i << 1 < 1 )); do :; done\necho ${A[@]+"${A[@]}"}\n'),
    ('dollar-bracket-nl', 'ok', 'ok', 'echo $[1<<2]\necho ${A[@]+"${A[@]}"}\n'),
    ('crlf-heredoc-quoted-nl', 'ok', 'ok', 'cat <<\'EOF\'\r\n${A[@]}\r\nEOF\r\necho ${A[@]+"${A[@]}"}\r\n'),
    ('crlf-heredoc-unq-nl', 'ok', 'ok', 'cat <<EOF\r\nx\r\nEOF\r\necho ${A[@]+"${A[@]}"}\r\n'),
    ('unterminated-heredoc-eof', 'ok', 'ok', "cat <<'EOF'\n${A[@]}"),
    ('heredoc-eof-quoted-no-nl', 'ok', 'ok', "cat <<'EOF'"),
    ('quoted-heredoc-swallows', 'ok', 'ok', 'cat <<\'EOF\' >/dev/null\nEOFX\necho "${A[@]}"\nEOF\n'),
    ('heredoc-delim-mismatch-swallow', 'flag', 'FAIL', 'f() {\n\tcat <<-EOF\n\t\tx\n\tEOF\n}\necho "${A[@]}"\n'),
    ('heredoc-quoted-partial', 'ok', 'ok', "cat <<E'O'F\n${A[@]}\nEOF\necho ok\n"),
    ('heredoc-delim-with-dollar-in-q', 'ok', 'ok', 'cat <<"E\\$F"\n${A[@]}\nE$F\n'),
    ('until-case-in-$()', 'ok', 'ok', 'x=$(until case a in a) true;; esac; do :; done); echo ok\n'),
    ('while-case-guard', 'flag', 'FAIL', 'echo ${A[@]+$(while case a in a) false;; esac; do :; done)} "${A[@]}"\n'),
    ('time-case', 'ok', 'syntax', 'x=$(time case a in a) :;; esac 2>&1); echo ok\n'),
    ('elif-arith-shift', 'ok', 'ok', 'if false; then :; elif (( 1 << 2 )); then :; fi\necho ok\n'),
    ('fn-arith-shift', 'ok', 'ok', 'f() (( 1 << 2 ))\nf; echo ok\n'),
]


def verdict(text):
    try:
        return 'flag' if violations(text) else 'ok'
    except LexError:
        return 'lexerr'


def selftest():
    cases = [tuple(line.split('\t', 2)) for line in CASES.split('\n')] + [case[1:] for case in SCRIPTS]
    bad = [f'{want:6} {text!r}' for want, _, text in cases if verdict(text) != want]
    if bad:
        sys.exit('check-empty-arrays: selftest: wrong verdict for\n' + '\n'.join(bad))
    print(f'check-empty-arrays: selftest ok ({len(cases)} cases)')


def main():
    if sys.argv[1:] == ['--selftest']:
        return selftest()
    files, hits, unread = ci_files(), [], []
    for path in files:
        with open(path) as f:
            lines = f.read().split('\n')
        try:
            hits += [f'{path}:{n}:{lines[n - 1]}' for n in violations('\n'.join(lines))]
        except LexError as e:
            unread.append(f'{path}: cannot lex: {e}')
    if unread:
        print('\n'.join(unread))
        print(f'check-empty-arrays: the lexer cannot read {len(unread)} file(s) that bash runs: fix the lexer of scripts/check/empty-arrays.py '
              'and add the construct to its selftest; the scripts are not at fault')
    if hits:
        print('\n'.join(hits))
        print(f'check-empty-arrays: {len(hits)} line(s) expand an array unguarded: under set -u bash before 4.4 fails on an empty one; guard it as '
              '${X[@]+"${X[@]}"} or ${X[@]+"${X[@]##*/}"} (${X[*]-} for a string) rather than skipping the file or dropping set -u')
    if unread or hits:
        sys.exit(1)
    print(f'check-empty-arrays: ok, no unguarded array expansion ({len(files)} files)')

main()
