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
		--arg proof "${PROOF:-false}" --arg proof_survivors "${PROOF_SURVIVORS:-}" --arg proof_f1 "${PROOF_F1:-false}" \
		--arg jobs "${JOBS:-}" --arg fast "${FAST:-}" --arg fastjobs "${FASTJOBS:-}" --arg event "${EVENT:-workflow_dispatch}" \
		--arg scope "${SCOPE:-full}" --arg versions "${VERSIONS:-}" --arg formats "${FORMATS:-2 1}" --arg only "${ONLY:-}" --arg arm "${ARM:-true}" '
		def runs($pgs; $m; $rest): [range(1; $m + 1) as $s | ({pg: $pgs, shard: $s, n: $m, tier: "quick"} + $rest)];
		(if $only != "" then
			[($formats | split(" ")[] | select(length > 0) | tonumber)] as $fmts |
			{tests: ([($versions | split(" ")[] | select(length > 0) | tonumber) as $v | $fmts[] as $f | {pg: $v, shard: 1, n: 1, tier: "fast", jobs: ".", only: $only, format: $f, long: true}]
				+ [$fmts[] as $f | {pg: 18, arm: true, shard: 1, n: 1, tier: "fast", jobs: ".", only: $only, format: $f, long: true}]), cassert: []}
		elif $event == "pull_request" then
			($fastpg == "true" or ($proof == "true" and $proof_survivors != "")) as $run_pr_pg |
			(if $fastpg == "true" and $proof_survivors != "" then ($fast + "|" + $proof_survivors) elif $fastpg == "true" then $fast else $proof_survivors end) as $pr_only |
			(if $fastpg == "true" then $fastjobs else "." end) as $pr_jobs |
			($f1 == "true" or $proof_f1 == "true") as $run_f1 |
			{tests: ((if $run_pr_pg then ([{pg: 18, arm: false}] + (if $cipr == "true" then [{pg: 18, arm: true}, {pg: 17}, {pg: 19}] else [] end)) | map({shard: 1, n: 1, tier: "fast", jobs: $pr_jobs, only: $pr_only, format: 2} + .) else [] end)
				+ (if $run_pr_pg and $run_f1 then [{pg: 18, shard: 1, n: 1, tier: "fast", jobs: $pr_jobs, only: $pr_only, format: 1}] else [] end)),
			 cassert: (if $cassert == "true" or $label == "true" then [{pg: 18, shard: 1, n: 1, tier: "quick", jobs: $cassertjobs, format: 2}] else [] end)}
		else
			($event == "workflow_dispatch" and $scope == "full") as $full_dispatch |
			(if $full_dispatch then $jobs else $compatpush end) as $cjobs |
			($pg == "true" or ($proof == "true" and $proof_survivors != "")) as $run_pg |
			($f1 == "true" or $proof_f1 == "true") as $run_f1 |
			(if $pg == "true" then $jobs else $proof_survivors end) as $eff_jobs |
			{tests: (if $run_pg then
					runs(18; (if $n > 1 then 6 else $n end); {jobs: $eff_jobs, format: 2})
					+ (if $run_f1 then runs(18; (if $n > 1 then 3 else 1 end); {jobs: $eff_jobs, format: 1}) else [] end)
					+ (if $full_dispatch or $compatpush != "^$" then
							runs(17; 2; {jobs: $cjobs, only: $compat17, format: 2})
							+ runs(19; 2; {jobs: $cjobs, only: $compat, format: 2})
							+ runs(18; 2; {jobs: $cjobs, only: $compatarm, arm: true, format: 2})
						else [] end) else [] end),
			 cassert: (if $pg == "true" then runs(18; 3; {jobs: $cassertjobs, format: 2}) + (if $run_f1 then runs(18; 2; {jobs: $cassertjobs, format: 1}) else [] end) else [] end)}
		end)
		| def keep: select(($versions == "" or ((.pg | tostring) as $p | ($versions | split(" ") | index($p)) != null)) and ((.format | tostring) as $f | ($formats | split(" ") | index($f)) != null));
		.tests |= (map(keep | select($arm != "false" or (.arm | not))) | map(. + {bin: ("pg\(.pg)-\(if .arm then "arm64" else "x86_64" end)")}))
		| .cassert |= map(keep)'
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
	got=$(EVENT=pull_request FASTPG=false F1=false PROOF=true PROOF_SURVIVORS='^(installcheck-agg/surv)$' PROOF_F1=true FORMATS='2 1' build_matrix | jq -c '[.tests[] | [.pg, .format, .only]] | sort')
	[[ $got == '[[18,1,"^(installcheck-agg/surv)$"],[18,2,"^(installcheck-agg/surv)$"]]' ]] || { echo "matrix selftest: proof PR routing mismatch: $got" >&2; exit 1; }
	echo "matrix selftest: ok"
	exit 0
fi

m=$(build_matrix)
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
			+ (if $need_release then [{name: "release", flavors: (if $need_sb8 then "release sb8" else "release" end)}]
				 elif $need_sb8 then [{name: "sb8", flavors: "sb8"}] else [] end)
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
