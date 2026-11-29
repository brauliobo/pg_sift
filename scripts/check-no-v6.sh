#!/usr/bin/env bash
set -euo pipefail

hits() {
	LC_ALL=C perl -ne '
		my ($path, $line, $text) = split /\0/, $_, 3;
		my $candidate = $text;
		$candidate =~ s/\bipv6\b|v6[0-9]|\@v6\b|\bv6\.[0-9]|\bv5_to_v6\b/ /ig;
		$candidate =~ s/(?<![\w-])(?:check-)?no-v6(?=\.sh\b|[|\t])/ /g
			if $path eq "scripts/lint.sh" || $path eq "scripts/areas.tsv";
		print "$path:$line:$text" if $candidate =~ /v6|aggkern6/i;
	'
}

if [[ ${1:-} == --selftest ]]; then
	bad=(sift_v6_foo SiftAggV6 SV6_MAX read_v6_scan F2V6 V6State V6Src v6 aggkern6 vk_v6 olap_v6_ops 'ipv6 sift_v6_foo')
	good=(ipv6 v64 actions/checkout@v6 v6.0.0 v5_to_v6)
	actual=$(printf 'fixture\x001\x00%s\n' "${bad[@]}" "${good[@]}" | hits)
	expected=$(printf 'fixture:1:%s\n' "${bad[@]}")
	[[ $actual == "$expected" ]] || { printf 'check-no-v6: selftest failed\n%s\n' "$actual" >&2; exit 1; }
	echo 'check-no-v6: selftest passed'
	exit
fi

cd "$(dirname "$0")/.."
# Remove these exclusions when EXPLAIN Commit 3 lands on 6.0 with the renamed fixtures.
pending_explain=(':!test/sql/' ':!test/expected/' ':!test/isolation/' ':!scripts/alternates.allow')
violations=$(
	{
		LC_ALL=C git grep --no-color -IinzE 'v6|aggkern6' -- . \
			':!CHANGELOG.md' ':!docs/releases/' ':!bench/baselines/' ':!bench/test/records_samples/' \
			':!test/fuzz/regress/' ':!scripts/focus/' ':!scripts/moved-sources.tsv' \
			':!scripts/check-path-redundancy.py' ':!scripts/check-no-v6.sh' \
			"${pending_explain[@]}" || [[ $? == 1 ]]
	} | hits
)

if [[ -n $violations ]]; then
	printf '%s\n%s\n' 'Replace legacy v6 engine names with their current feature names:' "$violations" >&2
	exit 1
fi

echo 'check-no-v6: no legacy engine names in tracked files'
