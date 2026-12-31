#!/usr/bin/env bash
# Compute the PostgreSQL build/test/cassert matrices for .github/workflows/ci.yml.
# Reads the scope outputs from environment variables and writes GitHub outputs to GITHUB_OUTPUT (or stdout with --json).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)

build_matrix() {
	jq -nc \
		--arg compat "${COMPAT:-}" --arg compat17 "${COMPAT17:-}" --arg compatarm "${COMPATARM:-}" --arg compatpush "${COMPATPUSH:-}" \
		--argjson n "${NSHARDS:-1}" --arg cipr "${CIPR:-false}" --arg cassert "${CASSERT:-false}" --arg cassertjobs "${CASSERTJOBS:-}" \
		--arg label "${LABEL_ASSERTIONS:-false}" --arg pg "${PG:-false}" --arg fastpg "${FASTPG:-false}" --arg f1 "${F1:-false}" \
		--arg jobs "${JOBS:-}" --arg fast "${FAST:-}" --arg fastjobs "${FASTJOBS:-}" --arg event "${EVENT:-workflow_dispatch}" \
		--arg scope "${SCOPE:-full}" --arg versions "${VERSIONS:-}" --arg formats "${FORMATS:-2 1}" --arg only "${ONLY:-}" --arg arm "${ARM:-true}" '
		def runs($pgs; $m; $rest): [range(1; $m + 1) as $s | ({pg: $pgs, shard: $s, n: $m, tier: "quick"} + $rest)];
		(if $only != "" then
			[($formats | split(" ")[] | select(length > 0) | tonumber)] as $fmts |
			{tests: ([($versions | split(" ")[] | select(length > 0) | tonumber) as $v | $fmts[] as $f | {pg: $v, shard: 1, n: 1, tier: "fast", jobs: ".", only: $only, format: $f, long: true}]
				+ [$fmts[] as $f | {pg: 18, arm: true, shard: 1, n: 1, tier: "fast", jobs: ".", only: $only, format: $f, long: true}]), cassert: []}
		elif $event == "pull_request" then
			{tests: ((if $fastpg == "true" then ([{pg: 18, arm: false}] + (if $cipr == "true" then [{pg: 18, arm: true}, {pg: 17}, {pg: 19}] else [] end)) | map({shard: 1, n: 1, tier: "fast", jobs: $fastjobs, only: $fast, format: 2} + .) else [] end)
				+ (if $fastpg == "true" and $f1 == "true" then [{pg: 18, shard: 1, n: 1, tier: "fast", jobs: $fastjobs, only: $fast, format: 1}] else [] end)),
			 cassert: (if $cassert == "true" or $label == "true" then [{pg: 18, shard: 1, n: 1, tier: "quick", jobs: $cassertjobs, format: 2}] else [] end)}
		else
			($event == "workflow_dispatch" and $scope == "full") as $full_dispatch |
			(if $full_dispatch then $jobs else $compatpush end) as $cjobs |
			{tests: (if $pg == "true" then
					runs(18; (if $n > 1 then 6 else $n end); {jobs: $jobs, format: 2})
					+ (if $f1 == "true" then runs(18; (if $n > 1 then 3 else 1 end); {jobs: $jobs, format: 1}) else [] end)
					+ (if $full_dispatch or $compatpush != "^$" then
							runs(17; 2; {jobs: $cjobs, only: $compat17, format: 2})
							+ runs(19; 2; {jobs: $cjobs, only: $compat, format: 2})
							+ runs(18; 2; {jobs: $cjobs, only: $compatarm, arm: true, format: 2})
						else [] end) else [] end),
			 cassert: (if $pg == "true" then runs(18; 2; {jobs: $cassertjobs, format: 2}) + (if $f1 == "true" then runs(18; 1; {jobs: $cassertjobs, format: 1}) else [] end) else [] end)}
		end)
		| def keep: select(($versions == "" or ((.pg | tostring) as $p | ($versions | split(" ") | index($p)) != null)) and ((.format | tostring) as $f | ($formats | split(" ") | index($f)) != null));
		.tests |= (map(keep | select($arm != "false" or (.arm | not))) | map(. + {bin: ("pg\(.pg)-\(if .arm then "arm64" else "x86_64" end)")}))
		| .cassert |= map(keep)
		# a test with a format of its own runs in the shards of that format, when the run has shards of both formats on the same tests
		# half of the PostgreSQL 18 x86 quick shards (even shards) run with shared_preload_libraries = 'pg_sift' (SIFT_PG_PRELOAD=1)
		| def x86: .pg == 18 and .tier == "quick" and (.arm | not); def both: map(select(x86) | .format) | unique | length == 2;
		.tests |= (both as $b | map(. + {both: ($b and x86), preload: (x86 and .n > 1 and (.shard % 2 == 0))})) | .cassert |= (both as $b | map(. + {both: $b}))'
}

if [[ ${1:-} == --json ]]; then
	build_matrix
	exit 0
fi

if [[ ${1:-} == --selftest ]]; then
	got=$(ONLY='^coverage$' VERSIONS='17 18' FORMATS='1' ARM=true build_matrix | jq -c '[.tests[] | [.pg, (.arm // false), .format]] | sort')
	[[ $got == '[[17,false,1],[18,false,1],[18,true,1]]' ]] || { echo "matrix selftest: only formats=1 mismatch: $got" >&2; exit 1; }
	got=$(ONLY='^coverage$' VERSIONS='18' FORMATS='2 1' ARM=true build_matrix | jq -c '[.tests[] | [.pg, (.arm // false), .format]] | sort')
	[[ $got == '[[18,false,1],[18,false,2],[18,true,1],[18,true,2]]' ]] || { echo "matrix selftest: only formats='2 1' mismatch: $got" >&2; exit 1; }
	flags() { build_matrix | jq -c '[(.tests, .cassert)[] | [.pg, (.arm // false), .format, .both]] | unique'; }
	got=$(EVENT=push PG=true F1=true NSHARDS=3 COMPATPUSH=. flags)
	[[ $got == '[[17,false,2,false],[18,false,1,true],[18,false,2,true],[18,true,2,false],[19,false,2,false]]' ]] || { echo "matrix selftest: a push with both formats: $got" >&2; exit 1; }
	got=$(EVENT=push PG=true F1=false NSHARDS=3 COMPATPUSH='^$' flags)$(EVENT=pull_request FASTPG=true F1=true CASSERT=true flags)
	[[ $got != *true]* ]] || { echo "matrix selftest: a run without a full set of shards of each format leaves tests to the other one: $got" >&2; exit 1; }
	got=$(EVENT=push PG=true F1=true NSHARDS=3 COMPATPUSH=. build_matrix | jq -c '[.tests[] | select(.preload) | [.pg, (.arm // false), .format, .shard, .n]]')
	[[ $got == '[[18,false,2,2,6],[18,false,2,4,6],[18,false,2,6,6],[18,false,1,2,3]]' ]] || { echo "matrix selftest: preload shards mismatch: $got" >&2; exit 1; }
	got=$(EVENT=pull_request FASTPG=true F1=true CASSERT=true build_matrix | jq -c '[.tests[] | select(.preload)]')
	[[ $got == '[]' ]] || { echo "matrix selftest: pull_request fast tier must not set preload: $got" >&2; exit 1; }
	echo "matrix selftest: ok"
	exit 0
fi

m=$(build_matrix)
# TURNS: the plan of scripts/ci/turns.py. The shards of the other versions report the tests that passed, and run only the regression tests of the plan unless it takes all
[[ -z ${TURNS:-} ]] || m=$(jq -c --slurpfile plan "$TURNS" '.tests |= map(if $plan[0][.bin] then . + {turns: true} + (if $plan[0][.bin].turn > 0 then {sql: ($plan[0][.bin].tests | join(" "))} else {} end) else . end)' <<<"$m")
echo "matrix=$(jq -c .tests <<<"$m")" | tee -a "$GITHUB_OUTPUT"
echo "cassert=$(jq -c .cassert <<<"$m")" | tee -a "$GITHUB_OUTPUT"
sb_jobs=$(git -C "$REPO" grep -l 'scaling-gate\.sh' -- 'test/t/*.sh' | sed -e 's|^test/t/|tap-shell-|' -e 's|\.sh$||' | paste -sd '|')
sb8=false
previous=() fuzz=() release=()
while IFS= read -r entry; do
	bin=$(jq -r .bin <<<"$entry")
	pg=$(jq -r .pg <<<"$entry")
	flavour=$pg
	[[ $bin != *-arm64 ]] || flavour=arm
	plan=$(FLAVOUR="$flavour" SIFT_CI_PG_MAJOR="$pg" SIFT_CI_SHARD=1/1 SIFT_CI_SKIP='^hardened$' \
		SIFT_PREBUILT_RELEASE=/stage/release SIFT_FORMAT=$(jq -r .format <<<"$entry") \
		SIFT_CI_AFFECTED=$(jq -r '.jobs // ""' <<<"$entry") SIFT_CI_JOBS=$(jq -r '.only // ""' <<<"$entry") "$REPO/scripts/ci.sh" --plan)
	if [[ $bin == pg18-x86_64 ]] && grep -Eq "^($sb_jobs) " <<<"$plan"; then sb8=true; fi
	if grep -Eq '^tap-shell-(compat/pg_upgrade/basic|col/f2/pg_upgrade) ' <<<"$plan"; then previous+=("$bin"); fi
	if grep -q '^fuzz ' <<<"$plan"; then fuzz+=("$bin"); fi
	if grep -Eq '^(release-library-regress|fast-gate-release|perf-gate-)' <<<"$plan"; then release+=("$bin"); fi
done < <(jq -c '.tests | map(select(.pg > 17) | {bin, pg, format, jobs, only}) | unique[]' <<<"$m")
images=$("$REPO/scripts/ci/image.sh" probe 17 18 19)
echo "images=$images" | tee -a "$GITHUB_OUTPUT"
pg_entries=$(jq -c --argjson img "$images" --argjson sb8 "$sb8" --arg previous "${previous[*]-}" --arg fuzz "${fuzz[*]-}" --arg release "${release[*]-}" '
	([.tests[].bin] | unique) as $bins |
	[.tests | group_by(.bin)[] | .[0].bin as $bin | .[0].pg as $pg | (.[0].arm // false) as $arm |
		("pg\($pg - 1)-x86_64") as $pbin |
		(($previous | split(" ") | index($bin)) != null) as $need_prev |
		($need_prev and ($arm | not) and ($bins | index($pbin) != null)) as $reuse_prev |
		(($release | split(" ") | index($bin)) != null) as $need_release |
		($sb8 and $bin == "pg18-x86_64") as $need_sb8 | {image: $img["\($pg)"]} as $i |
		{pg: $pg, arm: $arm, bin: $bin, tests: map(. + $i),
		 prev_bin: (if $reuse_prev then $pbin else "" end),
		 builds: ([{name: "testing", flavors: "testing"}]
			+ (if $fuzz | split(" ") | index($bin) then [{name: "fuzz", flavors: "fuzz"}] else [] end)
			+ (if $need_release then [{name: "release", flavors: "release"}] else [] end)
			+ (if $need_sb8 then [{name: "sb8", flavors: "sb8"}] else [] end)
			+ (if $need_prev and ($reuse_prev | not) then [{name: "prev-pg", flavors: "testing", pg: ($pg - 1)}] else [] end) | map(. + $i))}]' <<<"$m")
jq -r '
	def by_bin($b): (map(select(.bin == $b)) | .[0]) // {builds: [], tests: [], prev_bin: ""};
	by_bin("pg17-x86_64") as $p17 |
	by_bin("pg18-x86_64") as $p18 |
	by_bin("pg19-x86_64") as $p19 |
	by_bin("pg18-arm64") as $parm |
	($p18.prev_bin != "") as $u18 |
	"pg17_builds=" + ($p17.builds | tojson),
	"pg17_tests=" + ($p17.tests | tojson),
	"pg18_builds=" + ($p18.builds | tojson),
	"pg18_tests=" + (if $u18 then [$p18.tests[] | select(.format != 2 or .shard != 1)
		| if .format == 2 then . + {disp_shard: (.shard - 1), disp_n: (.n - 1)} else . end] else $p18.tests end | tojson),
	"pg18_upgrade=" + (if $u18 then [$p18.tests[] | select(.format == 2 and .shard == 1) | . + {disp_n: 1}] else [] end | tojson),
	"pg19_builds=" + ($p19.builds | tojson),
	"pg19_tests=" + ($p19.tests | tojson),
	"pg19_prev=" + $p19.prev_bin,
	"pg_arm_builds=" + ($parm.builds | tojson),
	"pg_arm_tests=" + ($parm.tests | tojson)
' <<<"$pg_entries" | tee -a "$GITHUB_OUTPUT"
