#!/usr/bin/env bash
set -euo pipefail

hits() {
	LC_ALL=C perl -ne '
		my ($path, $line, $text) = split /\0/, $_, 3;
		my $candidate = $text;
		$path = "src/$1" if $path =~ m{^test/mem/owners\.tsv(?:\.d/|$)} && $text =~ /^([^\t]+)\t/;
		$candidate =~ s/\bipv6\b|v[16][0-9]|\@v[16]\b|\bv[16]\.[0-9]|\bv5_to_v6\b/ /ig;
		$candidate =~ s/\b(?:PG_FUNCTION_INFO_V1|preagg_v1|baseline\s+v1)\b/ /ig;
		$candidate =~ s/\bdir_v1\b/ /g if $path =~ m{^(?:src/col/f2/l0|test/unit/col/f2)/shard_dir\.[ch]$};
		$candidate =~ s/\b(?:SIFT_TID_HASH_(?:VER_V1|V1_LOAD)|hits_v1)\b/ /g if $path =~ m{^src/col/f2/tid/hash\.[ch]$};
		$candidate =~ s/\bper_new_row_cpu_trigger_v1\b/ /g if $path eq "bench/steps/perf_gate/measure.py";
		$candidate =~ s{\bpostgresql\.cnpg\.io/v1\b}{ }g;
		my $format1 = qr{
			(?:^|[^[:alnum:]])v1_ | _v1\b | _v1_ | /v1(?:/|$) | \bv1/
			| (?i:\b(?:sift|engine|format[ -]?1|format)\s+v1\b|\.name\s*=\s*"v1")
		}ix;
		print "$path:$line:$text" if $candidate =~ /v6|aggkern6/i || $candidate =~ $format1
			|| $candidate =~ /\b(?:V1[A-Z]|Sift\w*V1|SV1[A-Z])/
			|| $line eq "path" && $candidate =~ m{(?:^|/)v1(?:\.|$)}i;
	'
}

if [[ ${1:-} == --selftest ]]; then
	bad=(sift_v6_foo SiftAggV6 SV6_MAX read_v6_scan F2V6 V6State V6Src v6 aggkern6 vk_v6 olap_v6_ops 'ipv6 sift_v6_foo'
		sift_col_v1_ops SIFT_FMT_V1 SiftColV1Rel V1State SV1O_EQ v1_engine col/v1/a.c 'table/v1' 'sift v1' 'preagg_v1 sift_v1_foo')
	good=(ipv6 v64 actions/checkout@v6 v6.0.0 v5_to_v6 actions/upload@v1 v1.0.0 v10 v11
		preagg_v1 preagg_v2 point_v2 PG_FUNCTION_INFO_V1 'baseline v1' 'a->v1' 'SELECT v1 FROM data' 'apiVersion: postgresql.cnpg.io/v1')
	actual=$(printf 'fixture\x001\x00%s\n' "${bad[@]}" "${good[@]}" | hits)
	expected=$(printf 'fixture:1:%s\n' "${bad[@]}")
	[[ $actual == "$expected" ]] || { printf 'no-version-name: selftest failed\n%s\n' "$actual" >&2; exit 1; }
	ledger=$(printf 'test/mem/owners.tsv\x001\x00%s\tloop\thits_v1\n' col/f2/tid/hash.c col/cluster.c | hits)
	[[ $ledger == $'src/col/cluster.c:1:col/cluster.c\tloop\thits_v1' ]] || exit 1
	echo 'no-version-name: selftest passed'
	exit
fi

cd "$(dirname "$0")/../.."
scope=(. ':!CHANGELOG.md' ':!docs/releases/' ':!bench/baselines/' ':!bench/test/records_samples/'
	':!scripts/ci/moved-sources.tsv' ':!scripts/check/no-version-name.sh')
violations=$(
	{
		git ls-files -z -- "${scope[@]}" | LC_ALL=C perl -0ne 'chomp; print "$_\0path\0$_\n" if /v1/i'
		LC_ALL=C git grep --no-color -IinzE 'v1|v6|aggkern6' -- "${scope[@]}" \
			':!scripts/check/path-redundancy.py' || [[ $? == 1 ]]
	} | hits
)

if [[ -n $violations ]]; then
	printf '%s\n%s\n' 'Replace legacy v1 and v6 engine names with their current feature names:' "$violations" >&2
	exit 1
fi

echo 'no-version-name: no legacy engine names in tracked files'
