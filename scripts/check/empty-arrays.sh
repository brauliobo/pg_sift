#!/usr/bin/env bash
# Under set -u, bash before 4.4 reads an empty array as unset: "${X[@]}", ${X[*]} and every operator on them ("${X[@]:n}", "${X[@]##*/}", "${X[@]/#/-c}", ...) fail
# with "X[@]: unbound variable" (a CI shard with no job failed so). Every CI runner has bash 5, so only this check keeps the scripts CI runs working on 4.3. Guard each
# expansion: ${X[@]+"${X[@]}"} or ${X[@]+"${X[@]##*/}"} for words, ${X[*]-} for a string; ${#X[@]}, ${!X[@]} and the - + = ? :- :+ := :? forms are safe.
#
#   scripts/check/empty-arrays.sh             scripts/ci.sh, its parts in scripts/ci/ and the scripts under set -u that a workflow runs
#   scripts/check/empty-arrays.sh --selftest
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

violations() { # FILE...: the lines that expand an array unguarded; a ${X[@]+word} guard covers the expansions of X in its word, however deep its braces
	perl -ne 'next if /^\s*#/; my $l = $_;
		1 while s/\$\{(\w+)\[[\@*]\](:?\+)((?:[^{}]++|(\{(?:[^{}]++|(?4))*\}))*)\}/my ($x, $w) = ($1, $3); $w =~ s#\$\{\Q$x\E\[[\@*]\]#\${${x}__guarded#g; "\${${x}__guarded$2$w}"/e;
		print "$ARGV:$.:$l" if /\$\{\w+\[[\@*]\](?!:?[-+=?])/; close ARGV if eof' "$@"
}

if [[ ${1:-} == --selftest ]]; then
	d=$(mktemp -d); trap 'rm -rf "$d"' EXIT
	o='${'   # the sample lines are built, so that this file holds no unguarded expansion itself
	safe=("${o}#A[@]} ${o}!A[@]} ${o}A[0]}" "${o}A[@]+\"${o}A[@]}\"} ${o}A[*]+x} ${o}A[@]:+\"${o}A[@]:1}\"}" "\"${o}A[*]-}\" ${o}A[*]:-x} ${o}A[@]=} ${o}A[@]?} ${o}A[@]:=x}"
		"${o}A[@]+\"${o}A[@]/#/${o}p}}\"} ${o}A[@]+\"${o}A[@]/#/${o}B[*]-}}\"}" "${o}A[@]+${o}B[@]+\"${o}A[@]##*/}\" \"${o}B[@]%%x}\"}}" "# f \"${o}A[@]}\"")
	bad=("\"${o}A[@]}\"" "${o}A[*]}" "\"${o}A[@]:1}\"" "\"${o}A[@]#x}\"" "\"${o}A[@]##*/}\"" "\"${o}A[@]%x}\"" "\"${o}A[@]%%x}\"" "\"${o}A[@]/a/b}\"" "\"${o}A[@]/#/-c}\""
		"\"${o}A[@]^^}\"" "\"${o}A[@],,}\"" "${o}A[@]+\"${o}B[@]}\"}" "${o}A[@]+\"${o}A[@]/#/${o}p}}\" \"${o}B[@]}\"}")
	printf '%s\n' "${safe[@]}" "${bad[@]}" >"$d/a.sh"
	got=$(violations "$d/a.sh" | cut -d: -f2 | paste -sd' ' -)
	want=$(seq $(( ${#safe[@]} + 1 )) $(( ${#safe[@]} + ${#bad[@]} )) | paste -sd' ' -)
	[[ $got == "$want" ]] || { echo "check-empty-arrays: selftest: flagged lines '$got', want '$want'"; violations "$d/a.sh"; exit 1; }
	echo "check-empty-arrays: selftest ok"
	exit 0
fi

cd "$(dirname "$0")/../.."
mapfile -t run < <(git ls-files $(grep -ohE 'scripts/[A-Za-z0-9/._-]+\.sh' .github/workflows/*.yml | sort -u))
mapfile -t files < <({ git ls-files scripts/ci.sh 'scripts/ci/*.sh'; grep -lE '^[^#]*set -[a-z]*u' "${run[@]}"; } | sort -u)
mapfile -t hits < <(violations "${files[@]}")
(( ${#hits[@]} == 0 )) || {
	printf '%s\n' "${hits[@]}"
	echo "check-empty-arrays: ${#hits[@]} line(s) expand an array unguarded: under set -u bash before 4.4 fails on an empty one; guard it as \${X[@]+\"\${X[@]}\"} or \${X[@]+\"\${X[@]##*/}\"} (\${X[*]-} for a string) rather than skipping the file or dropping set -u"
	exit 1
}
echo "check-empty-arrays: ok, no unguarded array expansion (${#files[@]} files)"
