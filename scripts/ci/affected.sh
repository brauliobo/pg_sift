# shellcheck shell=bash
# The files a change touched, mapped to the jobs it can break: `affected`, `--areas-regex`, the focus tokens and the assertions family.
# The CI workflow and `affected` share scripts/ci/areas.tsv through it; it never starts a suite. Sourced by scripts/ci.sh; not a script of its own.
# ---------- scripts/ci/areas.tsv: the files a change touched -> the jobs it can break (the CI workflow and `affected` share it)
source "$REPO/scripts/ci/areas.sh"
source "$REPO/scripts/ci/focus.sh"
# tests DIR SUFFIX: the names of the files test/DIR/**/*SUFFIX (the path under test/DIR without the suffix), in byte order; the jobs, the weights and `affected` name tests so
tests() { (cd "$REPO/test/$1" && find . -name "*$2" | sed "s|^\./||; s|$2\$||" | LC_ALL=C sort); }
areas_load "$REPO/scripts/ci/areas.tsv"
# Static map API, also used by parity fixtures; never starts a suite.
if [[ $MODE == --areas-regex ]]; then
	areas_load "$2"
	areas_regex "${@:3}"
	exit
fi
# --github prints the outputs of the workflow: jobs (the regex), the flags of its other jobs, nshards (a long queue is cut in three), full (it is all of it)
# focus_regex TOKEN...: the jobs of `affected --focus`. A token is FILE or FILE:FUNCTION (FUNCTION * : a change outside any function); the regression tests that
# execute the function (scripts/focus/NAME.tsv, made by scripts/ci/focus-gen.sh), the tests of the area for a function every test executes (the =hot row) and for a
# change outside functions, scripts/ci/areas.tsv as ever for the other files. A function no row has is new or run by no test: its callers are the other tokens.
focus_regex() {
	local t f rest=() star=() sel names
	for t; do
		f=${t%%:*}
		[[ $f =~ ^(src/(agg|col|table|bm25)|postgres)/(.+/)?[^/]+\.[ch]$ ]] || { rest+=("$f"); continue; }
		[[ $t != *:'*' ]] || star+=("$f")
	done
	sel=$(focus_select "$@")
	names=$(sed -n 's/^T //p' <<<"$sel" | paste -sd'|' -)
	star+=($(sed -n 's/^H //p' <<<"$sel" | sort -u))
	{ echo '^(coverage|isolation-emulated)$'
	  [[ -z $names ]] || echo "^installcheck-($names)\$"
	  (( ! ${#star[@]} )) || areas_fast_regex ${star[@]+"${star[@]}"}
	  (( ! ${#rest[@]} )) || areas_regex ${rest[@]+"${rest[@]}"}
	} | paste -sd'|' -
}
# The assertions family of a pull request (the `cassert` output of `affected --github`, run on the PostgreSQL 18 built with --enable-cassert): a change of a source that starts
# workers or handles snapshots or executor hooks (ASSERT_MARK, read from the file: no list to keep) runs the regression tests that run those paths. The `assertions` label
# of a pull request runs the family for any change. A change reached the tip with green fast checks and failed an Assert of the server (GetActiveSnapshot) in a worker.
# The family is one shard on every event: the tests that run workers or take snapshots, and the planner tests (cte, cost, scope, lateral, subplan, placeholder) whose asserts
# (a foreach_node cast of the wrong node type) exist only in a server with assertions. The batches are cut to one for each lane (installcheck_batches), so the shard has no straggler.
ASSERT_MARK='RestoreSnapshot|PushActiveSnapshot|GetActiveSnapshot|ParallelWorkerMain|InitializeParallelDSM|shm_toc_|CreateQueryDesc|ExecutorStart_hook|foreach_node|castNode|create_upper_paths_hook|sift_agg_upper_paths'
ASSERT_JOBS='^(installcheck-(agg/cte/.*|agg/hybrid/.*|agg/par/.*|agg/plan/.*|bm25/parallel/.*|agg/array/image_cost|agg/direct_combo_cost|agg/distinct/parallel|agg/empty_scope|agg/filter_hashed_subplan_price|agg/flat_rewrites_consolidated|agg/flat_rewrites_consolidated_2|agg/full_join_placeholder|agg/fuse/subplan_key|agg/hash_agg_cost|agg/in_keys_cost|agg/in_list_cost|agg/join/flip_probe_consolidated|agg/jsonb/parallel|agg/jsonb/typeof_parallel|agg/key/entries_cost|agg/lateral_flatten_f2|agg/left_lateral|agg/lookup/read_cost|agg/lookup/shared|agg/narrow_scope|agg/natural_cost|agg/nested_ctes|agg/output_subplan|agg/part/open_cost|agg/part/parity|agg/part/placeholder|agg/preagg/elem_parallel|agg/rows_parallel|agg/scope/cost|agg/scope/overlay_parity|agg/scoped_lookup_cost|agg/statement_cte_children|agg/strict_placeholders|agg/subplan_lookup_cost|agg/subplan_lut|agg/text_absent_cost|agg/two_level_cell_qual|agg/two_level_rows_consolidated|agg/two_level_rows_consolidated_2|agg/unkeyed_json_cost|agg/unused_lateral|agg/vet_dirty_cost|agg/wide/numeric_cost|agg/wildcard_key_cost|agg/window/topn_consolidated|agg/zone/cost|col/dirty_recheck_parallel|col/f2/agg_live|col/f2/build_regress|col/f2/hybrid_join_regress|col/f2/maint_regress|col/f2/parallel_conc|col/f2/partitioned_agg|col/f2/perf_build_stage|col/f2/perf_scope_build_refresh|col/f2/query_regress|col/f2/scope_live|col/f2/scope_regress|col/f2/stream_tranche_regress|col/index/parallel|col/proj/analytics_parity|col/scope/parallel|col/topn/parallel|col/topn/rescan_keep|col/vacuum/parallel_baseline|col/vacuum/parallel_keys|table/f2/plans)|fast-gate-assert(-[0-9]+)?$)'
# the tests the assertions build leaves to the other builds: the server releases each catalog entry at its last unpin (CATCACHE_FORCE_RELEASE), which makes every planning and every
# jsonb_build_object call 40 to 100 times slower, and they plan hundreds of generated statements or load 100,000 documents. Two of them took 557 to 729 s (run 40193282663) and the
# six others 122 to 249 s there, 3 to 26 s everywhere else; the planner paths they reach stay in the family through the tests beside them (agg_cte_inline_upper, agg_cte_hoist...)
ASSERT_SKIP='^installcheck-(agg/cte/inline_band|agg/cte/inline_rows|agg/cte/scope_lineage|agg/flat_rewrites_consolidated|agg/flat_rewrites_consolidated_2|agg/join/flip_probe_consolidated|agg/natural_cost|agg/two_level_rows_consolidated_2)$'
# the Format 1 lane: the fast gate on Format 1 and the upgrade tests of the v5 formats (SIFT_CI_JOBS='$COMPAT_F1_JOBS' runs just those)
COMPAT_F1_JOBS='^(compat-f1-fast-gate|tap-(compat/v51_full)|tap-(compat/dump_restore_tablespace))$'
# What a dispatch runs on the compatibility entries (PostgreSQL 17, PostgreSQL 19, AArch64): full regression SQL plus what depends on the major or architecture
# (the isolation specs, the crash, standby and upgrade tests, the corpus, the plan bands and the pushdown differential). On regular pushes, compat_jobs_push
# narrows the SQL to the high-signal version/arch/planner-hook/SIMD/DDL/storage subset while keeping every non-SQL compat job. The fuzzers, soaks and slopes run on PostgreSQL 18 x86.
COMPAT_NON_SQL='isolation-[0-9]+|isolation-emulated|tap-(bm25/crash|bm25/parallel_crash|bm25/standby|bm25/wal_minimal|col/f2/minimal_wal|col/f2/wal|compat/v51_full|compat/dump_restore_tablespace|table/basic|table/logical)|tap-shell-(bm25/index/build_crash|bm25/store/crash|bm25/store/replica|col/crash_matrix|col/f2/pg_upgrade|col/index_crash|col/index_replica|compat/pg_upgrade/basic|core/leakcheck_gate|core/replication|core/storage_bpr|fault/matrix-smoke-[12]|maint/standby|table/load_workers|table/replica_mixed)|plan-gate(-table)?|difftest-col(-tbl|-selftest)?|isa-baseline|tools-build|simd-level'
COMPAT_JOBS="^(installcheck-|($COMPAT_NON_SQL)\$)"
# the entry of PostgreSQL 19 runs all of it; 17 has no pg_upgrade jobs (they upgrade from the major before 18), and AArch64 no mixed-version replication job, which builds the older release it replicates
# from: only the PostgreSQL 18 x86 entry reads the history of the release tags
COMPAT_JOBS_17=${COMPAT_JOBS/compat\/pg_upgrade\/basic|/} COMPAT_JOBS_17=${COMPAT_JOBS_17/col\/f2\/pg_upgrade|/} COMPAT_JOBS_ARM=${COMPAT_JOBS_17/|table\/replica_mixed)/)}
COMPAT_PUSH_PREFIXES='core/.*|bm25/.*|table/f2/.*|col/f2/.*|agg/plan/.*|agg/par/.*|col/codec/.*'
# version_tests: the regression tests whose text or expected output depends on the version of the server or on the architecture
version_tests() {
	python3 -I "$REPO/scripts/ci/sql-inputs.py" --root "$REPO" --match-regex 'server_version_num|PG1[6789]|pg1[6789]|PG_VERSION|server_version'
	awk -F'\t' '$1 != "removed" && $1 ~ /^test\/expected\/.*_[0-9]+\.out$/ && $3 ~ /(^| )(17|19|18-arm64)( |$)/ {
		sub(/^test\/expected\//, "", $1); sub(/_[0-9]+\.out$/, "", $1); print $1
	}' "$REPO/scripts/check/alternates.allow"
}
# compat_push_sql: ERE over SQL test names (without installcheck-) kept by push-mode compatibility shards
compat_push_sql() {
	local smoke extra
	smoke=${STOCK_SMOKE:-$(sed -n 's/^STOCK_SMOKE="\([^"]*\)".*/\1/p' "$REPO/scripts/ci/weights.sh")}
	extra=$({
		# shellcheck disable=SC2086  # word-split the space-separated test names
		printf '%s\n' $smoke agg/subplan_lut
		version_tests
	} | { grep -vE "^($COMPAT_PUSH_PREFIXES)$" || true; } | LC_ALL=C sort -u | paste -sd'|' -)
	printf '(%s%s)' "$COMPAT_PUSH_PREFIXES" "${extra:+|$extra}"
}
compat_jobs_push() { printf '^(installcheck-%s$|%s)\n' "$(compat_push_sql)" "$COMPAT_NON_SQL"; }
compat_push_affected() {
	local re=$1 push_sql p f match all_ok covered='' sql_parts=() other_parts=() all_sql=() parts=()
	push_sql=$(compat_push_sql)
	[[ $re != . ]] || { printf '^(installcheck-%s$|%s)\n' "$push_sql" "$COMPAT_NON_SQL"; return; }
	mapfile -t all_sql < <(tests sql .sql)
	for p in core bm25 table/f2 col/f2 agg/plan agg/par col/codec; do
		match=0 all_ok=1
		for f in ${all_sql[@]+"${all_sql[@]}"}; do
			[[ $f == "$p/"* ]] || continue
			if [[ installcheck-$f =~ $re ]]; then match=1; else all_ok=0; break; fi
		done
		if (( match && all_ok )); then
			sql_parts+=("$p/.*")
			covered+="${covered:+|}$p/.*"
		fi
	done
	for f in ${all_sql[@]+"${all_sql[@]}"}; do
		[[ -z $covered || ! $f =~ ^($covered)$ ]] || continue
		[[ installcheck-$f =~ ^installcheck-$push_sql$ && installcheck-$f =~ $re ]] && sql_parts+=("$f")
	done
	for f in ${PICK[@]+"${PICK[@]}"}; do
		[[ $f =~ ^($COMPAT_NON_SQL)$ ]] && other_parts+=("$f")
	done
	(( ! ${#sql_parts[@]} )) || parts+=("installcheck-($(printf '%s\n' ${sql_parts[@]+"${sql_parts[@]}"} | paste -sd'|' -))")
	(( ! ${#other_parts[@]} )) || parts+=("$(printf '%s\n' ${other_parts[@]+"${other_parts[@]}"} | paste -sd'|' -)")
	if (( ${#parts[@]} )); then
		printf '^(%s)$\n' "$(printf '%s\n' ${parts[@]+"${parts[@]}"} | paste -sd'|' -)"
	else
		echo '^$'
	fi
}
# tests_of_files: the tests whose own files are on standard input, test/sql/NAME.sql and test/expected/NAME.out or NAME_N.out
tests_of_files() { sed -nE -e 's#^test/sql/(.+)\.sql$#\1#p' -e 's#^test/expected/(.+)_[0-9]\.out$#\1#p' -e 's#^test/expected/(.+)\.out$#\1#p'; }
# regress_within SECS REGEX FILE...: the regression tests REGEX picks and the smoke does not run, the ones FILE... change first, then the cheapest, up to SECS seconds of the tests and
# their setup. The tests that changed since the commit PUSHED run whatever SECS says; the ones left out go to the file REGRESS_LEFT
regress_within() {
	local secs=$1 re=$2 t
	local -A skip=() changed=() pushed=()
	source "$REPO/scripts/ci/weights.sh"
	shift 2
	while IFS= read -r t; do skip[$t]=1; done < <(cat "$REPO/scripts/ci/smoke.txt" "$REPO/scripts/ci/behavior.txt")
	while IFS= read -r t; do changed[$t]=1; done < <(printf '%s\n' "$@" | tests_of_files)
	[[ -z ${PUSHED:-} ]] || while IFS= read -r t; do pushed[$t]=1; done < <(git -C "$REPO" diff --name-only --no-renames "$PUSHED" HEAD | tests_of_files)
	for t in $(tests sql .sql); do
		[[ -n ${skip[$t]:-} || ! ( -v pushed[$t] || installcheck-$t =~ $re ) ]] || printf '%s\t%s\t%s\n' "$(( ${pushed[$t]:-0} ? 0 : ${changed[$t]:-0} ? 1 : 2 ))" "${REGRESS_SECS[$t]:-$REGRESS_TEST_SECS}" "$t"
	done | LC_ALL=C sort -t$'\t' -k1,1n -k2,2n -k3,3 | awk -F'\t' -v secs="$secs" -v setup="$REGRESS_SETUP_SECS" -v left="${REGRESS_LEFT:-/dev/null}" '{ total += $2 + setup } $1 == 0 || total <= secs { print $3; next } { print $3 > left }'
}
if [[ $MODE == affected ]]; then
	shift
	OUT=pick
	FOCUS=
	[[ ${1:-} == --focus ]] && { FOCUS=1; shift; }
	[[ ${1:-} == --list || ${1:-} == --github ]] && { OUT=${1#--}; shift; }
	[[ ${1:-} == --regress ]] && { OUT=regress; SECS=$2; shift 2; }
	BASE=${1:-origin/main}
	if [[ $BASE == all ]]; then RE=. FASTRE=.
	elif [[ $BASE == --files ]]; then   # for tests of the map: the jobs of named files (--focus: FILE:FUNCTION tokens)
		if [[ -n $FOCUS ]]; then RE=$(focus_regex "${@:2}") || exit $?; FASTRE=$RE
		else
			FILES=("${@:2}")
			RE=$(areas_regex "${@:2}") || exit $?
			FASTRE=$(areas_fast_regex "${@:2}") || exit $?
		fi
	else
		MB=$(git -C "$REPO" merge-base "$BASE" HEAD) || exit 1
		# an untracked path no row of the map covers is another lane's scratch (a worktree or a log in a shared tree), not a change of this branch; a tracked file with no row stays an error
		mapfile -t FILES < <(cd "$REPO" && { git diff --name-only --no-renames "$MB"; git ls-files --others --exclude-standard | while IFS= read -r f; do [[ -z $(areas_unmatched "$f") ]] && echo "$f"; done; } | sort -u)
		# a diff of more than SIFT_CI_WIDE_DIFF files (a pull request of a whole release line: 1,841 files) picks every job: the regex of its files is tens of kB and matching it against the
		# names of the jobs, the tests and the fast tier took 146 s on a quiet machine, over the 5 minutes of the `changes` job on a runner
		if (( ${#FILES[@]} > ${SIFT_CI_WIDE_DIFF:-300} )); then RE=. FASTRE=.
		else
			RE=$(areas_regex ${FILES[@]+"${FILES[@]}"}) || exit $?
			FASTRE=$(areas_fast_regex ${FILES[@]+"${FILES[@]}"}) || exit $?
		fi
		if [[ -n $FOCUS && $RE != . ]]; then
			# the functions of the changed files of src/ from the diff (a file with no tokens is new: its callers are the other tokens), the other files as themselves
			mapfile -t TOK < <({ printf '%s\n' ${FILES[@]+"${FILES[@]}"} | grep -Ev '^(src|postgres)/'; focus_tokens "$MB"; } | sort -u)
			RE=$(focus_regex ${TOK[@]+"${TOK[@]}"}) || exit $?
			FASTRE=$RE
		fi
	fi
	if [[ $OUT == regress ]]; then regress_within "$SECS" "$RE" ${FILES[@]+"${FILES[@]}"}; exit; fi
	# the canaries of an area (scripts/perf/gate.py) are a few seconds each: a pull request runs the ones its files are mapped to
	[[ $FASTRE == . ]] || FASTRE+='|^perf-gate-'
	mapfile -t JOBS_ALL < <(env -u SIFT_CI_JOBS -u SIFT_CI_AFFECTED -u SIFT_CI_SHARD SIFT_CI_AFFECTED="$RE" SIFT_CI_PG_MAJOR=18 "$0" --plan quick | cut -d' ' -f1)
	PICK=()
	for f in $(tests sql .sql); do [[ installcheck-$f =~ $RE ]] && { BATCHES=1; break; }; done
	for id in ${JOBS_ALL[@]+"${JOBS_ALL[@]}"}; do [[ $id == installcheck-batch* && -n ${BATCHES:-} || $id =~ $RE ]] && PICK+=("$id"); done
	flag() { [[ gh:$1 =~ $RE ]] && echo true || echo false; }
	cassert=false
	for f in ${FILES[@]+"${FILES[@]}"}; do [[ ($f == postgres/*.c || $f == rust/crates/*.rs) && -f $REPO/$f ]] && grep -qE "$ASSERT_MARK" "$REPO/$f" && { cassert=true; break; }; done
	# the sanitizer jobs of ci.yml (`sanitizers`, ci-san.yml): every C source of the engine, the unit harness and the leak set of the ASan build, and a run of every job
	sanitizers=false
	[[ $RE == . ]] && sanitizers=true
	if [[ $sanitizers != true ]]; then
		for f in ${FILES[@]+"${FILES[@]}"}; do [[ $f =~ ^((include|postgres)/.*\.[ch]|rust/crates/.*\.rs|test/(unit|common)/|scripts/mem/leaks-asan\.(sh|tests)$) ]] && { sanitizers=true; break; }; done
	fi
	# the fast tier of a pull request (SIFT_CI_JOBS): the regression tests, the cheap checks, and the tests the diff itself touches; the rest runs on main
	FAST='^(installcheck-|isolation-emulated$|coverage$|tools-build$|format-isolation$|perf-gate-|f2-perf-gate$|tap-shell-(agg/viability_gate|col/f2/(build_efficiency_gate|concurrent_validation|perf_cic_concurrent|perf_f2_mem_gate|perf_maint_async_storm)|core/storage_bpr)$)'
	declare -A fast_seen=()
	add_fast() { [[ -n ${fast_seen[$1]:-} ]] || { fast_seen[$1]=1; FAST+="|$1"; }; }
	for f in ${FILES[@]+"${FILES[@]}"}; do
		if [[ $f =~ ^test/t/(.+)\.(pl|sh)$ ]]; then add_fast "^tap(-shell)?-${BASH_REMATCH[1]}\$"
		elif [[ $f == test/isolation/* ]]; then add_fast '^isolation-[0-9]+$'
		elif [[ $f == bench/scaling/* || $f == scripts/run/scaling-gate.sh ]]; then add_fast '^tap-shell-core/scaling_slope$'
		elif [[ $f == test/col/* ]]; then add_fast "^difftest-col|${GROUP[plan_gate]}"
		elif [[ $f == test/fuzz/diff* ]]; then add_fast '^difftest-fuzz(-tbl)?(-[12])?$'
		elif [[ $f == test/fuzz/txn* ]]; then add_fast '^difftest-txn(-shapes)?$'
		elif [[ $f == test/fuzz/bm25* ]]; then add_fast '^difftest-bm25$'
		elif [[ $f == test/fuzz/shapes_matrix* || $f == test/fuzz/surface_sweep* ]]; then add_fast '^shapes-(matrix|surface)$'
		elif [[ $f == test/plan/* || $f == scripts/run/plangate.sh ]]; then add_fast "${GROUP[plan_gate]}"
		elif [[ $f == test/corpus/* || $f == scripts/run/corpus.sh || $f == scripts/run/corpus-local.sh ]]; then add_fast '^(fast-gate-release|compat-f1-fast-gate|fast-gate-assert-[16])$'
		elif [[ $f =~ ^(rust/crates/sift-(agg|col|f1|f2|pg-(agg|col|f1|f2)|cost|planner|plan-ir|scope-plan)|postgres/(ast|exec|plan|am/col|am/scope|buf)/) ]]; then add_fast '^plan-gate(-table)?$'; fi
	done
	# a pull request builds its fast tier only when a job it can run is picked: scripts/ci/areas.tsv may pick one of the rest, and no job selected is an error of the run
	fastpg=false
	for id in ${PICK[@]+"${PICK[@]}"}; do [[ $id =~ $FAST && ( $id == installcheck-batch* || $id =~ $FASTRE ) ]] && { fastpg=true; break; }; done
	case $OUT in
		list) echo "${#PICK[@]} of ${#JOBS_ALL[@]} jobs: ${PICK[*]-}"; for f in sqlite mariadb replication macos musl f1; do echo "gh:$f $(flag $f)"; done ;;
		github)
			echo "jobs=$RE"
			echo "fast=$FAST"
			echo "fastjobs=$FASTRE"
			echo "fastpg=$fastpg"
			echo "cassert=$cassert"
			echo "cassertjobs=$ASSERT_JOBS"
			echo "sanitizers=$sanitizers"
			echo "compat=$COMPAT_JOBS"
			echo "compat17=$COMPAT_JOBS_17"
			echo "compatarm=$COMPAT_JOBS_ARM"
			echo "compatpush=$(compat_push_affected "$RE")"
			echo "versiontests=$(version_tests | sort -u | paste -sd' ' -)"
			echo "pg=$( (( ${#PICK[@]} )) && echo true || echo false)"
			for f in sqlite mariadb replication macos musl f1; do echo "$f=$(flag $f)"; done
			echo "hardened=$([[ " ${PICK[*]-} " == *' hardened '* ]] && echo true || echo false)"
			echo "nshards=$( (( ${#PICK[@]} >= ${SIFT_CI_SHARD_MIN:-40} )) && echo 3 || echo 1)"
			echo "full=$( (( ${#PICK[@]} == ${#JOBS_ALL[@]} )) && [[ $(flag sqlite)$(flag mariadb)$(flag replication) == truetruetrue ]] && echo true || echo false)" ;;
		pick) "$REPO/scripts/check/neutral.sh" || exit 1   # a change of any file: the wording guard is not a job of the map
			(( ${#PICK[@]} )) || { echo "nothing to run: the diff touches no job"; exit 0; }
			echo "ci: ${#PICK[@]} of ${#JOBS_ALL[@]} jobs" >&2
			SIFT_CI_AFFECTED=$RE exec "$0" quick ;;
	esac
	exit 0
fi
