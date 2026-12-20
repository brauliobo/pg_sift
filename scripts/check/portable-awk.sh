#!/usr/bin/env bash
# Shell scripts under scripts/ and test/ must not use gawk-only awk features because CI's awk is
# mawk. A 3-argument match() or gensub() passes locally on gawk and silently fails or errors on
# mawk (col/f2/scope_wide_cic.sh). Use portable awk (match + substr, sub/gsub) or sed instead;
# do not switch scripts to gawk.
#
#   scripts/check/portable-awk.sh             check shell scripts under scripts/ and test/
#   scripts/check/portable-awk.sh --selftest
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

GAWK_RE='(^|[^._A-Za-z0-9])(match\([^,()]+,[[:space:]]*(/[^/]*/|"[^"]*"|[A-Za-z_][A-Za-z0-9_]*)[[:space:]]*,[[:space:]]*[A-Za-z_][A-Za-z0-9_]*[[:space:]]*\)|gensub\(|asorti?\(|PROCINFO\b|strftime\(|systime\()|--re-interval\b'

violations() { # FILE...
	local f
	for f in "$@"; do
		[[ $f == scripts/check/portable-awk.sh ]] && continue
		grep -nE "$GAWK_RE" "$f" | sed "s#^#$f:#" || true
	done
}

if [[ ${1:-} == --selftest ]]; then
	d=$(mktemp -d); trap 'rm -rf "$d"' EXIT
	printf '%s\n' "awk 'match(\$0, /([0-9]+)/, m) { print m[1] }'" >"$d/bad.sh"
	printf '%s\n' "sed -n 's/.*\\([0-9][0-9]*\\).*/\\1/p' | awk '{ print \$1 }'" >"$d/good.sh"
	got=$(violations "$d/bad.sh" "$d/good.sh")
	[[ $got == "$d/bad.sh:1:"* ]] || { echo "check-portable-awk: selftest: unexpected verdict: $got"; exit 1; }
	echo "check-portable-awk: selftest ok"
	exit 0
fi

cd "$(dirname "$0")/../.."
mapfile -t files < <(git ls-files 'scripts/*.sh' 'scripts/*/*.sh' 'test/*.sh' 'test/*.bash' 'test/*/*.sh' 'test/*/*.bash' 'test/*/*/*.sh' 'test/*/*/*.bash' 'test/*/*/*/*.sh' 'test/*/*/*/*.bash')
mapfile -t hits < <(violations "${files[@]}")
(( ${#hits[@]} == 0 )) || {
	printf '%s\n' "${hits[@]}"
	echo "check-portable-awk: ${#hits[@]} line(s) use gawk-only awk features (CI's awk is mawk); rewrite with portable awk or sed rather than switching to gawk"
	exit 1
}
echo "check-portable-awk: ok, no gawk-only awk features (${#files[@]} files)"
