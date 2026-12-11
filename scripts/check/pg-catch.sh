#!/usr/bin/env bash
# An ERROR reaches PG_CATCH() and PG_FINALLY() through errfinish(), which zeroed InterruptHoldoffCount and left the current memory context where the error was raised. In those blocks:
#   - a lock is released (UnlockReleaseBuffer, LockBuffer, LWLockRelease, sift_xlog_release/_abort_release/_done) only after the holdoff of the locks still held is given back: each release
#     resumes one interrupt holdoff, and on a zero count an Assert-enabled server aborts (and a release one wraps the count, so the backend never takes an interrupt again). A record of
#     core/xlog.h is given back with sift_xlog_catch_release(x, holdoff, extra) of core/f2/meta.h, any other lock after `InterruptHoldoffCount = Max(InterruptHoldoffCount, <saved> + <locks held>)`;
#   - FlushErrorState() runs after a MemoryContextSwitchTo() out of ErrorContext, which it resets;
#   - a cleanup that swallows its own errors (a *_quiet call) runs with interrupts held (HOLD_INTERRUPTS(), or the holdoff given back as above): with the count at zero a cancel that arrives
#     during it is raised inside it and flushed there, and the cancel is lost while the caller goes on holding its locks;
#   - a PG_CATCH that may swallow the error (flushes it and does not raise, or abort the transaction, on every path: a raise under an if is not one) is SIFT_PG_CATCH_QUIET of
#     core/sift.h, which gives back the holdoff and context of the try;
#   - the PG_CATCH of a *_quiet function gives back the InterruptHoldoffCount it was called with (`InterruptHoldoffCount = <saved>`): it returns normally, and its caller's
#     RESUME_INTERRUPTS() would find the count errfinish() zeroed.
# Anywhere: an ErrorData is thrown with sift_error_rethrow or sift_error_throw (core/errctx.h), never ReThrowError or ThrowErrorData, which leave its file, function, domains and message id
# in the context of the copy.
#
#   scripts/check/pg-catch.sh            the tracked sources of src/
#   scripts/check/pg-catch.sh --selftest
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
cd "$(dirname "$0")/../.."

check_error_tokens() {
	python3 -I - "$@" <<'PY'
from bisect import bisect_right
from pathlib import Path
import re
import sys


SPLICE = re.compile(r"\\[ \t]*\n")
TOKEN = re.compile(
    r"(?P<trivia>\s+|/\*.*?\*/|//[^\n]*)"
    r"""|"([^"\\\n]|\\[^\n])*"|'([^'\\\n]|\\[^\n])*'"""
    r"|[A-Za-z_]\w*|.",
    re.DOTALL,
)
BANNED = {"ReThrowError", "ThrowErrorData"}
ERRCTX = Path("src/core/errctx.h")
WRAPPERS = {"rethrow": "ReThrowError", "throw": "ThrowErrorData"}
WRAPPER = re.compile(r"^sift_error_(rethrow|throw)\s*\(\s*const\s+ErrorData\s*\*\s*[A-Za-z_]\w*\s*\)\s*\{", re.MULTILINE)


def wrapper_calls(source):
    openers = {match.end() - 1: WRAPPERS[match[1]] for match in WRAPPER.finditer(source)}
    depth = 0
    allowed = None
    for token in TOKEN.finditer(source):
        word = token[0]
        if word == "{":
            if depth == 0:
                allowed = openers.get(token.start())
            depth += 1
        elif word == "}":
            depth -= 1
        elif depth > 0 and word == allowed:
            yield token.start()


for filename in sys.argv[1:]:
    path = Path(filename)
    source = path.read_text()
    splices = []
    removed = 0
    for splice in SPLICE.finditer(source):
        splices.append(splice.start() - removed)
        removed += len(splice[0])
    source = SPLICE.sub("", source)
    if not any(name in source for name in BANNED):
        continue
    allowed = set(wrapper_calls(source)) if path == ERRCTX else ()
    for token in TOKEN.finditer(source):
        if token[0] in BANNED and token.start() not in allowed:
            line = source.count("\n", 0, token.start()) + bisect_right(splices, token.start()) + 1
            print(f"{filename}:{line}: {token[0]} leaves error metadata in the context of its copy, which a frame it unwinds"
                  " can delete before the report reads it: use sift_error_rethrow or sift_error_throw (core/errctx.h)")
PY
}

# check FILE...: the lines of the files that break a rule, as FILE:LINE: text
check() {
	(( $# )) || return 0
	awk '
		FNR == 1 { inb = 0; incatch = 0; fn = "" }
		/^[ \t]*(\/?\*|\/\/)/ { next }
		/^[A-Za-z_][A-Za-z0-9_]*\(/ { fn = $0 }
		/SIFT_PG_CATCH_QUIET\(\)/ { inb = 1; incatch = 1; depth = 0; ctl = 0; restored = 1; switched = 1; held = 0; flushed = 0; thrown = 0; next }
		/PG_CATCH\([^)]*\)/ { incatch = 1 }
		/PG_CATCH\([^)]*\)|PG_FINALLY\([^)]*\)/ { inb = 1; depth = 0; ctl = 0; restored = 0; switched = 0; held = 0; flushed = 0; thrown = 0; next }
		/PG_END_TRY(_QUIET)?\([^)]*\)/ {
			if (incatch && !restored && fn ~ /_quiet\(/)
				print FILENAME ":" FNR ": a *_quiet function returns from PG_CATCH with the interrupt holdoff errfinish() zeroed, and its caller resumes one: restore InterruptHoldoffCount saved before PG_TRY()"
			else if (incatch && !restored && flushed && !thrown)
				print FILENAME ":" FNR ": a PG_CATCH that swallows the error goes on with the interrupt holdoff errfinish() zeroed, and a RESUME_INTERRUPTS() after it wraps the count: use SIFT_PG_TRY_QUIET / SIFT_PG_CATCH_QUIET (core/sift.h), which give back the holdoff and context of the try"
			inb = 0; incatch = 0; next }
		/FlushErrorState\(\)/ { flushed = 1 }
		!inb { next }
		depth == 1 && !ctl && !/^[ \t]*(if|else|for|while|do|case|default)([^A-Za-z0-9_]|$)/ && /PG_RE_THROW\(\)|sift_error_(re)?throw\(|ereport\(ERROR|elog\(ERROR|pg_re_throw\(|AbortCurrentTransaction\(\)/ { thrown = 1 }
		/InterruptHoldoffCount *=|sift_xlog_catch_release\(/ { restored = 1 }
		/MemoryContextSwitchTo\(/ { switched = 1 }
		/HOLD_INTERRUPTS\(\)/ { held = 1 }
		!restored && !held && /[A-Za-z0-9_]+_quiet\(/ {
			print FILENAME ":" FNR ": a cleanup that swallows its errors runs in PG_CATCH/PG_FINALLY with the interrupt holdoff errfinish() zeroed: a cancel raised inside it is flushed and lost; HOLD_INTERRUPTS() around it" }
		!restored && /(UnlockReleaseBuffer|LockBuffer|LWLockRelease|sift_xlog_release|sift_xlog_abort_release|sift_xlog_done)\(/ {
			print FILENAME ":" FNR ": a lock released in PG_CATCH/PG_FINALLY before the interrupt holdoff errfinish() zeroed is given back: call sift_xlog_catch_release (core/f2/meta.h) or restore InterruptHoldoffCount from a count saved before the locks were taken" }
		!switched && /FlushErrorState\(\)/ { print FILENAME ":" FNR ": FlushErrorState() in the error context: switch to the memory context of the caller first" }
		{ o = gsub(/\{/, "{"); depth += o - gsub(/\}/, "}"); ctl = /^[ \t]*(if|else|for|while)([^A-Za-z0-9_]|$)/ && !/[;{][ \t]*$/ }
	' "$@" && check_error_tokens "$@"
}

if [[ ${1:-} == --selftest ]]; then
	d=$(mktemp -d)
	trap 'rm -rf "$d"' EXIT
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tsift_xlog_abort(&x);\n\tUnlockReleaseBuffer(buf);\n\tPG_RE_THROW();\n}\nPG_END_TRY();\n' >"$d/a.c"
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tLWLockRelease(&t->lock);\n\tPG_RE_THROW();\n}\nPG_END_TRY();\n' >"$d/b.c"
	printf 'PG_TRY();\n{\n}\nPG_FINALLY();\n{\n\tsift_xlog_abort_release(x);\n}\nPG_END_TRY();\n' >"$d/c.c"
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tFlushErrorState();\n}\nPG_END_TRY();\n' >"$d/d.c"
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tsift_mf_free_created_quiet(rel, \&created);\n\tPG_RE_THROW();\n}\nPG_END_TRY();\n' >"$d/e.c"
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tMemoryContextSwitchTo(cx);\n\tFlushErrorState();\n}\nPG_END_TRY();\n' >"$d/g.c"
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tif (keep(geterrcode()))\n\t\tPG_RE_THROW();\n\tMemoryContextSwitchTo(cx);\n\tFlushErrorState();\n}\nPG_END_TRY();\n' >"$d/h.c"
	printf 'PG_TRY(2);\n{\n}\nPG_CATCH(2);\n{\n\tMemoryContextSwitchTo(cx);\n\tFlushErrorState();\n\tif (bad)\n\t{\n\t\tsift_error_rethrow(e);\n\t}\n}\nPG_END_TRY(2);\n' >"$d/i.c"
	printf 'PG_TRY();\n{\n}\nPG_CATCH();\n{\n\tMemoryContextSwitchTo(cx);\n\te = CopyErrorData();\n\tFlushErrorState();\n\tReThrowError(e);\n}\nPG_END_TRY();\n' >"$d/j.c"
	printf 'static void\nraise_read(ErrorData *const *read, int col)\n{\n\tThrowErrorData(read[col]);\n}\n' >"$d/k.c"
	printf 'void\nfree_quiet(Relation rel)\n{\n\tPG_TRY();\n\t{\n\t}\n\tPG_CATCH();\n\t{\n\t\tMemoryContextSwitchTo(cx);\n\t\tFlushErrorState();\n\t}\n\tPG_END_TRY();\n}\n' >"$d/f.c"
	printf '%s\n' 'PG_TRY();' '{' '	UnlockReleaseBuffer(buf);' '}' 'PG_CATCH();' '{' '	/* UnlockReleaseBuffer(buf) */' '	sift_xlog_catch_release(x, holdoff, buf0);' \
		'	PG_RE_THROW();' '}' 'PG_END_TRY();' 'LWLockRelease(&t->lock);' 'PG_TRY();' '{' '}' 'PG_CATCH();' '{' '	InterruptHoldoffCount = Max(InterruptHoldoffCount, holdoff + 1);' \
		'	LWLockRelease(&t->lock);' '	MemoryContextSwitchTo(cx);' '	FlushErrorState();' '}' 'PG_END_TRY();' \
		'PG_TRY();' '{' '}' 'PG_CATCH();' '{' '	HOLD_INTERRUPTS();' '	sift_mf_free_created_quiet(rel, &created);' '	RESUME_INTERRUPTS();' '	PG_RE_THROW();' '}' 'PG_END_TRY();' \
		'void' 'free_quiet(Relation rel)' '{' '	PG_TRY();' '	{' '	}' '	PG_CATCH();' '	{' '		InterruptHoldoffCount = holdoff;' '		MemoryContextSwitchTo(cx);' '		FlushErrorState();' '	}' '	PG_END_TRY();' '}' \
		'SIFT_PG_TRY_QUIET();' '{' '}' 'SIFT_PG_CATCH_QUIET();' '{' '	FlushErrorState();' '}' 'SIFT_PG_END_TRY_QUIET();' \
		'PG_TRY();' '{' '}' 'PG_CATCH();' '{' '	MemoryContextSwitchTo(cx);' '	FlushErrorState();' '	PG_RE_THROW();' '}' 'PG_END_TRY();' \
		'PG_TRY(2);' '{' '}' 'PG_CATCH(2);' '{' '	MemoryContextSwitchTo(cx);' '	e = CopyErrorData();' '	FlushErrorState();' '	if (e->code)' '	{' '		log(e);' '	}' '	sift_error_rethrow(e);' '}' 'PG_END_TRY(2);' 'sift_error_throw(read[col]);' \
		'SIFT_PG_TRY_QUIET();' '{' '}' 'SIFT_PG_CATCH_QUIET();' '{' '	if (keep(geterrcode()))' '		PG_RE_THROW();' '	FlushErrorState();' '}' 'SIFT_PG_END_TRY_QUIET();' >"$d/ok.c"
	for f in a b c d e f g h i j k; do
		[[ -n $(check "$d/$f.c") ]] || { echo "check-pg-catch: selftest: $f.c passed"; exit 1; }
	done
	cat >"$d/tokens.c" <<'EOF'
extern void (ThrowErrorData)(ErrorData *);
void raise(ErrorData *e) { (ThrowErrorData)(e); }
#define RAISE ThrowErrorData
#define STRINGIFY(x) #x
const char *text = STRINGIFY(ThrowErrorData(e));
EOF
	bad=$(check "$d/tokens.c")
	for line in 1 2 3 5; do
		[[ $bad == *"$d/tokens.c:$line: ThrowErrorData "* ]] || { echo "check-pg-catch: selftest: missed token on line $line"; exit 1; }
	done
	for name in ReThrowError ThrowErrorData; do
		for separator in ' ' $'\t' $'\n' $'/* gap\n */'; do
			printf 'void raise(ErrorData *e) {\n\t%s%s(e);\n}\n' "$name" "$separator" >"$d/raise.c"
			[[ $(check "$d/raise.c") == "$d/raise.c:2: $name "* ]] ||
				{ printf 'check-pg-catch: selftest: missed %s with separator %q\n' "$name" "$separator"; exit 1; }
			printf 'check-pg-catch: selftest: %s with separator %q: rejected\n' "$name" "$separator"
		done
		printf '#define RAISE(e) %s\\\n%s \\\n  (e)\n' "${name%Error*}" "Error${name##*Error}" >"$d/macro.h"
		[[ $(check "$d/macro.h") == "$d/macro.h:1: $name "* ]] ||
			{ echo "check-pg-catch: selftest: missed macro wrapping $name"; exit 1; }
		echo "check-pg-catch: selftest: macro wrapping $name: rejected"
	done
	cat >>"$d/ok.c" <<'EOF'
/*
ReThrowError(e);
*/
const char *message = "/* \" ThrowErrorData(e)";
char quote = '\'';
// ReThrowError \
(e);
sift_ReThrowError(e);
ThrowErrorData_suffix(e);
EOF
	[[ -z $(check "$d/ok.c" src/core/errctx.h) ]] ||
		{ echo "check-pg-catch: selftest: a clean file was reported:"; check "$d/ok.c" src/core/errctx.h; exit 1; }
	mkdir -p "$d/src/core"
	sed '$d' src/core/errctx.h >"$d/src/core/errctx.h"
	line=$(wc -l <"$d/src/core/errctx.h")
	cat >>"$d/src/core/errctx.h" <<'EOF'
static inline void
sift_errctx_report(ErrorData *err)
{
	ThrowErrorData(err);
}

#endif
EOF
	bad=$(cd "$d" && check src/core/errctx.h)
	[[ $bad == "src/core/errctx.h:$((line + 4)): ThrowErrorData "* && $bad != *$'\n'* ]] ||
		{ echo "check-pg-catch: selftest: expected only the call in sift_errctx_report: $bad"; exit 1; }
	echo "check-pg-catch: selftest: direct call in another errctx.h helper: rejected"
	echo "check-pg-catch: selftest ok"
	exit 0
fi

mapfile -t files < <(git ls-files 'src/*.c' 'src/*.h')
bad=
# Catch and finally rules need an opener; a banned identifier can also be formed by a line splice.
if candidates=$(git grep --threads 4 -l -E 'PG_(CATCH|FINALLY)|ReThrowError|ThrowErrorData|\\[[:blank:]]*$' -- 'src/*.c' 'src/*.h'); then
	mapfile -t candidates <<<"$candidates"
	bad=$(check "${candidates[@]}")
else
	rc=$?
	(( rc == 1 )) || exit "$rc"
fi
[[ -z $bad ]] || { echo "check-pg-catch:"; echo "$bad"; exit 1; }
echo "check-pg-catch: ok, ${#files[@]} files"
