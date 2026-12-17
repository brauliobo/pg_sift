#!/usr/bin/env bash
# Reject prompt, request, ticket, wave, release-candidate, and work-tracking labels
# in tracked file names and source/test identifiers.
#
#   scripts/check/no-prompt-name.sh [--selftest]
set -euo pipefail

path_hits() {
	LC_ALL=C perl -ne '
		chomp;
		my $path = $_;
		next if $path =~ m{^test/fixtures/pag2/rc[78]_.*\.pag2$};
		(my $base = $path) =~ s{.*/}{};
		(my $stem = $base) =~ s{\.[^.]+$}{};
		my $bad = qr{
			(?:^|[_-])(?:
				sota
				| rc\d+
				| wave\d*
				| wave_[a-z]\d*
				| audit_wave
				| w\d+_(?:p\d+|t\d+[a-z]?|[a-z]\d+|bench)
				| analytics_(?:\d+[a-z]?\d*|r\d+|t\d+[a-z]?|fix_[a-z0-9]+|micro_[a-z0-9]+)
				| spec\d+
				| s\d{2,3}
				| ws\d+
				| r\d+
				| q\d+[a-z]
				| track\d+
				| track_[a-z]
				| fix_g\d+
				| cifix
				| blitz
				| mopup
				| bench32
				| phase\d+
				| next\d*
			)(?:$|[_-])
		}ix;
		# Allow genuine domain terms: phase1/phase2 (build barrier), s3 (object storage), r1/r2 only if not prefix
		my $cand = $stem;
		$cand =~ s/(?:^|_)s3(?:_|$)/_/ig;
		$cand =~ s/(?:^|_)p[01](?:_|$)/_/ig;
		print "$path:path:$base\n" if $cand =~ $bad;
	'
}

content_hits() {
	LC_ALL=C perl -ne '
		my ($path, $line, $text) = split /\0/, $_, 3;
		my $cand = $text;
		# Genuine domain allow-list: binary wire-format compatibility for 6.0.0rc1..rc8 / rc12
		if ($path =~ m{^src/(?:col/f2/preagg/v2(?:_compat)?\.h|core/f2/meta\.h|bm25/segment/sql\.c)$}) {
			$cand =~ s/\b(?:SIFT_PAG_WIRE_LEGACY_RC8|RC\d+(?:\.\.RC\d+)?|rc8)\b/ /g;
		}
		# Genuine domain allow-list: spec0 (ScopeSpec*), spec64 (uint64 spec key), multi_wave / waves (I/O waves)
		$cand =~ s/\b(?:spec0|spec1|spec2|spec32|spec64(?:_out)?|multi_wave|waves(?:_col(?:_\d+)?)?)\b/ /ig;
		my $bad = qr{
			\b(?:
				sota(?:_[a-z0-9_]+)?
				| rc\d+_[a-z0-9_]+
				| wave[_\s-]?(?:\d+|[a-z]\b)
				| w(?:8|9|10)_[a-z0-9_]+
				| spec\s+\d{2,3}
				| S\d{2,3}-\d{2}
				| WS-\d+
				| cifix(?:_[a-z0-9_]+)?
				| fix_g\d+(?:_[a-z0-9_]+)?
				| blitz(?:_[a-z0-9_]+)?
				| mopup(?:_[a-z0-9_]+)?
				| bench32(?:_[a-z0-9_]+)?
			)\b
		}ix;
		print "$path:$line:$text" if $cand =~ $bad;
	'
}

if [[ ${1:-} == --selftest ]]; then
	bad_paths=(
		test/t/agg/sota_plan_latency.sh
		test/sql/agg/rc9_agg_cost_selection.sql
		test/sql/agg/perf_wave8_01_hybrid_preagg.sql
		test/sql/agg/w9_t1a_binding_reuse.sql
		test/sql/agg/w10_a1_preagg_core.sql
		test/sql/agg/analytics_10b1_par_preagg.sql
		test/sql/agg/analytics_fix_g2.sql
		test/sql/core/f2/r4_fsm_release_guard.sql
		test/sql/agg/plan/q1c_partition_planning.sql
		test/sql/agg/plan/track4_filters.sql
		test/t/maint/phase4.sh
		scripts/load/suites/workloads_next.py
		test/sql/agg/cifix_planner.sql
		test/sql/agg/bench32_smoke.sql
	)
	good_paths=(
		test/t/agg/planner_warm_latency.sh
		test/sql/agg/cost_selection_paths.sql
		test/t/col/f2/tier_s3_faults.sh
		test/t/col/f2/derived_delayed_p0.sh
		test/t/maint/derived_p0_priority.sh
		src/col/f2/build/p1_codecs.c
		test/fixtures/pag2/rc8_v2_1cube_16dims.pag2
		test/sql/col/f2/f24_wire_compat.sql
		test/sql/agg/scope/in5_parity.sql
	)
	actual=$(printf '%s\n' "${bad_paths[@]}" "${good_paths[@]}" | path_hits)
	expected=$(for p in "${bad_paths[@]}"; do printf '%s:path:%s\n' "$p" "${p##*/}"; done)
	[[ $actual == "$expected" ]] || { printf 'no-prompt-name: path selftest failed\n%s\n' "$actual" >&2; exit 1; }

	bad_content=(
		'fixture\0001\000/* Spec 111 S111-06 */'
		'fixture\0002\000int sota_plan(void);'
		'fixture\0003\000/* Wave 8 fix */'
		'fixture\0004\000int rc9_helper(void);'
		'fixture\0005\000/* WS-12 */'
	)
	good_content=(
		'src/col/f2/preagg/v2.h\0001\000SIFT_PAG_WIRE_LEGACY_RC8, /* RC8 */'
		'src/col/f2/journal.h\0002\000uint64 spec64;'
		'src/col/f2/agg/scope/run.c\0003\000ScopeSpec *spec0 = st->spec;'
		'src/core/reader.c\0004\000multi_wave(r);'
	)
	actual_c=$(for x in "${bad_content[@]}" "${good_content[@]}"; do printf "$x\n"; done | content_hits)
	expected_c=$(for x in "${bad_content[@]}"; do printf "$x\n" | perl -ne 'my ($p,$l,$t)=split/\0/,$_,3; print "$p:$l:$t"'; done)
	[[ $actual_c == "$expected_c" ]] || { printf 'no-prompt-name: content selftest failed\n%s\n' "$actual_c" >&2; exit 1; }

	echo 'no-prompt-name: selftest passed'
	exit 0
fi

cd "$(dirname "$0")/../.."
path_scope=(test src sql scripts ':!scripts/check/no-prompt-name.sh' ':!scripts/ci/moved-sources.tsv')
content_scope=(src sql test/common ':!scripts/check/no-prompt-name.sh')

v_paths=$(git ls-files -- "${path_scope[@]}" | path_hits || true)
v_content=$(
	{ LC_ALL=C git grep --no-color -IinzE 'sota|rc[0-9]+_|wave[ _-]?([0-9]+|[a-z]\b)|w(8|9|10)_|spec [0-9]{2,3}|S[0-9]{2,3}-[0-9]{2}|WS-[0-9]+|cifix|fix_g[0-9]+|blitz|mopup|bench32' -- "${content_scope[@]}" || [[ $? == 1 ]]; } | content_hits || true
)

violations=""
[[ -z $v_paths ]] || violations+="$v_paths"$'\n'
[[ -z $v_content ]] || violations+="$v_content"$'\n'

if [[ -n $violations ]]; then
	printf '%s\n%s' 'Name tests, files, helpers and case labels after the behavior they cover, never after the request, prompt, ticket or work-tracking label that produced them:' "$violations" >&2
	exit 1
fi

echo 'no-prompt-name: no prompt or work-tracking labels in tracked files'
