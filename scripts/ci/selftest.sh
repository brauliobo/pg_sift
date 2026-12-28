# shellcheck shell=bash
# `--selftest`: checks the plan of every PostgreSQL major, the shards, the areas coverage, the loud failures and the reaper.
# Runs instead of a suite and exits with the number of failed checks. Sourced by scripts/ci.sh; not a script of its own.
# --plan [quick]: the job plan (job, suite, pool or after, command) without running anything; --selftest: checks the plan of every
# PostgreSQL major (SIFT_CI_PG_MAJOR overrides the server's) against the rule that no job installs a library flavor while the lanes run
# `--selftest [PART...]` runs only those parts (scripts/lint.sh runs each as a check of its own, side by side: the whole takes minutes of one process)
if [[ $MODE == --selftest ]]; then
	bad=0
	ST_PARTS=(flavors areas-files areas-select budgets shards-quick spread portability tooling formats)
	ST_ONLY=("${@:2}")
	st_on() { (( ! ${#ST_ONLY[@]} )) || [[ " ${ST_ONLY[*]-} " == *" $1 "* ]]; }
	for p in ${ST_ONLY[@]+"${ST_ONLY[@]}"}; do [[ " ${ST_PARTS[*]-} " == *" $p "* ]] || { echo "ci.sh --selftest: no part $p (${ST_PARTS[*]-})"; exit 2; }; done
	unset SIFT_CI_JOBS SIFT_CI_AFFECTED SIFT_CI_SHARD   # a run of ci.sh that selected jobs starts this check (lint) with them set: the plans below are the whole plans
	# plan_of MODE PG|arm [SHARD]: sets PLAN_OUT to that plan; each distinct plan is made once (a run of --plan costs a second of CPU and the checks below ask for the same ones many times)
	ST=$(mktemp -d); trap 'rm -rf "$ST"' EXIT   # everything the selftest makes is under it
	declare -A PLANS INSTALLS
	installs() { [[ -n ${INSTALLS[$1]+x} ]] || { grep -E 'pgtest\.sh"? install' "$1" | grep -vE '^\s*#|echo|log "' >/dev/null && INSTALLS[$1]=0 || INSTALLS[$1]=1; }; return "${INSTALLS[$1]}"; }
	before=" $(descendants $$ | tr '\n' ' ')"
	plan_of() {
		local k="$1 $2 ${3:-}" out i n
		if [[ -z ${PLANS[$k]+x} && ${3:-} =~ ^[0-9]+/([0-9]+)$ ]]; then   # a shard: the plans of all its shards in one run
			n=${BASH_REMATCH[1]}
			out=$(env SIFT_CI_SHARD=all/$n SIFT_CI_PG_MAJOR="${2/arm/18}" FLAVOUR="$2" "$0" --plan "$1") || return 1
			for (( i = 1; i <= n; i++ )); do PLANS["$1 $2 $i/$n"]=$(awk -v k=$i '$1 == k { sub(/^[0-9]+ /, ""); print }' <<<"$out"); done
		fi
		if [[ -z ${PLANS[$k]+x} ]]; then
			out=$(env ${3:+SIFT_CI_SHARD=$3} SIFT_CI_PG_MAJOR="${2/arm/18}" FLAVOUR="$2" "$0" --plan "$1") || return 1
			PLANS[$k]=$out
		fi
		PLAN_OUT=${PLANS[$k]}
	}
	if st_on flavors; then
		for pg in 16 17 18; do
			for m in quick; do
				plan_of $m $pg || { echo "FAIL: --plan $m on PostgreSQL $pg"; bad=1; continue; }
				plan=$PLAN_OUT
				n=0
				while read -r id suite where cmd; do
					# a job whose script runs `pgtest.sh install` builds a flavor of its own: before 18 that is the server's library
					for w in $cmd; do [[ $w == */scripts/*.sh && -f $w ]] && installs "$w" && break || w=; done
					[[ -n $w ]] || continue
					n=$((n + 1))
					want=pool; (( pg < 18 )) && want=after
					[[ $where == "$want" ]] || { echo "FAIL: PostgreSQL $pg $m: $id installs a flavor and is placed $where, want $want"; bad=1; }
				done <<<"$plan"
				(( n )) || { echo "FAIL: PostgreSQL $pg $m: the plan has no job that installs a flavor (the check is void)"; bad=1; }
			done
		done
	fi
	if st_on flavors; then
		# COMPAT_JOBS (dispatch: full SQL) and compat_jobs_push (push: high-signal compat SQL) keep regression batches, crash, standby, isolation and upgrade on each major/arch
		compat_push=$(compat_jobs_push)
		for fl in 17 arm 19; do
			out=$(env SIFT_CI_JOBS="$COMPAT_JOBS" SIFT_CI_PG_MAJOR="${fl/arm/18}" FLAVOUR="$fl" "$0" --plan quick | awk '{ print $1 }') || { echo "FAIL: --plan quick with COMPAT_JOBS on $fl"; bad=1; continue; }
			out_push=$(env SIFT_CI_AFFECTED="$compat_push" SIFT_CI_JOBS="$COMPAT_JOBS" SIFT_CI_PG_MAJOR="${fl/arm/18}" FLAVOUR="$fl" "$0" --plan quick) || { echo "FAIL: --plan quick with compat_jobs_push on $fl"; bad=1; continue; }
			push_ids=$(awk '{ print $1 }' <<<"$out_push")
			for want in installcheck-batch1 isolation-1 tap-bm25/crash tap-bm25/standby tap-shell-compat/pg_upgrade/basic; do
				grep -qx "$want" <<<"$out" || { echo "FAIL: COMPAT_JOBS on $fl: the plan has no $want"; bad=1; }
				grep -qx "$want" <<<"$push_ids" || { echo "FAIL: compat_jobs_push on $fl: the plan has no $want"; bad=1; }
			done
			for t in $STOCK_SMOKE core/cache_budget agg/explain_sift table/virtual_generated col/f2/limits_ios table/f2/parity; do
				grep -qE "( |^installcheck-)$t( |$)" <<<"$out_push" || { echo "FAIL: compat_jobs_push on $fl: the plan misses $t"; bad=1; }
			done
		done
	fi
	if st_on areas-files; then
		# scripts/ci/areas.tsv: every tracked file is in a row, and every job of the plans (batches of short tests are cut from the tests of the areas) is in a group, so that
		# neither a file nor a test is left out of the selection; a core file selects everything
		mapfile -t tracked < <(git -C "$REPO" ls-files)
		mapfile -t unmatched < <(areas_unmatched ${tracked[@]+"${tracked[@]}"})
		miss=$(areas_invalid; (( ! ${#unmatched[@]} )) || areas_regex ${unmatched[@]+"${unmatched[@]}"} 2>&1 >/dev/null)   # a file in no row is named by areas_regex
		[[ -z $miss ]] || { echo "FAIL: $miss"; bad=1; }
		# the table of rows that areas_invalid must flag (a path, a jobs expression) and the ones it must not (a group, a capture)
		t=$ST/areas.tsv
		printf '=g\tinstallcheck-a\nsrc/x/(.*)\t{g}|x\\1\nsrc/(\t.\nsrc/y\t(\nsrc/z\t-\nsrc/w\tfast:{g}\n' >"$t"
		areas_load "$t"
		[[ $(areas_invalid | grep -c 'invalid ERE') == 2 ]] || { echo "FAIL: areas_invalid does not flag exactly the two invalid rows: $(areas_invalid)"; bad=1; }
		printf 'src/x/.*\t.\nsrc/y\t-\n' >"$t"
		areas_load "$t"
		[[ $(areas_unmatched src/x/a src/y other) == other ]] || { echo "FAIL: areas_unmatched does not name the one file no row matches"; bad=1; }
		areas_load "$REPO/scripts/ci/areas.tsv"
		grouped=$(printf '(%s)|' ${GROUP[@]+"${GROUP[@]}"})
		for m in quick; do
			plan_of $m 18
			while read -r id _; do
				[[ $id == installcheck-batch* || $id =~ ${grouped%|} ]] || { echo "FAIL: areas: the $m job $id is in no group of scripts/ci/areas.tsv"; bad=1; }
			done <<<"$PLAN_OUT"
		done
		for f in $(cd "$REPO/test/sql" && find . -name "*.sql" | sed "s|^\./||" | LC_ALL=C sort); do
			[[ installcheck-${f%.sql} =~ ${grouped%|} ]] || { echo "FAIL: areas: the test $f is in no group of scripts/ci/areas.tsv"; bad=1; }
		done
	fi
	if st_on areas-select; then
		for f in rust/crates/sift-pg-f2-storage/src/lib.rs rust/crates/sift-maint/src/lib.rs postgres/rt/session.c rust/crates/sift-pg-runtime/src/lib.rs rust/crates/sift-pg-agg-plan/src/lib.rs rust/crates/sift-pg-table/src/lib.rs; do
			[[ lifecycle =~ $(areas_regex "$f") && lifecycle =~ $(areas_fast_regex "$f") ]] ||
				{ echo "FAIL: areas: $f must select lifecycle"; bad=1; }
		done
		# a script of scripts/ selects every job that runs it, and a change of documentation, benchmarks or release notes selects none
		declare -A script_rx_cache=()
		for m in quick; do
			plan_of $m 18
			grep -q '^lifecycle lifecycle pool ' <<<"$PLAN_OUT" || { echo "FAIL: missing lifecycle job"; bad=1; }
			while read -r id _ _ cmd; do
				eval "args=($cmd)"
				for a in ${args[@]+"${args[@]}"}; do
					[[ $a == "$REPO"/scripts/* ]] || continue
					rel=${a#"$REPO"/}
					if [[ -z ${script_rx_cache[$rel]+x} ]]; then _areas_regex_into "$rel"; script_rx_cache[$rel]=$_AREA_OUT; fi
					rx=${script_rx_cache[$rel]}
					[[ -n $rx && $id =~ $rx ]] || { echo "FAIL: areas: $rel runs the $m job $id and a change of it does not select the job"; bad=1; }
				done
			done <<<"$PLAN_OUT"
		done
		[[ $(areas_regex docs/ANALYTICS.md CHANGELOG.md README.md bench/README.md) == '^$' ]] || { echo "FAIL: areas: a change of documentation or benchmarks selects jobs"; bad=1; }
		# the focus table (one file scripts/focus/NAME.tsv for each test, made by scripts/ci/focus-gen.sh): a row for every regression test and none for a test that is gone; the lookup selects the
		# tests that execute a function, the tests of the area for a hot function or a change outside functions
		find "$REPO/scripts/focus" -name '*.tsv' -print0 | LC_ALL=C sort -z | xargs -0 cat >"$ST/focus.all"
		focus_rows=$(cut -f1 "$ST/focus.all" | grep -v '^=' | sort)
		sql_test_names=$((cd "$REPO/test/sql" && find . -name "*.sql" | sed "s|^\./||; s/\.sql$//") | sort)
		focus_missing=$(comm -23 <(echo "$sql_test_names") <(echo "$focus_rows"))
		[[ -z $focus_missing ]] || { echo "FAIL: focus: no scripts/focus/NAME.tsv for $(echo $focus_missing) (scripts/ci/focus-gen.sh NAME...)"; bad=1; }
		focus_stale=$(comm -13 <(echo "$sql_test_names") <(echo "$focus_rows"))
		[[ -z $focus_stale ]] || { echo "FAIL: focus: scripts/focus has files for $(echo $focus_stale), which are not tests"; bad=1; }
		read -r focus_t focus_tok _ < <(awk -F'\t' '$1 != "=hot" && $2 != "" { split($2, a, " "); print $1, a[1]; exit }' "$ST/focus.all")
		[[ -z $focus_t || installcheck-$focus_t =~ $(FOCUS_TABLES_FILE=$ST/focus.all focus_regex "$focus_tok") ]] || { echo "FAIL: focus: $focus_tok does not select its test $focus_t"; bad=1; }
		focus_hot=$(awk -F'\t' '$1 == "=hot" { split($2, a, " "); print a[1]; exit }' "$REPO/scripts/focus/_hot.tsv")
		[[ -z $focus_hot || $(FOCUS_TABLES_FILE=$ST/focus.all focus_regex "$focus_hot") == "$(FOCUS_TABLES_FILE=$ST/focus.all focus_regex "${focus_hot%%:*}:*")" ]] || { echo "FAIL: focus: the hot function $focus_hot does not select the tests of its area"; bad=1; }
		# a function of a file split into a folder (scripts/ci/moved-sources.tsv) selects the tests of the row made for the old file, with and without the prefix a split gave it
		read -r mv_new mv_old mv_pre < <(awk -F'\t' '!/^#/ && NF >= 2 { print $1, $2, $3; exit }' "$REPO/scripts/ci/moved-sources.tsv")
		mv_fn=$(grep -o "$mv_old:[A-Za-z_0-9]*" "$ST/focus.all" | head -1 | cut -d: -f2)
		[[ -z $mv_fn || ( $(FOCUS_TABLES_FILE=$ST/focus.all focus_regex "${mv_new}x.c:${mv_pre}${mv_fn}") == "$(FOCUS_TABLES_FILE=$ST/focus.all focus_regex "$mv_old:$mv_fn")" && $(FOCUS_TABLES_FILE=$ST/focus.all focus_regex "$mv_old:$mv_fn") != '^(coverage|isolation-emulated)$' ) ]] || { echo "FAIL: focus: a function of a file split into a folder does not select the tests of the row of the old file ($mv_old:$mv_fn)"; bad=1; }
		[[ $(FOCUS_TABLES_FILE=$ST/focus.all focus_regex src/agg/accumulator.h:no_such_function) == '^(coverage|isolation-emulated)$' ]] || { echo "FAIL: focus: a function no row has selects tests"; bad=1; }
		# shared focus move/split/rename/hot/pin contract in a fixture repo and on real moved/hot tokens
		mkdir -p "$ST/focus-fix/scripts/focus" "$ST/focus-fix/scripts/ci"
		printf 'src/x/new_move.c\tsrc/x/old_move.c\n' >"$ST/focus-fix/scripts/ci/moved-sources.tsv"
		printf 'src/x/split/\tsrc/x/old_split.c\tsift_sp_\n' >>"$ST/focus-fix/scripts/ci/moved-sources.tsv"
		printf 'src/x/ren.c\tsrc/x/old_ren.c\told_fn=new_fn\n' >>"$ST/focus-fix/scripts/ci/moved-sources.tsv"
		printf 'src/x/old_move.c\tt_pin\n' >"$ST/focus-fix/scripts/ci/focus-pins.tsv"
		printf 't_old\tsrc/x/old_move.c:fn_a\n' >"$ST/focus-fix/scripts/focus/t_old.tsv"
		printf 't_split\tsrc/x/old_split.c:inner\n' >"$ST/focus-fix/scripts/focus/t_split.tsv"
		printf 't_rename\tsrc/x/old_ren.c:old_fn\n' >"$ST/focus-fix/scripts/focus/t_rename.tsv"
		printf '=hot\tsrc/x/old_move.c:hot_fn\n' >"$ST/focus-fix/scripts/focus/_hot.tsv"
		got_fx=$(REPO=$ST/focus-fix focus_select src/x/new_move.c:fn_a | paste -sd'|' -)
		[[ $got_fx == 'T t_pin|T t_old' ]] || { echo "FAIL: focus_select move/pin order: got '$got_fx', want 'T t_pin|T t_old'"; bad=1; }
		got_fx=$(REPO=$ST/focus-fix focus_select src/x/split/part.c:sift_sp_inner | paste -sd'|' -)
		[[ $got_fx == 'T t_split' ]] || { echo "FAIL: focus_select prefix split: got '$got_fx', want 'T t_split'"; bad=1; }
		got_fx=$(REPO=$ST/focus-fix focus_select src/x/ren.c:new_fn | paste -sd'|' -)
		[[ $got_fx == 'T t_rename' ]] || { echo "FAIL: focus_select function rename: got '$got_fx', want 'T t_rename'"; bad=1; }
		got_fx=$(REPO=$ST/focus-fix focus_select src/x/new_move.c:hot_fn | paste -sd'|' -)
		[[ $got_fx == 'T t_pin|H src/x/new_move.c' ]] || { echo "FAIL: focus_select hot maps back to orig file: got '$got_fx'"; bad=1; }
		got_fx=$(REPO=$ST/focus-fix focus_file_tests src/x/new_move.c src/x/split/part.c src/x/ren.c | paste -sd'|' -)
		[[ $got_fx == 't_pin|t_old|t_rename|t_split' ]] || { echo "FAIL: focus_file_tests move/split/rename/pin order: got '$got_fx'"; bad=1; }
		[[ $(FOCUS_TABLES_FILE=$ST/focus.all focus_select src/agg/plan/cte_read_body.c:sift_cte_body_may_raise) == *'T agg/preagg_zero_copy_cells'* ]] || { echo "FAIL: focus_select misses renamed/moved CTE token"; bad=1; }
		[[ installcheck-agg/preagg_zero_copy_cells =~ $(FOCUS_TABLES_FILE=$ST/focus.all focus_regex src/agg/plan/cte_read_body.c:sift_cte_body_may_raise) ]] || { echo "FAIL: focus_regex misses moved CTE token"; bad=1; }
		[[ $(FOCUS_TABLES_FILE=$ST/focus.all focus_select src/host_pg/plan_bridge_refuse.c:sift_agg_refuse_init) == *'H src/host_pg/plan_bridge_refuse.c'* ]] || { echo "FAIL: focus_select misses hot marker for src/host_pg/plan_bridge_refuse.c:sift_agg_refuse_init"; bad=1; }
		# the assertions family of a pull request: the tests that run workers exist, and the file that starts them is a trigger
		n=0; for f in $(cd "$REPO/test/sql" && find . -name "*.sql" | sed "s|^\./||" | LC_ALL=C sort); do [[ installcheck-${f%.sql} =~ $ASSERT_JOBS ]] && n=$((n + 1)); done
		(( n >= 20 )) || { echo "FAIL: the assertions family ASSERT_JOBS selects $n regression tests, want 20 or more"; bad=1; }
		grep -qE "$ASSERT_MARK" "$REPO/postgres/rt/sql.c" || { echo "FAIL: postgres/rt/sql.c, which starts workers, is no trigger of the assertions family (ASSERT_MARK)"; bad=1; }
		# the fast tier: a source file runs the tests of its own area (agg: not the ones only the table area owns), a core file all of them
		fast_agg=$(areas_fast_regex rust/crates/sift-pg-agg-exec/src/lib.rs) fast_core=$(areas_fast_regex postgres/rt/session.c)
		fast_fsm=$(areas_fast_regex rust/crates/sift-f2-fsm/src/lib.rs)
		for id in isolation-1 installcheck-col/scope_churn_wa installcheck-col/compact_wa_and_lookup_carry; do
			[[ $id =~ $fast_fsm ]] || { echo "FAIL: areas: rust/crates/sift-f2-fsm/src/lib.rs does not select the fast job $id"; bad=1; }
		done
		plan_of quick 18
		while read -r id _; do
			[[ $id == installcheck-* ]] || continue
			[[ $id =~ $fast_core ]] || { echo "FAIL: areas: postgres/rt/session.c does not select the fast job $id"; bad=1; }
			[[ $id =~ ${GROUP[tbl]} && ! $id =~ ${GROUP[agg]} && ! $id =~ ${GROUP[col]} && $id =~ $fast_agg ]] && { echo "FAIL: areas: an agg file selects the table-only fast job $id"; bad=1; }
			[[ $id =~ ${GROUP[agg]} && ! $id =~ $fast_agg ]] && { echo "FAIL: areas: an agg file does not select the agg fast job $id"; bad=1; }
		done <<<"$PLAN_OUT"
		for f in postgres/rt/session.c "$REPO"/sql/*.sql "$REPO"/sql/[0-9]*/*.sql; do
			f=${f#"$REPO"/}
			_areas_regex_into "$f"
			[[ $_AREA_OUT == '.' || $_AREA_OUT == *'|.' ]] || { echo "FAIL: areas: $f does not select every job"; bad=1; }
		done
		# transitive SQL include consumers: every \i and \ir edge in both selectors, plus deliberate edge-removal control and compat_push_sql
		out=$(python3 -I "$REPO/scripts/ci/sql-inputs.py" --selftest 2>&1) || { echo "FAIL: sql-inputs --selftest: $out"; bad=1; }
		out=$(python3 -I "$REPO/scripts/ci/sql-inputs.py" --root "$REPO" --check 2>&1) || { echo "FAIL: sql-inputs --check: $out"; bad=1; }
		sql_edges=$(python3 -I "$REPO/scripts/ci/sql-inputs.py" --root "$REPO" --edges)
		declare -A AREAS_SQL_MAP=() sql_rx_cache=() sql_fast_cache=()
		while IFS=$'\t' read -r inc stem; do
			[[ -n $inc ]] || continue
			AREAS_SQL_MAP[$inc]+="${AREAS_SQL_MAP[$inc]:+$'\n'}$stem"
		done <<<"$sql_edges"
		AREAS_SQL_USE_MAP=1 AREAS_SQL_MAP_ROOT=$REPO
		while IFS=$'\t' read -r inc stem; do
			if [[ -z ${sql_rx_cache[$inc]+x} ]]; then
				sql_rx_cache[$inc]=$(areas_regex "$inc")
				sql_fast_cache[$inc]=$(areas_fast_regex "$inc")
			fi
			[[ installcheck-$stem =~ ${sql_rx_cache[$inc]} ]] || { echo "FAIL: areas_regex misses transitive SQL consumer $stem for $inc"; bad=1; }
			[[ installcheck-$stem =~ ${sql_fast_cache[$inc]} ]] || { echo "FAIL: areas_fast_regex misses transitive SQL consumer $stem for $inc"; bad=1; }
		done <<<"$sql_edges"
		unset AREAS_SQL_USE_MAP AREAS_SQL_MAP_ROOT AREAS_SQL_MAP
		mkdir -p "$ST/sql-edge/test/common/sql" "$ST/sql-edge/test/sql/a"
		printf 'SELECT 1;\n' >"$ST/sql-edge/test/common/sql/h.sql"
		printf '\\ir test/common/sql/h.sql\n' >"$ST/sql-edge/test/sql/a/c.sql"
		printf 'SELECT 2;\n' >"$ST/sql-edge/test/sql/a/d.sql"
		printf '^test/common/sql/h\\.sql$\t-\n^test/sql/(.+)\\.sql$\t^installcheck-\\1$\n' >"$ST/sql-edge/areas.tsv"
		areas_load "$ST/sql-edge/areas.tsv"
		rx_with=$(AREAS_ROOT=$ST/sql-edge areas_regex test/common/sql/h.sql)
		rx_fast_with=$(AREAS_ROOT=$ST/sql-edge areas_fast_regex test/common/sql/h.sql)
		[[ installcheck-a/c =~ $rx_with && ! installcheck-a/d =~ $rx_with && installcheck-a/c =~ $rx_fast_with ]] ||
			{ echo "FAIL: areas SQL edge fixture did not select only consumer a/c: $rx_with / $rx_fast_with"; bad=1; }
		printf 'SELECT 1;\n' >"$ST/sql-edge/test/sql/a/c.sql"
		rx_without=$(AREAS_ROOT=$ST/sql-edge areas_regex test/common/sql/h.sql)
		[[ ! installcheck-a/c =~ $rx_without ]] || { echo "FAIL: areas SQL edge removal still selected a/c: $rx_without"; bad=1; }
		areas_load "$REPO/scripts/ci/areas.tsv"
		[[ agg/scope/distinct_frames =~ ^$(compat_push_sql)$ ]] || { echo "FAIL: compat_push_sql misses transitive version-checked consumer agg/scope/distinct_frames"; bad=1; }
		# converse check: every non-`-` row of areas.tsv (except owner tags, gh:* and capture rows) matches at least one materialized job
		env SIFT_CI_PG_MAJOR=18 FLAVOUR=18 SIFT_PREBUILT_RELEASE=/stage "$0" --plan quick >"$ST/conv.rel" & cp1=$!
		env SIFT_CI_PG_MAJOR=18 FLAVOUR=18 SIFT_CI_ASSERT=1 SIFT_CI_AFFECTED=. "$0" --plan quick >"$ST/conv.assert" & cp2=$!
		env SIFT_CI_PG_MAJOR=18 FLAVOUR=18 SIFT_CI_AFFECTED=. SIFT_CI_JOBS='fault/matrix|scaling_slope' "$0" --plan quick >"$ST/conv.extra" & cp3=$!
		wait "$cp1" "$cp2" "$cp3"
		converse_jobs=$({
			printf '%s\n' "$PLAN_OUT"
			cat "$ST/conv.rel" "$ST/conv.assert" "$ST/conv.extra"
		} | awk '{ print $1 }'; (cd "$REPO/test/sql" && find . -name '*.sql' | sed 's|^\./|installcheck-|; s|\.sql$||'))
		converse_jobs=$(LC_ALL=C sort -u <<<"$converse_jobs")
		AREA_CAPTURES=("" "" "" "")
		for row in ${ROWS[@]+"${ROWS[@]}"} ${FAST_ROWS[@]+"${FAST_ROWS[@]}"}; do
			c_val=${row#*$'\t'}
			[[ $c_val == - || $c_val == *'\1'* || $c_val == *'\2'* || $c_val == *'\3'* ]] && continue
			# strip exempted owner tags and gh:* workflow targets; if nothing remains, row is owner/gh-only
			if [[ $c_val == *'{'* || $c_val == *'gh:'* ]]; then
				c_rem=$(sed -E 's/(\{(fg_col|fg_sql|perf(_[a-z_]+)?|ci|layout)\}|gh:[a-z0-9_]+)//g; s/\|+//g' <<<"$c_val")
				[[ -n $c_rem ]] || continue
			fi
			areas_expand "$c_val"
			grep -qE -- "$AREA_JOBS" <<<"$converse_jobs" || { echo "FAIL: areas.tsv row '${row%%$'\t'*}' -> '$c_val' matches zero materialized jobs"; bad=1; }
		done
		corpus_gh=$("$0" affected --github --files test/corpus/run.py)
		[[ $corpus_gh == *$'pg=true'* && $corpus_gh == *$'fastpg=true'* && $corpus_gh == *'fast-gate-release|compat-f1-fast-gate|fast-gate-assert-a'* ]] ||
			{ echo "FAIL: test/corpus/run.py did not route to runnable fast-gate jobs: $corpus_gh"; bad=1; }
		[[ $(areas_regex scripts/run/exec-budget.sh) == '^$' ]] || { echo "FAIL: exec-budget.sh should be classified manual-only (-)"; bad=1; }
		[[ $(areas_regex test/mem/owners.tsv) == '^$' ]] || { echo "FAIL: test/mem/owners.tsv should be classified lint-covered (-)"; bad=1; }
		for stale in plan-budget exec-budget corpus coverage-pct reference-live options-live static; do
			[[ ! ${GROUP[agg]} =~ (^|[|(])$stale([|)$]|$) && ! ${GROUP[any]} =~ (^|[|(])$stale([|)$]|$) && ! $COMPAT_NON_SQL =~ (^|[|(])$stale([|)$]|$) ]] ||
				{ echo "FAIL: stale target $stale still present in agg/any/COMPAT_NON_SQL"; bad=1; }
		done
	fi
	if st_on budgets; then
		# the budget of a job: the slowest job of a hosted run is the floor of its shard, so a job over the ceiling is sliced or shrunk
		over=$(frag_cat "$REPO/scripts/ci/weights-quick.tsv" | awk -F'\t' -v max=330 '!/^#/ && ($2 > max || $3 > max) {print $1 " " $2 "/" $3}')
		[[ -z $over ]] || { echo "FAIL: scripts/ci/weights-quick.tsv: a job takes more than 330 lane seconds (PostgreSQL 17/18): $over"; bad=1; }
		# the batches a job runs at once (job_par): one in a hosted shard of 4 lanes, the runner for a run of one job or a job after the pool, never past the scratch budget
		got=$(bash -c 'REPO=$1; . "$REPO/scripts/ci/weights.sh"; . "$REPO/scripts/ci/lane.sh"; declare -A J_AFTER=([late]=last)
			for c in "4 4 3600 a" "1 4 3600 a" "4 4 3600 late" "1 4 1800 a" "8 32 1800 a" "1 32 3600 a"; do read -r LANES CORES BUDGET_MB id <<<"$c"; job_par "$id"; printf "%s " "$JOB_PAR"; done' _ "$REPO")
		[[ $got == '1 4 4 2 1 5 ' ]] || { echo "FAIL: job_par of scripts/ci/lane.sh gives '$got' for the lanes, cores and budgets of its cases, want '1 4 4 2 1 5 '"; bad=1; }
		# SIFT_CI_JOBS=assert (assert.yml: 4 cores, CI_BUDGET_MB 3600) has 2 jobs in the pool and 3 after it: 2 lanes of 2 batches each, and the runner for each job after the pool
		got=$(env SIFT_CI_PG_MAJOR=18 SIFT_CI_JOBS=assert "$0" --plan quick | bash -c 'REPO=$1; . "$REPO/scripts/ci/weights.sh"; . "$REPO/scripts/ci/lane.sh"; declare -A J_AFTER=(); J_ID=()
			while read -r id _ where _; do J_ID+=("$id"); [[ $where == pool ]] || J_AFTER[$id]=last; done
			LANES=4 CORES=4 BUDGET_MB=3600; pool_lanes; job_par assert; echo "$LANES $JOB_PAR $(job_par fast-gate-assert-a; echo "$JOB_PAR")"' _ "$REPO")
		[[ $got == '2 2 4' ]] || { echo "FAIL: SIFT_CI_JOBS=assert on 4 cores gives '$got' (lanes, batches of a pool job, of a job after it), want '2 2 4' (pool_lanes of scripts/ci/lane.sh counts the pool)"; bad=1; }
		# the ports of the lanes (lane_ports) never meet and stay under 56999, and each holds the JOB_PAR regression clusters (port + slot) and TAP slots (10 ports from port + 10 slot)
		# that scripts/pgtest.sh runs in it (port_slots; one runs on the port of the lane and the 9 above it); a block too small for them makes port_slots run fewer, down to 1 at the top of the range, never 0 and never past the block
		got=$(bash -c 'REPO=$1; . "$REPO/scripts/ci/weights.sh"; . "$REPO/scripts/ci/lane.sh"; eval "$(sed -n "/^port_slots() {/,/^}/p" "$REPO/scripts/pgtest.sh")"
			for c in "4 4 3600 56130" "2 4 3600 56130" "8 32 30000 56130" "4 16 30000 56900" "3 8 30000 56970"; do
				read -r LANES CORES BUDGET_MB BASE_PORT <<<"$c"; prev=$(( BASE_PORT - 1 ))
				for (( k = 1; k <= LANES; k++ )); do
					lane_ports "$k"; PORT=$SIFT_PORT PORT_MAX=$SIFT_PORT_MAX; r=$(port_slots "$JOB_PAR" 1) t=$(port_slots "$JOB_PAR" 10)
					(( PORT > prev && PORT_MAX <= 56999 && PORT + (r > 1 ? r : 0) <= PORT_MAX && PORT + (t > 1 ? 10 * t : 0) + 9 <= PORT_MAX && r >= 1 && t >= 1 )) || echo "lane $k of \"$c\": $PORT-$PORT_MAX, $r and $t of $JOB_PAR"
					(( BASE_PORT > 56800 || (r == JOB_PAR && t == JOB_PAR) )) || echo "lane $k of \"$c\" runs $r and $t of $JOB_PAR batches"
					prev=$PORT_MAX
				done
			done
			for c in "56998 56999 3 1 1" "56990 56999 4 10 1" "56970 56999 4 10 2" "56100 56999 4 1 4" "56100 56129 4 10 2"; do
				read -r PORT PORT_MAX jobs span want <<<"$c"; [[ $(port_slots "$jobs" "$span") == "$want" ]] || echo "port_slots $jobs $span at $PORT-$PORT_MAX: $(port_slots "$jobs" "$span"), want $want"
			done' _ "$REPO")
		[[ -z $got ]] || { echo "FAIL: the ports of the lanes (lane_ports of scripts/ci/lane.sh, port_slots of scripts/pgtest.sh):"; sed 's/^/  /' <<<"$got"; bad=1; }
	fi
	if st_on flavors; then
		# the smoke of the release library (release_library_tests): each name is a test the release build runs, or the quick tier would silently drop it
		plan_of quick 18
		for mode in plain cut disjoint; do
			grep -q "^tap-shell-col/merge/flat_memory-$mode .* SIFT_MERGE_MODE=$mode " <<<"$PLAN_OUT" ||
				{ echo "FAIL: missing merge memory measurements for $mode"; bad=1; }
		done
		prod=$(grep '^release-library-regress ' <<<"$PLAN_OUT")
		for t in $STOCK_SMOKE; do [[ " $prod " == *" $t "* ]] || { echo "FAIL: $t of STOCK_SMOKE is not in the release-library-regress jobs (no test of that name, a slow or test-only one)"; bad=1; }; done
		n=0; for f in $(cd "$REPO/test/sql" && find . -name "*.sql" | sed "s|^\./||" | LC_ALL=C sort); do [[ installcheck-${f%.sql} =~ $ASSERT_SKIP ]] && n=$((n + 1)); done
		(( n == 8 )) || { echo "FAIL: ASSERT_SKIP selects $n regression tests, want the 8 it names"; bad=1; }
	fi
	if st_on shards-quick; then
		# the quick tier of every flavour (PostgreSQL 17, 18, 19, arm64) is cut by weight: every job once, the shards within 15% of each other (the jobs after the pool counted on their shard, times the lanes they idle), and each
		# shard queues its jobs heaviest first
		pids=()
		for fl in 17 18 19 arm; do
			env SIFT_CI_PG_MAJOR="${fl/arm/18}" FLAVOUR="$fl" "$0" --plan quick >"$ST/sq.base.$fl" & pids+=($!)
			for ns in 3 4 $([[ $fl == 18 ]] && echo 5 6 7 8); do
				env SIFT_CI_SHARD="all/$ns" SIFT_CI_PG_MAJOR="${fl/arm/18}" FLAVOUR="$fl" "$0" --plan quick >"$ST/sq.all.$fl.$ns" & pids+=($!)
				(( ${#pids[@]} < 4 )) || { wait ${pids[@]+"${pids[@]}"}; pids=(); }
			done
		done
		wait ${pids[@]+"${pids[@]}"}
		for fl in 17 18 19 arm; do
			PLANS["quick $fl "]=$(<"$ST/sq.base.$fl")
			for ns in 3 4 $([[ $fl == 18 ]] && echo 5 6 7 8); do
				out=$(<"$ST/sq.all.$fl.$ns")
				for (( i = 1; i <= ns; i++ )); do PLANS["quick $fl $i/$ns"]=$(awk -v k=$i '$1 == k { sub(/^[0-9]+ /, ""); print }' <<<"$out"); done
			done
		done
		for fl in 17 18 19 arm; do
		for ns in 3 4 $([[ $fl == 18 ]] && echo 5 6 7 8); do
			plan_of quick $fl; all=$(awk '{print $1}' <<<"$PLAN_OUT" | sort)
			got= lo='' hi=0
			for (( k = 1; k <= ns; k++ )); do
				plan_of quick $fl $k/$ns; got+=$PLAN_OUT$'\n'; l=0 prev=0
				while read -r j _ where _; do
					weight_of "$j" $fl
					(( prev == 0 || WEIGHT <= prev )) || { echo "FAIL: shard $k/$ns of the quick tier on $fl queues $j ($WEIGHT s) after a lighter job ($prev s)"; bad=1; }
					prev=$WEIGHT
					[[ $where == after ]] && l=$(( l + WEIGHT * AFTER_LANES )) || l=$(( l + WEIGHT ))
				done <<<"$PLAN_OUT"
				(( l > hi )) && hi=$l
				[[ -z $lo ]] || (( l < lo )) && lo=$l
			done
			[[ $(awk '$1 == "tap-shell-core/load_gate" { print $3 }' <<<"$PLAN_OUT") == after ]] || {
				echo "FAIL: the load gate must run after the pool on shard $ns/$ns of the quick tier on $fl"; bad=1
			}
			[[ $all == "$(awk 'NF {print $1}' <<<"$got" | sort)" ]] || { echo "FAIL: the $ns shards of the quick tier on $fl are not the plan, each job once"; bad=1; }
			(( hi * 100 <= lo * 105 )) || { echo "FAIL: the $ns shards of the quick tier on $fl are unbalanced by the weights (heaviest $hi s, lightest $lo s)"; bad=1; }
		done
		done
	fi
	if st_on tooling; then
		# the harness checks of shard 1 (harness_checks of scripts/ci/jobs.sh): SIFT_CI_SKIP drops each one it names, SIFT_CI_NO_HARNESS and a later shard drop both
		got=$(bash -c 'eval "$(sed -n "/^skipped() /p; /^harness_checks() /p" "$1/scripts/ci/jobs.sh")"; FORMAT=2
			for c in "1||" "1|^lint$|" "1|^span-test$|" "2||" "1||1"; do IFS="|" read -r SHARD SIFT_CI_SKIP SIFT_CI_NO_HARNESS <<<"$c"; printf "[%s]" "$(harness_checks | tr "\n" " ")"; done' _ "$REPO")
		[[ $got == '[lint span-test ][span-test ][lint ][][]' ]] || { echo "FAIL: harness_checks gives '$got' for shard, SIFT_CI_SKIP and SIFT_CI_NO_HARNESS, want '[lint span-test ][span-test ][lint ][][]'"; bad=1; }
		# the scratch directory (scratch_dir of scripts/ci/scratch.sh) loses every trailing slash, and a root or empty one is refused: the run removes it first
		got=$(bash -c 'eval "$(sed -n "/^scratch_dir() /p" "$1/scripts/ci/scratch.sh")"; for d in /x/y/ /x/y// /x / // ""; do printf "[%s]" "$(scratch_dir "$d" 2>/dev/null || echo $?)"; done' _ "$REPO")
		[[ $got == '[/x/y][/x/y][/x][2][2][2]' ]] || { echo "FAIL: scratch_dir gives '$got' for /x/y/, /x/y//, /x, /, // and an empty name, want '[/x/y][/x/y][/x][2][2][2]'"; bad=1; }
		# the footprint sampler ends on the stop file and on TERM, prints its report and nothing on stderr (a hosted run printed "trap: line 2: unexpected EOF" and the sampler outlived the run)
		pids=()
		for how in file term; do
			mkdir -p "$ST/stats-$how/logs"
			(
				STATS_SLEEP=0.2 bash "$REPO/scripts/ci/stats.sh" "$ST/stats-$how" >"$ST/stats-$how/out" 2>"$ST/stats-$how/err" &
				p=$!
				sleep 0.5
				if [[ $how == file ]]; then touch "$ST/stats-$how/logs/stats.stop"; else kill "$p"; fi
				for _ in {1..40}; do kill -0 "$p" 2>/dev/null || break; sleep 0.1; done
				! kill -0 "$p" 2>/dev/null || { kill -9 "$p"; echo "FAIL: the footprint sampler does not end within 4 s of its $how"; exit 1; }
				wait "$p" 2>/dev/null
				{ grep -q 'peak total' "$ST/stats-$how/out" && [[ ! -s $ST/stats-$how/err ]]; } || { echo "FAIL: the footprint sampler ended by its $how without its report or with output on stderr: $(head -c 200 "$ST/stats-$how/err")"; exit 1; }
			) >"$ST/stats-$how.res" &
			pids+=($!)
		done
		for p in ${pids[@]+"${pids[@]}"}; do wait "$p" || bad=1; done
		for how in file term; do [[ ! -s $ST/stats-$how.res ]] || cat "$ST/stats-$how.res"; done
	fi
	if st_on spread; then
		pids=()
		for ns in 3 4 5 6; do
			env SIFT_CI_PG_MAJOR=18 SIFT_CI_SHARD="all/$ns" "$0" --plan quick >"$ST/sp.all.$ns" & pids+=($!)
			(( ${#pids[@]} < 4 )) || { wait ${pids[@]+"${pids[@]}"}; pids=(); }
		done
		for ns in 4 5 6; do
			for (( k = 3; k <= ns; k++ )); do
				env SIFT_CI_PG_MAJOR=18 SIFT_CI_SHARD="$k/$ns" "$0" --toolchain quick >"$ST/sp.tc.$k.$ns" & pids+=($!)
				env SIFT_CI_PG_MAJOR=18 SIFT_CI_SHARD="$k/$ns" "$0" --history quick >"$ST/sp.hi.$k.$ns" & pids+=($!)
				(( ${#pids[@]} < 4 )) || { wait ${pids[@]+"${pids[@]}"}; pids=(); }
			done
		done
		wait ${pids[@]+"${pids[@]}"}
		for ns in 3 4 5 6; do
			out=$(<"$ST/sp.all.$ns")
			[[ $(awk '$2 ~ /^tap-shell-(compat\/pg_upgrade\/basic|col\/f2\/pg_upgrade)$/ {print $1}' <<<"$out" | sort -u | wc -l) == 1 ]] ||
				{ echo "FAIL: the previous-major upgrade jobs do not share a shard"; bad=1; }
			counts=$(awk -v n="$ns" '$2 ~ /^tap-(shell-)?compat\// {count[$1]++} END {for (k=1;k<=n;k++) print count[k]+0}' <<<"$out" | sort -n)
			lo=$(head -1 <<<"$counts"); hi=$(tail -1 <<<"$counts")
			if (( ns == 3 )); then
				(( lo > 0 && hi - lo <= 1 )) || { echo "FAIL: the compatibility jobs are unevenly spread across $ns shards"; bad=1; }
			else
				(( lo > 0 )) || { echo "FAIL: a shard of $ns has no compatibility job"; bad=1; }
				for (( k = 3; k <= ns; k++ )); do
					[[ $(<"$ST/sp.tc.$k.$ns") == no && $(<"$ST/sp.hi.$k.$ns") == no ]] ||
						{ echo "FAIL: shard $k/$ns needs toolchain or history (must stay on shards 1-2)"; bad=1; }
				done
			fi
		done
	fi
	if st_on shards-quick; then
		# a failed check of a TAP shell test shows what the test had captured in $out
		out=$(SIFT_NODES=docker SIFT_TMP="$ST/tl" bash -c '. "$0/test/t/lib/common.bash"; out="line one"$'"'"'\n'"'"'"line two"; check "x" false; check "y" true' "$REPO" 2>&1)
		[[ $out == *"# what the check read (out):"*"# line two"*"ok 2 - y"* ]] || { echo "FAIL: a failed check of test/t/lib/common.bash does not show the out of the test: $out"; bad=1; }
	fi
	if st_on spread; then
		# the CPU-bound jobs (HEAVY_JOBS of scripts/ci/shards.sh) are spread: no shard has two more of them than another, in every tier and layout
		heavy_re=$(sed -En "s/^HEAVY_JOBS='(.*)'$/\\1/p" "$REPO/scripts/ci/shards.sh")
		[[ -n $heavy_re ]] || { echo "FAIL: could not read HEAVY_JOBS from scripts/ci/shards.sh"; bad=1; }
		for lay in quick:3 quick:4 quick:5 quick:6; do
			out=$(<"$ST/sp.all.${lay#*:}")
			counts=$(awk -v n="${lay#*:}" -v re="$heavy_re" '$2 ~ re && $4 == "pool" {c[$1]++} END {for (k=1;k<=n;k++) print c[k]+0}' <<<"$out" | sort -n)
			lo=$(head -1 <<<"$counts"); hi=$(tail -1 <<<"$counts")
			(( hi - lo <= 1 )) || { echo "FAIL: the ${lay%:*} tier cut in ${lay#*:} shards has $lo to $hi CPU-bound jobs in a shard (at most one apart)"; bad=1; }
		done
		sp_specs=(2:6:/stage 2:5:/stage 1:4: 1:3: 1:2:) pids=()
		for i in "${!sp_specs[@]}"; do
			IFS=: read -r fmt ns rel <<<"${sp_specs[i]}"
			env SIFT_FORMAT="$fmt" SIFT_CI_PG_MAJOR=18 FLAVOUR=18 ${rel:+SIFT_PREBUILT_RELEASE=$rel} SIFT_CI_SHARD="all/$ns" "$0" --plan quick >"$ST/sp.fmt.$i" & pids+=($!)
			(( ${#pids[@]} < 4 )) || { wait ${pids[@]+"${pids[@]}"}; pids=(); }
		done
		wait ${pids[@]+"${pids[@]}"}
		for i in "${!sp_specs[@]}"; do
			IFS=: read -r fmt ns rel <<<"${sp_specs[i]}"
			out=$(<"$ST/sp.fmt.$i")
			counts=$(awk -v n="$ns" -v re="$heavy_re" '$2 ~ re && $4 == "pool" {c[$1]++} END {for (k=1;k<=n;k++) print c[k]+0}' <<<"$out" | sort -n)
			lo=$(head -1 <<<"$counts"); hi=$(tail -1 <<<"$counts")
			(( hi - lo <= 1 )) || { echo "FAIL: Format $fmt (${rel:-local}) in $ns shards has $lo to $hi CPU-bound jobs in a shard (at most one apart)"; bad=1; }
		done
	fi
	if st_on shards-quick; then
		# the weights of scripts/ci/times.py are the median of the runs, not the newest (one hosted run is noisy)
		out=$(python3 -I "$REPO/scripts/ci/times.py" --selftest 2>&1) || { echo "FAIL: scripts/ci/times.py --selftest: $out"; bad=1; }
		for ns in 4 5 6 7 8; do
			out=$(env SIFT_FORMAT=2 SIFT_CI_AFFECTED=. SIFT_CI_PG_MAJOR=18 FLAVOUR=18 SIFT_CI_SHARD=all/$ns "$0" --plan quick)
			dup=$(awk '$4 == "after" { c[$1]++ } END { for (k in c) if (c[k] > 1) print k }' <<<"$out")
			[[ -z $dup ]] || { echo "FAIL: shard(s) $dup stack multiple after-pool jobs in all/$ns"; bad=1; }
			oltp_shard=$(( ns >= 6 ? 5 : ns == 5 ? 4 : 1 ))
			for pair in "tap-shell-core/scaling_slope 2" "tap-shell-agg/viability_gate 3" "tap-shell-col/auto_merge/oltp_isolation $oltp_shard" "tap-shell-core/load_gate $ns"; do
				read -r j want <<<"$pair"
				got=$(awk -v j="$j" '$2 == j && $4 == "after" { print $1 }' <<<"$out")
				[[ $got == "$want" ]] || { echo "FAIL: $j must run after the pool on shard $want/$ns (got '${got:-none}')"; bad=1; }
			done
		done
		# The combined and individual plans agree for a pool-only shard and shards with jobs after the pool.
		sq_ks=(1/3 3/3 3/4 3/5 5/5 1/6 3/6 6/6) pids=()
		for i in "${!sq_ks[@]}"; do
			env SIFT_CI_SHARD="${sq_ks[i]}" SIFT_CI_PG_MAJOR=18 FLAVOUR=18 "$0" --plan quick >"$ST/sq.cmp.$i" & pids+=($!)
			(( ${#pids[@]} < 4 )) || { wait ${pids[@]+"${pids[@]}"}; pids=(); }
		done
		wait ${pids[@]+"${pids[@]}"}
		for i in "${!sq_ks[@]}"; do
			k=${sq_ks[i]}
			plan_of quick 18 "$k"
			[[ $PLAN_OUT == "$(<"$ST/sq.cmp.$i")" ]] || { echo "FAIL: the quick plan of shard $k made with all the shards differs from the plan of that shard alone"; bad=1; }
		done
	fi
	if st_on tooling; then
		# the fast gate runs on the release library, on Format 1 and under assertions; the Format 1.0 run queues neither the release library nor its canaries
		# the independent plans below run side by side, and plan18 is reused by the plan-gate and scratch checks
		env SIFT_CI_PG_MAJOR=18 FLAVOUR=18 "$0" --plan quick >"$ST/t.plan18" & p_plan18=$!
		env SIFT_CI_PG_MAJOR=18 SIFT_PREBUILT_RELEASE=/stage "$0" --plan quick >"$ST/t.rel18" & p_rel18=$!
		env SIFT_CI_PG_MAJOR=17 SIFT_PREBUILT_RELEASE=/stage "$0" --plan quick >"$ST/t.rel17" & p_rel17=$!
		env SIFT_CI_PG_MAJOR=18 SIFT_CI_ASSERT=1 SIFT_CI_AFFECTED="$ASSERT_JOBS" SIFT_CI_SHARD=all/2 SIFT_LANES=4 "$0" --plan quick >"$ST/t.assert2" & p_assert2=$!
		env SIFT_CI_PG_MAJOR=18 SIFT_CI_ASSERT=1 SIFT_CI_AFFECTED="$ASSERT_JOBS" SIFT_CI_SHARD=all/3 SIFT_LANES=4 "$0" --plan quick >"$ST/t.assert3" & p_assert3=$!
		env SIFT_CI_PG_MAJOR=18 SIFT_CI_JOBS='^fuzz$' FZ_PREBUILT=/stage/fuzz "$0" --toolchain quick >"$ST/t.tcfuzz" & p_tcfuzz=$!
		env SIFT_CI_PG_MAJOR=18 SIFT_CI_JOBS='^tap-shell-(core/extension_lifecycle|col/tier_pg_upgrade|table/options_cluster|bm25/store/dirchain_crash|col/auto_merge/oltp_isolation)$' "$0" --toolchain quick >"$ST/t.tcnonb" & p_tcnonb=$!
		env SIFT_FORMAT=2 SIFT_CI_PG_MAJOR=18 SIFT_CI_JOBS="$COMPAT_F1_JOBS" "$0" --plan quick >"$ST/t.compatf1" & p_compatf1=$!
		env SIFT_FORMAT=1 SIFT_CI_PG_MAJOR=18 SIFT_PREBUILT_RELEASE=/stage "$0" --plan quick >"$ST/t.f1rel" & p_f1rel=$!
		wait "$p_plan18" || exit 1
		plan18=$(<"$ST/t.plan18")
		PLANS["quick 18 "]=$plan18
		wait "$p_rel18" || { echo "FAIL: --plan quick"; bad=1; }
		wait "$p_rel17" "$p_assert2" "$p_assert3" "$p_tcfuzz" "$p_tcnonb" "$p_compatf1" "$p_f1rel" || bad=1
		out=$(<"$ST/t.rel18")
		[[ $(awk '$1 == "fast-gate-release"' <<<"$out") == *" pool "*"--format release --root /stage"* ]] || { echo "FAIL: the plan has no fast gate on the release library"; bad=1; }
		[[ $(awk '$1 == "compat-f1-fast-gate"' <<<"$out") == *" pool "*"--format f1"* ]] || { echo "FAIL: the plan has no fast gate on Format 1"; bad=1; }
		[[ -z $(awk '$1 ~ /^fast-gate-assert-/' <<<"$out") ]] || { echo "FAIL: the plan queues the fast gate with assertions without the assertion shard"; bad=1; }
		[[ -z $(awk '$1 == "fast-gate-release"' <<<"$plan18") ]] || { echo "FAIL: the plan queues the fast gate on the release library with no staged one"; bad=1; }
		[[ -z $(awk '$1 ~ /^fast-gate/' "$ST/t.rel17") ]] || { echo "FAIL: the plan on PostgreSQL 17 queues a fast gate (it needs extension_control_path)"; bad=1; }
		for ns in 2 3; do
			gate_parts=$(awk '$2 ~ /^fast-gate-assert-/ && $4 == "after" {gsub(/\\/, "", $NF); print $1, $2, $NF}' "$ST/t.assert$ns" | sort)
			if (( ns == 3 )); then
				want_parts=$'1 fast-gate-assert-a 1,6,8\n2 fast-gate-assert-b 2,3,9\n3 fast-gate-assert-c 4,7,10'
			else
				want_parts=$'1 fast-gate-assert-a 1,6,8\n1 fast-gate-assert-c 4,7,10\n2 fast-gate-assert-b 2,3,9'
			fi
			[[ $gate_parts == "$want_parts" ]] || {
				echo "FAIL: assertion all/$ns must isolate fast-gate-assert-{a,b,c} after the pool (got '$gate_parts')"; bad=1
			}
		done
		[[ $(<"$ST/t.tcfuzz") == no ]] ||
			{ echo "FAIL: fuzz with FZ_PREBUILT asks for a toolchain"; bad=1; }
		[[ $(<"$ST/t.tcnonb") == no ]] ||
			{ echo "FAIL: non-building tests ask for a toolchain"; bad=1; }
		out=$(awk '$1 == "compat-f1-fast-gate"' "$ST/t.compatf1")
		[[ $out == *'--format f1 --skip-shapes'* && $out != *$'\n'* ]] ||
			{ echo "FAIL: the compatibility lane must run the Format 1 fast gate once with --skip-shapes"; bad=1; }
		[[ $(awk '$1 ~ /^plan-gate(-table)?$/ {n++} END {print n}' <<<"$plan18") == 2 &&
		   $plan18 == *'--lane stock\,stock-4t\,tuned --runs 0'* && $plan18 == *'--table --lane stock\,tuned --runs 0'* ]] ||
			{ echo "FAIL: the two plan gate jobs must cover all five lanes"; bad=1; }
		[[ -z $(awk '$1 ~ /^(fast-gate-(release|assert-)|perf-gate-)/' "$ST/t.f1rel") ]] || { echo "FAIL: the Format 1.0 plan queues the fast gate on the release library or its canaries"; bad=1; }
		# a released extension script is never edited (an install upgraded in place would miss the change): new objects go into the next version's scripts
		(cd "$REPO" && scripts/build/sha256.sh --quiet -c scripts/release/sql.sha256) || { echo "FAIL: a released sql/pg_sift--*.sql differs from its tag; add the change to the scripts of the next version (a release appends its own scripts to scripts/release/sql.sha256)"; bad=1; }
		# scripts/run/leftovers.allow: a test that exists, an object and a reason on every line
		re='^([a-z0-9_]+): .+ # .+$'
		while IFS= read -r l; do
			[[ -z $l || $l == '#'* ]] && continue
			[[ $l =~ $re && -f $REPO/test/sql/${BASH_REMATCH[1]}.sql ]] || { echo "FAIL: scripts/run/leftovers.allow: \"$l\" is not \"test: regex # reason\" of an existing test"; bad=1; }
		done < "$REPO/scripts/run/leftovers.allow"
	fi
	if st_on portability; then
		# a rule is one grep over the files it reads (a grep per file was 4,169 processes and 20 s): in_files FLAGS ERE FILE... names the files grep FLAGS picks, in the order given
		in_files() { local flags=$1 re=$2; shift 2; (( $# )) || return 0; (cd "$REPO" && grep -s "$flags" -- "$re" "$@") || :; }
		mapfile -t sh < <(git -C "$REPO" ls-files 'scripts/*.sh' 'test/t/*.sh' 'test/t/*.bash')
		# bash 3.2 (stock macOS) exits 0 on the syntax of bash 4: a script that uses it starts with the check that stops it with a message (scripts/ci/: the parts scripts/ci.sh sources, its first command is the check)
		b4='declare -A|local -A|local -n|declare -n|mapfile|readarray|\[\[ -v |\$\{[A-Za-z_]+(,,|\^\^)\}|wait -n|EPOCHSECONDS|EPOCHREALTIME|printf .%\(|&>>|\|&|coproc|;;&|read -[a-zA-Z]*N'
		for f in $(in_files -L 'needs bash 4+' $(in_files -lE "$b4" ${sh[@]+"${sh[@]}"} | grep -v '^scripts/ci/')); do
			echo "FAIL: $f uses bash 4 and lacks the first-line check of scripts/ci.sh"; bad=1
		done
		# a script that makes a temporary file or directory removes it on the way out, also when it is stopped (8,552 entries of /tmp/tmp.* were left by lint and ci helpers)
		for f in $(in_files -LE '^[^#]*\btrap .*\b(EXIT|RETURN)\b' $(in_files -lE '^[^#]*\bmktemp\b' $(git -C "$REPO" ls-files 'scripts/*.sh'))); do
			echo "FAIL: $f calls mktemp and sets no EXIT trap that removes it"; bad=1
		done
		# the checksum tool of macOS is BSD's (`-c --quiet` needs a file operand) and older releases have none: scripts/build/sha256.sh is the one caller (the pattern is split so that this line is not a match)
		h='sha256''sum|md5''sum'
		for f in $(in_files -lE "\\b($h)\\b" ${sh[@]+"${sh[@]}"} | grep -vx scripts/build/sha256.sh); do echo "FAIL: $f calls the system checksum tool; use scripts/build/sha256.sh"; bad=1; done
		# the other tools of macOS are BSD's too: constructs GNU accepts that they reject or print differently, one row per pattern and the portable spelling. The Linux-only scripts and this file (it holds the patterns) are exempt
		bsd=(
			'stat (-c|--format)	a size: wc -c <FILE | tr -d " "'
			"paste -sd('[^']*'|[^ ']*)([|);\"]|\$)	paste wants a file operand: paste -sd, -"
			'seq -s	BSD seq ends the list with the separator: seq 1 N | tr "\n" " "'
			'pg_sift\.so	the module of macOS is pg_sift.dylib: pg_sift$DLSUFFIX (test/t/lib/common.bash)'
		)
		mapfile -t bsd_sh < <(printf '%s\n' ${sh[@]+"${sh[@]}"} | grep -vxE 'scripts/(ci[.]sh|ci/selftest[.]sh|build/apt-install[.]sh|build/isa[.]sh|release[.]sh)')
		for row in ${bsd[@]+"${bsd[@]}"}; do
			IFS=$'\t' read -r re why <<<"$row"
			for f in $(in_files -lE "$re" ${bsd_sh[@]+"${bsd_sh[@]}"}); do echo "FAIL: $f: /$re/ is not portable to macOS; $why"; bad=1; done
		done
		# the python3 of macOS is 3.9: `X | None` in an annotation fails at import there unless the annotations are not evaluated
		for f in $(in_files -L '^from __future__ import annotations' $(in_files -lE '(:|->) *[A-Za-z_.]+(\[[^]]*\])? *\| *None' $(git -C "$REPO" ls-files '*.py'))); do
			echo "FAIL: $f has an annotation 'X | None' and lacks 'from __future__ import annotations' (Python 3.9)"; bad=1
		done
	fi
	if st_on tooling; then
		# the loud failures: bash older than 4 (the check made to fail), and a run that selects no job, stop before anything is built
		# the first command of the script alone, made to fail: a copy of the whole script would run the harness (a copy outside the checkout once left a tree of 41,000 processes)
		first=$(grep -vE '^[[:space:]]*(#|$)' "$0" | head -n 1)
		[[ $first == '((BASH_VERSINFO[0] >= 4))'* ]] || { echo "FAIL: the first command of ci.sh is not the bash 4 check: $first"; bad=1; }
		out=$(bash -c "${first//>= 4/>= 99}" 2>&1) && { echo "FAIL: ci.sh exits 0 on bash older than 4"; bad=1; }
		[[ $out == *'needs bash 4+'* ]] || { echo "FAIL: ci.sh does not say it needs bash 4+: $out"; bad=1; }
		# a copy outside a checkout and a run that has started itself too many times stop before they start anything
		t=$ST/copy.sh; cp "$0" "$t"
		out=$(env -u SIFT_CI_TMP bash "$t" quick 2>&1) && { echo "FAIL: a copy of ci.sh outside a checkout exits 0"; bad=1; }
		[[ $out == *'from the scripts/ of a checkout'* ]] || { echo "FAIL: a copy of ci.sh outside a checkout does not stop with a message: $out"; bad=1; }
		out=$(SIFT_CI_DEPTH=8 "$0" --plan quick 2>&1) && { echo "FAIL: ci.sh exits 0 when it has started itself 8 levels deep"; bad=1; }
		[[ $out == *'levels deep'* ]] || { echo "FAIL: ci.sh does not stop at a depth of 9: $out"; bad=1; }
		# not in the scratch directory and the shard of the run that calls this: a shard may select no job and still builds, in the directory it removes first and at its end
		out=$(env -u SIFT_CI_TMP -u SIFT_CI_SHARD SIFT_CI_JOBS='^none$' "$0" quick 2>&1) && { echo "FAIL: ci.sh exits 0 when no job is selected"; bad=1; }
		[[ $out == *'no test job selected'* ]] || { echo "FAIL: ci.sh does not say that no job is selected: $out"; bad=1; }
		aff_gh=("docs/ANALYTICS.md false" "docs/ARCHITECTURE.md false" "rust/crates/sift-pg-agg-exec/src/lib.rs true" "bench/scaling/run.py true")
		aff_ls=("include/core/sift.h 1" "rust/crates/sift-pg-f1/src/lib.rs 0")
		pids=()
		for i in "${!aff_gh[@]}"; do "$0" affected --github --files ${aff_gh[i]% *} >"$ST/aff.gh.$i" & pids+=($!); done
		for i in "${!aff_ls[@]}"; do "$0" affected --list --files ${aff_ls[i]% *} >"$ST/aff.ls.$i" & pids+=($!); done
		for pg in 17 19 arm; do env SIFT_CI_PG_MAJOR="${pg/arm/18}" FLAVOUR="$pg" "$0" --plan quick >"$ST/t.plan$pg" & pids+=($!); done
		env SIFT_CI_AFFECTED=. SIFT_CI_JOBS='fault/matrix|scaling_slope' SIFT_CI_PG_MAJOR=18 "$0" --plan quick >"$ST/t.planextra" & pids+=($!)
		wait ${pids[@]+"${pids[@]}"}
		for i in "${!aff_gh[@]}"; do   # a job the fast tier cannot run does not build it
			f=${aff_gh[i]}
			fp=$(grep '^fastpg=' "$ST/aff.gh.$i")
			[[ $fp == "fastpg=${f#* }" ]] || { echo "FAIL: affected --github for ${f% *} says '$fp', not fastpg=${f#* }"; bad=1; }
		done
		# the scaling gate is a job of the quick tier only for the files of the geometry (scripts/ci/areas.tsv); a col change alone does not pick it
		[[ -z $(grep scaling_slope <<<"$plan18") ]] || { echo "FAIL: tap-shell-core/scaling_slope is in the quick plan"; bad=1; }
		for i in "${!aff_ls[@]}"; do
			f=${aff_ls[i]}
			n=$(grep -c 'tap-shell-core/scaling_slope' "$ST/aff.ls.$i")
			[[ $n == "${f#* }" ]] || { echo "FAIL: affected for ${f% *} picks the scaling gate $n times, not ${f#* }"; bad=1; }
		done
		# the reaper: a dead run's directory and its postmaster go, a live run's and a failed run's (kept) stay
		t=$ST/reaper; mkdir "$t"; ( exit 0 ) & dead=$!; wait "$dead"
		mkdir -p "$t/sift-ci-$dead/lane1/data" "$t/sift-ci-$$/lane1" "$t/sift-ci-1$dead" "$t/sift-ci-1$dead/data"
		touch "$t/sift-ci-1$dead/kept"
		mkfifo "$t/ready"
		( exec -a postgres bash -c 'echo ready; exec -a postgres sleep 60' ) >"$t/ready" & pm=$!
		read -r _ <"$t/ready"
		data=$t/sift-ci-$dead/lane1/data
		printf '%s\n%s\n' "$pm" "$data" >"$data/postmaster.pid"
		pg_ctl() {
			[[ $* == "-D $data -m fast -w -s stop" && $stop_ok == 1 ]] || return 1
			kill -TERM "$pm"
			wait "$pm" 2>/dev/null
			rm "$data/postmaster.pid"
		}
		stop_ok=0; reap_stale "$t"
		[[ -f $data/postmaster.pid ]] || { echo "FAIL: a dead run's data is removed after a failed shutdown"; bad=1; }
		stop_ok=1; reap_stale "$t"
		unset -f pg_ctl
		[[ ! -e $t/sift-ci-$dead ]] || { echo "FAIL: the directory of a dead run is not reaped"; bad=1; }
		! kill -0 "$pm" 2>/dev/null || { echo "FAIL: the postmaster in the directory of a dead run is not stopped"; bad=1; kill -TERM "$pm"; }
		[[ -d $t/sift-ci-$$ && -d $t/sift-ci-1$dead ]] || { echo "FAIL: the directory of a live run or a kept one is reaped"; bad=1; }
		# the scratch cap of the quick tier is the tmpfs budget of ci.sh in scripts/run/budgets.tsv: a shard that passes it fails
		cap=$(bash -c 'REPO=$1; set -- --plan quick; MODE=$1; usage() { :; }; . "$REPO/scripts/ci/config.sh"; echo "$MAX_MB"' _ "$REPO")
		want=$("$REPO/scripts/run/budget.sh" limits script:ci.sh | cut -d' ' -f2)
		[[ -n $want && $cap == "$want" ]] || { echo "FAIL: the scratch cap of the quick tier (CI_MAX_MB '$cap' in scripts/ci/config.sh) is not the tmpfs budget of script:ci.sh in scripts/run/budgets.tsv ('$want')"; bad=1; }
		# the scratch table (scripts/ci/scratch.tsv): a row is a job of a plan and a number of MB, and scratch_table keeps the row of a job no summary has, replaces a measured one (plus 5%, to ten) and drops one
		# measured under 150 MB; a job that failed only raises its row
		known=$(awk '{ print $1 }' "$ST/t.plan17" "$ST/t.plan18" "$ST/t.plan19" "$ST/t.planarm" "$ST/t.planextra" | sort -u)
		stale=$(grep -v '^#' "$REPO/scripts/ci/scratch.tsv" | cut -f1 | sort | comm -23 - <(echo "$known") | paste -sd' ' -)
		[[ -z $stale ]] || { echo "FAIL: scripts/ci/scratch.tsv has rows for jobs that are in no plan: $stale (scripts/ci.sh --scratch FILE... updates the table)"; bad=1; }
		grep -v '^#' "$REPO/scripts/ci/scratch.tsv" | grep -vE $'^[a-z0-9_/-]+\t[0-9]+$' >/dev/null && { echo "FAIL: scripts/ci/scratch.tsv has a row that is not job, tab, MB"; bad=1; }
		printf '# header\nkept\t500\nreplaced\t900\nshrunk\t400\nraised\t300\nfailsmall\t300\n' >"$ST/table.tsv"
		printf 'replaced\tPASS\t5\t1000\t0\t\nshrunk\tPASS\t5\t120\t0\t\nnew\tPASS\t5\t200\t0\t\nsmall\tPASS\t5\t90\t0\t\nreplaced\tPASS\t5\t800\t0\t\nkept\tFAIL\t5\t10\t0\t\nraised\tFAIL\t5\t700\t0\t\nfailsmall\tFAIL\t5\t200\t0\t\nnewfail\tFAIL\t5\t400\t0\t\n' >"$ST/runs.tsv"
		[[ $(scratch_table "$ST/table.tsv" "$ST/runs.tsv" | paste -sd'|' -) == '# header|replaced	1050|raised	740|kept	500|newfail	420|failsmall	300|new	210' ]] ||
			{ echo "FAIL: scratch_table does not keep, replace and drop rows as measured: $(scratch_table "$ST/table.tsv" "$ST/runs.tsv" | paste -sd'|' -)"; bad=1; }
		# BUDGET_MB scales with CI_MAX_MB when CI_BUDGET_MB is unset (preserving the 1272 MB headroom), so raising CI_MAX_MB does not pin large local runs to 1800 MB
		got=$(bash -c 'REPO=$1; for c in " - -" "14000 -" "14000 3600" "5120 3600"; do
			read -r cm cb <<<"$c"; unset CI_MAX_MB CI_BUDGET_MB; [[ $cm == - ]] || export CI_MAX_MB=$cm; [[ $cb == - ]] || export CI_BUDGET_MB=$cb
			MODE=--plan; SIFT_CI_PG_MAJOR=18; . "$REPO/scripts/ci/config.sh"; printf "%s/%s " "$BUDGET_MB" "$MAX_MB"
		done' _ "$REPO")
		[[ $got == '1800/3072 12728/14000 3600/14000 3600/5120 ' ]] || { echo "FAIL: BUDGET_MB/MAX_MB in scripts/ci/config.sh gives '$got', want '1800/3072 12728/14000 3600/14000 3600/5120 '"; bad=1; }
		# a regression batch that no run has measured counts BATCH_MB, not JOB_MB: the scheduler admits jobs by these estimates, and a batch peaks at several hundred MB
		got=$(bash -c 'REPO=$1; S=$REPO/scripts; set -- --plan quick; MODE=$1; usage() { :; }; for f in affected weights procs skips config jobs; do . "$REPO/scripts/ci/$f.sh"; done
			EST_MB=(); installcheck_batches agg_selftest_a agg_selftest_b >/dev/null; echo "${EST_MB[installcheck-batch1]:-} $BATCH_MB"' _ "$REPO")
		[[ -n ${got% *} && ${got% *} == "${got#* }" ]] || { echo "FAIL: an unmeasured regression batch does not count BATCH_MB in scripts/ci/jobs.sh ('$got')"; bad=1; }
		# the skips of a job: each form of skip line gives its reason, a line that is not a skip gives none, and a skip with no reason is named; the retained summary of a run lists the skips
		# of its jobs and fails when one has no reason. No test script says a skip without one
		t=$ST/skips.log
		printf '%s\n' 'ok 3 # skip needs PostgreSQL 18' '1..0 # SKIP no release tag' 'test/t/x.sh .. skipped: the seeds run in the full tier only' 'SKIP: server is not the ASan flavor' \
			'coldiff: SKIP: no data directory' 'ok 4 - fine' '# NOTICE:  extension "x" already exists, skipping' 'isa_check: ok, 13 objects skipped' >"$t"
		[[ $(job_skips "$t" | paste -sd'|' -) == 'needs PostgreSQL 18|no release tag|the seeds run in the full tier only|server is not the ASan flavor|no data directory' ]] ||
			{ echo "FAIL: job_skips gives '$(job_skips "$t" | paste -sd'|' -)' for the log of five skips and three lines that are none"; bad=1; }
		printf '%s\n' 'ok 5 # skip' '1..0 # SKIP' 'test/t/y.sh .. skipped' 'test/t/y.sh .. skipped: no reason given' 'SKIP' 'SKIP:' >"$t"
		[[ $(job_skips "$t" | grep -cxF "$NO_REASON") == 6 ]] || { echo "FAIL: job_skips does not name the six skips that give no reason: $(job_skips "$t" | paste -sd'|' -)"; bad=1; }
		printf '%s\n' 'ok 1 - fine' 'ok 2 # skip a reason' >"$t"
		[[ $(job_state PASS "$t") == PASS ]] || { echo "FAIL: a job that ran tests and skipped one is not PASS"; bad=1; }
		printf '%s\n' '1..0 # SKIP a reason' >"$t"
		[[ $(job_state PASS "$t") == SKIP && $(job_state FAIL "$t") == FAIL ]] || { echo "FAIL: a job that only skipped is not SKIP, or a failed one is not FAIL"; bad=1; }
		[[ $(job_row a PASS 3 40 "$t") == $'a\tSKIP\t3\t40\t1\ta reason' ]] || { echo "FAIL: job_row is not 'id state seconds peak skips reasons': $(job_row a PASS 3 40 "$t")"; bad=1; }
		printf 'a\tSKIP\t3\t40\t1\ta reason\nb\tPASS\t4\t50\t0\t\n' >"$ST/jobs.tsv"
		out=$(summary_report "$ST/jobs.tsv") || { echo "FAIL: summary_report fails for skips that all give a reason"; bad=1; }
		[[ $out == *'  SKIP a: a reason'* && $out == *'2 jobs: 1 pass, 0 fail, 1 skip; 1 report skips'* ]] || { echo "FAIL: summary_report does not list the skips and count the states: $out"; bad=1; }
		printf 'c\tPASS\t4\t50\t1\t%s\n' "$NO_REASON" >>"$ST/jobs.tsv"
		summary_report "$ST/jobs.tsv" >/dev/null && { echo "FAIL: summary_report passes a skip with no reason"; bad=1; }
		printf '%s\n' 'ok 1' '# SLOPE case_a 3.1 B/row' >"$t"
		[[ $(slope_lines tap-shell-mem/slope-1 "$t") == '  tap-shell-mem/slope-1 # SLOPE case_a 3.1 B/row' ]] || { echo "FAIL: slope_lines does not lead the slope lines of a job whose id has a slash with the job"; bad=1; }
		bad_skips=$(cd "$REPO" && git grep -lE "(# SKIP|^[[:space:]]*skip [0-9]+)[[:space:]'\"]*(;|\$)" -- 'test/t/*.sh' 'test/t/*.bash')
		for f in $bad_skips; do echo "FAIL: $f says a skip and gives no reason"; bad=1; done
		# -h and --help of every subcommand print the header and exit 0 before anything starts (the timeout is for a run that would start)
		TM=(); for tm in timeout gtimeout; do command -v $tm >/dev/null && { TM=($tm 10); break; }; done   # macOS has neither without coreutils
		for m in quick affected stop summary --times --plan --areas-regex; do for h in -h --help; do
			out=$(SIFT_CI_TMP=$ST/help ${TM[@]+"${TM[@]}"} "$0" $m $h 2>&1)
			[[ $? == 0 && $out == '# Single entry point'* ]] || { echo "FAIL: ci.sh $m $h does not print the usage and exit 0"; bad=1; }
		done; done
		[[ ! -e $ST/help ]] || { echo "FAIL: ci.sh --help made a scratch directory"; bad=1; }
	fi
	if st_on formats; then
		# The Format 2.0 run (the default) and the Format 1.0 run (SIFT_FORMAT=1, scripts/ci/format1-skip.txt): the first holds the Format 2.0 tests, the proof of the coverage table and the release library; the second
		# runs on the same staged library everything else (the regression tests, the plan gates, the differential tests, the isolation, crash and standby tests, the fuzzers and the soaks), none of the
		# jobs the first covers, has no empty shard and reads no history of the tags. The compatibility entries and the shards of the first are balanced and read the history only where a job builds an older release
		has_job() { grep -qE "^$1(-[0-9]+)? " <<<"$2"; }
		for m in quick; do
			plan_of $m 18; f2=$PLAN_OUT
			f1=$(env SIFT_FORMAT=1 SIFT_CI_PG_MAJOR=18 FLAVOUR=18 "$0" --plan $m) || { echo "FAIL: formats: SIFT_FORMAT=1 --plan $m"; bad=1; continue; }
			want=(coverage hardened tap-col/f2/wal tap-shell-compat/pg_upgrade/basic tap-shell-compat/matrix release-library-regress
				tap-compat/v51_full tap-shell-compat/upgrade/basic compat-f1-fast-gate
				difftest difftest-bm25 difftest-col difftest-col-tbl difftest-mutants difftest-nopos
				tap-bm25/crash tap-bm25/standby tap-shell-bm25/store/crash tap-shell-col/f2/fsm_slab_chain)
			for j in ${want[@]+"${want[@]}"}; do has_job "$j" "$f2" || { echo "FAIL: formats: the Format 2.0 $m plan lacks $j"; bad=1; }; done
			for t in col/f2/am table/f2/parity; do grep -qE " $t( |\$)" <<<"$f2" || { echo "FAIL: formats: the Format 2.0 $m plan runs no regression test $t"; bad=1; }; done
			for j in coverage plan-gate plan-gate-table difftest-fuzz difftest-fuzz-tbl difftest-txn shapes-matrix shapes-surface \
				soak-col isolation tap-table/basic tap-shell-col/index_crash tap-shell-fault/matrix-smoke-1 tap-shell-fault/matrix-smoke-2; do
				has_job "$j" "$f1" || { echo "FAIL: formats: the Format 1.0 $m plan lacks $j"; bad=1; }
			done
			grep -qE '^coverage .* --check --format f2( |$)' <<<"$f2" || { echo "FAIL: formats: Format 2.0 coverage lacks --format f2"; bad=1; }
			grep -qE '^coverage .* --check --format f1( |$)' <<<"$f1" || { echo "FAIL: formats: Format 1.0 coverage lacks --format f1"; bad=1; }
			grep -qE '^plan-gate .* --format f2 --lane stock\\,stock-4t\\,tuned --runs 0( |$)' <<<"$f2" || { echo "FAIL: formats: Format 2.0 plan-gate lacks --format f2"; bad=1; }
			grep -qE '^plan-gate .* --format f1 --lane stock\\,stock-4t\\,tuned --runs 0( |$)' <<<"$f1" || { echo "FAIL: formats: Format 1.0 plan-gate lacks --format f1"; bad=1; }
			grep -qE '^plan-gate-table .* --format f2 --table --lane stock\\,tuned --runs 0( |$)' <<<"$f2" || { echo "FAIL: formats: Format 2.0 plan-gate-table lacks --format f2"; bad=1; }
			grep -qE '^plan-gate-table .* --format f1 --table --lane stock\\,tuned --runs 0( |$)' <<<"$f1" || { echo "FAIL: formats: Format 1.0 plan-gate-table lacks --format f1"; bad=1; }
			grep -qE '^compat-f1-fast-gate .* --format f1 --skip-shapes( |$)' <<<"$f2" || { echo "FAIL: formats: compat-f1-fast-gate lacks --format f1 --skip-shapes"; bad=1; }
			grep -qE '^installcheck-batch1 ' <<<"$f1" || { echo "FAIL: formats: the Format 1.0 $m plan has no regression batch"; bad=1; }
			for t in table/basic agg/plan/lateral_parallel; do grep -qE " $t( |\$)" <<<"$f1" || { echo "FAIL: formats: the Format 1.0 $m plan runs no regression test $t"; bad=1; }; done
			for j in release-library-regress hardened isa-baseline tools-build format-isolation regress-batch difftest-col difftest-col-tbl difftest-col-selftest tap-col/f2/wal tap-col/f2/minimal_wal tap-compat/v51_full \
				tap-compat/dump_restore_tablespace tap-shell-compat/pg_upgrade/basic tap-shell-compat/matrix tap-shell-compat/old_lib_refusal-1 tap-shell-col/f2/standby \
				tap-shell-col/f2/fsm_slab_chain tap-shell-col/f2/unique_build tap-shell-table/f2/col_delta_batch compat-f1-fast-gate difftest difftest-bm25 difftest-mutants difftest-nopos tap-bm25/crash tap-bm25/standby tap-shell-bm25/store/crash tap-shell-bm25/vacuum/agg_snapshot; do
				! grep -q "^$j " <<<"$f1" || { echo "FAIL: formats: the Format 1.0 $m plan queues $j"; bad=1; }
			done
			! grep -qE '^(installcheck|tap(-shell)?)-(col/f2|table/f2|bm25)/' <<<"$f1" || { echo "FAIL: formats: the Format 1.0 $m plan queues a Format 2 or BM25 job"; bad=1; }
			! awk '$1 ~ /^installcheck-batch/ && / (col\/f2\/|table\/f2\/|bm25\/)/ { found = 1 } END { exit !found }' <<<"$f1" || { echo "FAIL: formats: the Format 1.0 $m plan batches a Format 2 or BM25 SQL test"; bad=1; }
			! grep -qE ' (format2_|table_f2_|stor_f2_|f2_|compat_f1_)' <<<"$f1" || { echo "FAIL: formats: the Format 1.0 $m plan names a test of Format 2.0 or one that sets Format 1 by itself: $(grep -oE ' (format2_|table_f2_|stor_f2_|f2_|compat_f1_)[a-z0-9_]*' <<<"$f1" | sort -u | head -3 | tr '\n' ' ')"; bad=1; }
		done
		# shard_spread FORMAT FLAVOUR N [AFFECTED] [JOBS]: "LOWEST HIGHEST EMPTY" of the lane seconds of the N shards of the quick plan (the jobs after the pool weigh AFTER_LANES times), EMPTY the shards with no job
		shard_spread() {
			local out k j where rest s l lo='' hi=0 empty=0 n
			out=$(env SIFT_FORMAT="$1" ${4:+SIFT_CI_AFFECTED="$4"} ${5:+SIFT_CI_JOBS="$5"} SIFT_CI_PG_MAJOR="${2/arm/18}" FLAVOUR="$2" SIFT_CI_SHARD="all/$3" "$0" --plan quick) || return 1
			for (( k = 1; k <= $3; k++ )); do
				l=0 n=0
				while read -r _ j _ where rest; do
					if [[ $j == installcheck-batch* && ( -n ${4:-} || $1 == 1 ) ]]; then
						s=$(for t in ${rest#*regress }; do echo "${REGRESS_SECS[$t]:-$REGRESS_TEST_SECS}"; done | LC_ALL=C awk '{ s += $1 } END { printf "%.1f", s }')
						batch_weight "$s"; WEIGHT=$BATCH_W
					else
						weight_of "$j" "$2"
					fi
					[[ $where == after ]] && l=$(( l + WEIGHT * AFTER_LANES )) || l=$(( l + WEIGHT ))
					n=$(( n + 1 ))
				done < <(awk -v k=$k '$1 == k' <<<"$out")
				(( n )) || empty=$(( empty + 1 ))
				(( l > hi )) && hi=$l
				[[ -z $lo ]] || (( l < lo )) && lo=$l
			done
			echo "$lo $hi $empty"
		}
		# the plans below are independent and seconds each: they run side by side, their answers are read in the order of the list
		compat_push=$(compat_jobs_push)
		spreads=(2:18:6:: 2:18:5:: 2:18:4:: 1:18:4:: 1:18:3:: 1:18:2::
			2:17:3::$COMPAT_JOBS_17 2:17:2::$COMPAT_JOBS_17 2:19:3::$COMPAT_JOBS 2:19:2::$COMPAT_JOBS 2:arm:3::$COMPAT_JOBS_ARM 2:arm:2::$COMPAT_JOBS_ARM
			2:17:2:$compat_push:$COMPAT_JOBS_17 2:19:2:$compat_push:$COMPAT_JOBS 2:arm:2:$compat_push:$COMPAT_JOBS_ARM) pids=()
		for i in "${!spreads[@]}"; do
			IFS=: read -r fmt fl n aff re <<<"${spreads[i]}"
			shard_spread "$fmt" "$fl" "$n" "$aff" "$re" >"$ST/spread.$i" & pids+=($!)
		done
		wait ${pids[@]+"${pids[@]}"}
		for i in "${!spreads[@]}"; do
			IFS=: read -r fmt fl n aff re <<<"${spreads[i]}"
			read -r lo hi empty <"$ST/spread.$i" || { echo "FAIL: formats: --plan of Format $fmt on $fl in $n shards"; bad=1; continue; }
			(( empty == 0 )) || { echo "FAIL: formats: $empty of the $n shards of the quick plan of Format $fmt on $fl have no job"; bad=1; }
			(( hi * 100 <= lo * 105 )) || { echo "FAIL: formats: the $n shards of the quick plan of Format $fmt on $fl are unbalanced by the weights (heaviest $hi s, lightest $lo s)"; bad=1; }
		done
		# Assertions F2 (3 shards) and F1 (1 or 2 shards) stay balanced within 5% with no empty shard.
		for spec in 2:3 1:2 1:1; do
			fmt=${spec%:*} n=${spec#*:}
			read -r lo hi empty < <(
				out=$(env SIFT_FORMAT="$fmt" SIFT_CI_PG_MAJOR=18 FLAVOUR=18 SIFT_CI_ASSERT=1 SIFT_CI_AFFECTED="$ASSERT_JOBS" SIFT_CI_SHARD="all/$n" "$0" --plan quick) || exit 1
				(
					SIFT_CI_ASSERT=1
					source "$REPO/scripts/ci/weights.sh"
					W_PLAN[fast-gate-assert-a]=180 W_PLAN[fast-gate-assert-b]=195 W_PLAN[fast-gate-assert-c]=190
					lo='' hi=0 empty=0
					for (( k = 1; k <= n; k++ )); do
						l=0 nj=0
						while read -r _ j _ where rest; do
							if [[ $j == installcheck-batch* ]]; then
								s=$(for t in ${rest#*regress }; do echo "${REGRESS_SECS[$t]:-$REGRESS_TEST_SECS}"; done | LC_ALL=C awk '{ s += $1 } END { printf "%.1f", s }')
								batch_weight "$s"; WEIGHT=$BATCH_W
							else
								weight_of "$j" 18
							fi
							[[ $where == after ]] && l=$(( l + WEIGHT * AFTER_LANES )) || l=$(( l + WEIGHT ))
							nj=$(( nj + 1 ))
						done < <(awk -v k=$k '$1 == k' <<<"$out")
						(( nj )) || empty=$(( empty + 1 ))
						(( l > hi )) && hi=$l
						[[ -z $lo ]] || (( l < lo )) && lo=$l
					done
					echo "$lo $hi $empty"
				)
			) || { echo "FAIL: formats: --plan of assertions Format $fmt in $n shards"; bad=1; continue; }
			(( empty == 0 )) || { echo "FAIL: formats: $empty of the $n shards of assertions Format $fmt have no job"; bad=1; }
			(( hi * 100 <= lo * 105 )) || { echo "FAIL: formats: the $n shards of assertions Format $fmt are unbalanced by the weights (heaviest $hi s, lightest $lo s)"; bad=1; }
		done
		# Fetch tag history on each shard that builds an older release.
		# history WANT FAILURE FORMAT FLAVOUR SHARD [MODE JOBS]: `--history` of that shard, side by side with the others, must say WANT
		history_of() { env SIFT_FORMAT="$1" SIFT_CI_JOBS="${5:-}" SIFT_CI_PG_MAJOR="${2/arm/18}" FLAVOUR="$2" SIFT_CI_SHARD="$3" "$0" --history "${4:-quick}"; }
		toolchain_of() { env SIFT_FORMAT="$1" SIFT_CI_JOBS="${5:-}" SIFT_CI_PG_MAJOR="${2/arm/18}" FLAVOUR="$2" SIFT_CI_SHARD="$3" "$0" --toolchain "${4:-quick}"; }
		hists=() pids=()
		history() { history_of "${@:3}" >"$ST/hist.${#hists[@]}" & pids+=($!) hists+=("$1	$2"); }
		toolchain() { toolchain_of "${@:3}" >"$ST/hist.${#hists[@]}" & pids+=($!) hists+=("$1	$2"); }
		for spec in 17:"$COMPAT_JOBS_17" 19:"$COMPAT_JOBS" arm:"$COMPAT_JOBS_ARM"; do
			history no "the compatibility entry of ${spec%%:*} reads the history of the tags" 2 "${spec%%:*}" 1/1 quick "${spec#*:}"
		done
		for k in 1 2; do history no "shard $k/2 of the Format 1.0 run reads the history of the tags" 1 18 $k/2; done
		for k in 1 2 3; do history no "shard $k/3 of the Format 1.0 run reads the history of the tags" 1 18 $k/3; done
		for k in 1 2 3 4; do history no "shard $k/4 of the Format 1.0 run reads the history of the tags" 1 18 $k/4; done
		for k in 3 4; do toolchain no "shard $k/4 of the Format 1.0 run asks for a toolchain" 1 18 $k/4; done
		history no "the untagged upgrade fetches release history" 2 18 1/1 quick '^tap-shell-compat/pg_upgrade/basic$'
		for ns in 5 6; do
			for (( k = 1; k <= ns; k++ )); do
				plan_of quick 18 "$k/$ns"
				if (( k >= 3 )); then
					history no "shard $k/$ns of PG18 F2 fetches release history" 2 18 "$k/$ns"
					toolchain no "shard $k/$ns of PG18 F2 asks for a toolchain" 2 18 "$k/$ns"
				fi
				if [[ $PLAN_OUT == *'tap-shell-compat/old_lib_refusal-'* || $PLAN_OUT == *'tap-shell-compat/matrix '* ||
				      $PLAN_OUT == *'tap-shell-compat/pg_upgrade/v3'* ]]; then
					history yes "shard $k/$ns builds a tagged release but does not fetch its history" 2 18 "$k/$ns"
				fi
				if [[ $PLAN_OUT == *'tap-shell-compat/l1_summary_base '* ]]; then
					history yes "shard $k/$ns builds the library of l1_summary_base but does not fetch its history" 2 18 "$k/$ns"
					[[ $(env SIFT_CI_PG_MAJOR=18 SIFT_CI_SHARD="$k/$ns" "$0" --old-libs quick) == *b3f9c58e77* ]] ||
						{ echo "FAIL: formats: --old-libs of shard $k/$ns does not name the library l1_summary_base builds"; bad=1; }
				fi
			done
		done
		wait ${pids[@]+"${pids[@]}"}
		for i in "${!hists[@]}"; do
			[[ $(<"$ST/hist.$i") == "${hists[i]%%	*}" ]] || { echo "FAIL: formats: ${hists[i]#*	}"; bad=1; }
		done
		# --needs agrees with --toolchain and --history in a single pass
		for k in 1/6 3/6; do
			needs_out=$(env SIFT_CI_PG_MAJOR=18 FLAVOUR=18 SIFT_CI_SHARD="$k" "$0" --needs quick)
			tc_want=$(env SIFT_CI_PG_MAJOR=18 FLAVOUR=18 SIFT_CI_SHARD="$k" "$0" --toolchain quick)
			hist_want=$(env SIFT_CI_PG_MAJOR=18 FLAVOUR=18 SIFT_CI_SHARD="$k" "$0" --history quick)
			[[ $needs_out == *"toolchain=$tc_want"* && $needs_out == *"history=$hist_want"* ]] ||
				{ echo "FAIL: formats: --needs for $k disagrees with --toolchain/--history"; bad=1; }
		done
		# SIFT_LEAKS_SLICE=1/4..4/4 partitions leaks.tests + leaks-asan.tests with 0 drops and 0 duplicates
		leaks_all=$(awk -F'\t' '!/^#/ && NF { print $1 }' "$REPO/scripts/mem/valgrind/leaks.tests" "$REPO/scripts/mem/leaks-asan.tests" | LC_ALL=C sort)
		leaks_got=$(for k in 1 2 3 4; do
			awk -F'\t' -v k="$k" -v n=4 '
				NR == FNR { if ($0 !~ /^#/ && NF >= 2) sec[$1] = $2 + 0; next }
				{ t[FNR] = $1; w[FNR] = ($1 in sec ? sec[$1] : 1); m = FNR }
				END {
					for (i = 1; i <= m; i++) ord[i] = i
					for (i = 1; i <= m; i++)
						for (j = i + 1; j <= m; j++)
							if (w[ord[j]] > w[ord[i]]) { tmp = ord[i]; ord[i] = ord[j]; ord[j] = tmp }
					for (i = 1; i <= m; i++) {
						idx = ord[i]; b = 1
						for (s = 2; s <= n; s++) if (load[s] < load[b]) b = s
						load[b] += w[idx]
						if (b == k) print t[idx]
					}
				}
			' "$REPO/scripts/ci/regress-times.tsv" <(awk -F'\t' '!/^#/ && NF { print $1 }' "$REPO/scripts/mem/valgrind/leaks.tests" "$REPO/scripts/mem/leaks-asan.tests")
		done | LC_ALL=C sort)
		[[ $leaks_all == "$leaks_got" ]] || { echo "FAIL: formats: SIFT_LEAKS_SLICE=1/4..4/4 does not partition leaks-asan tests exactly once"; bad=1; }
		out=$(SIFT_FORMAT=3 "$0" --plan quick 2>&1) && { echo "FAIL: formats: ci.sh accepts SIFT_FORMAT=3"; bad=1; }
		[[ $out == *'SIFT_FORMAT is 2'* ]] || { echo "FAIL: formats: ci.sh does not say which formats SIFT_FORMAT takes: $out"; bad=1; }
		# ci.yml matrix/proof helpers, ambient-format audit, dropped-survivor / lost-format controls, and slope sharding
		"$REPO/scripts/ci/matrix.sh" --selftest >/dev/null & pm_mat=$!
		python3 -I "$REPO/scripts/ci/proof.py" --selftest >/dev/null & pm_prf=$!
		"$REPO/scripts/test/ambient-formats.sh" >/dev/null & pm_amb=$!
		wait "$pm_mat" || { echo "FAIL: formats: scripts/ci/matrix.sh --selftest"; bad=1; }
		wait "$pm_prf" || { echo "FAIL: formats: scripts/ci/proof.py --selftest"; bad=1; }
		wait "$pm_amb" || { echo "FAIL: formats: scripts/test/ambient-formats.sh"; bad=1; }
		python3 -I - "$REPO" "$ST" <<'PY' || { echo "FAIL: formats: ci.yml proof / slope controls failed"; bad=1; }
import json, os, subprocess, sys
from pathlib import Path

repo = Path(sys.argv[1])
st = Path(sys.argv[2])
ci_text = (repo / ".github/workflows/ci.yml").read_text(encoding="utf-8")
proof_text = (repo / ".github/workflows/ci-proof.yml").read_text(encoding="utf-8")
assert "scripts/ci/matrix.sh" in ci_text, "ci.yml missing scripts/ci/matrix.sh call"
assert "scripts/ci/base.sh" in ci_text, "ci.yml missing scripts/ci/base.sh call"
assert "scripts/ci/proof.py scope" in ci_text, "ci.yml missing proof.py scope call"
assert "scripts/ci/base.sh" in proof_text, "ci-proof.yml missing scripts/ci/base.sh call"
assert "scripts/ci/proof.py scope" in proof_text, "ci-proof.yml missing proof.py scope call"
assert "scripts/ci/proof.py run" in proof_text, "ci-proof.yml missing proof.py run call"
assert "Coverage-equivalence proof (PG18)" in proof_text, "ci-proof.yml missing proof job name"
assert "cancel-in-progress: false" in proof_text, "ci-proof.yml must set cancel-in-progress: false"
assert "pg_sift-proof-evidence" in proof_text and "if-no-files-found: error" in proof_text, "proof missing required artifact upload"

def git(cwd, *args):
    env = dict(os.environ, GIT_AUTHOR_NAME="Test", GIT_AUTHOR_EMAIL="test@example.com",
               GIT_COMMITTER_NAME="Test", GIT_COMMITTER_EMAIL="test@example.com")
    return subprocess.run(["git", "-C", str(cwd), *args], capture_output=True, text=True, check=True, env=env)

fx = st / "proof-controls"
fx.mkdir(parents=True, exist_ok=True)
git(fx, "init", "-q")
(fx / "scripts/ci").mkdir(parents=True)
(fx / "test/sql/agg").mkdir(parents=True)
(fx / "test/sql/col/f2").mkdir(parents=True)
(fx / "test/expected/agg").mkdir(parents=True)
(fx / "test/expected/col/f2").mkdir(parents=True)
(fx / "scripts/ci/format1-skip.txt").write_text("col/f2/*\ninstallcheck-col/f2/*\n", encoding="utf-8")
(fx / "scripts/ci/smoke.txt").write_text("", encoding="utf-8")
(fx / "test/sql/agg/demo_old.sql").write_text("SELECT 1;\n", encoding="utf-8")
(fx / "test/expected/agg/demo_old.out").write_text(" ?column? \n----------\n        1\n(1 row)\n", encoding="utf-8")
git(fx, "add", ".")
git(fx, "commit", "-q", "-m", "base")
base_sha = git(fx, "rev-parse", "HEAD").stdout.strip()

# Dropped survivor control -> must fail with unmapped_case
(fx / "test/sql/agg/demo_old.sql").unlink()
(fx / "test/expected/agg/demo_old.out").unlink()
git(fx, "add", "-A")
git(fx, "commit", "-q", "-m", "drop")
drop_sha = git(fx, "rev-parse", "HEAD").stdout.strip()
p_drop = subprocess.run(
    [sys.executable, "-I", str(repo / "scripts/ci/case-ledger.py"), "build",
     "--base", base_sha, "--head", drop_sha, "--repo", str(fx), "--out", str(st / "drop.json")],
    capture_output=True, text=True,
)
assert p_drop.returncode != 0, "dropped survivor control unexpectedly passed"
drop_ledger = json.loads((st / "drop.json").read_text(encoding="utf-8"))
assert any("unmapped_case" in e for e in drop_ledger["errors"]), f"expected unmapped_case: {drop_ledger['errors']}"

# Lost format control -> must fail with lost_variant_tuple
(fx / "test/sql/col/f2/demo_moved.sql").write_text("SELECT 1;\n", encoding="utf-8")
(fx / "test/expected/col/f2/demo_moved.out").write_text(" ?column? \n----------\n        1\n(1 row)\n", encoding="utf-8")
git(fx, "add", "-A")
git(fx, "commit", "-q", "-m", "move-f2-only")
lost_sha = git(fx, "rev-parse", "HEAD").stdout.strip()
(st / "map.json").write_text(json.dumps([{"old_case": "sql:agg/demo_old", "new_case": "sql:col/f2/demo_moved"}]), encoding="utf-8")
p_lost = subprocess.run(
    [sys.executable, "-I", str(repo / "scripts/ci/case-ledger.py"), "build",
     "--base", base_sha, "--head", lost_sha, "--repo", str(fx), "--mapping", str(st / "map.json"), "--out", str(st / "lost.json")],
    capture_output=True, text=True,
)
assert p_lost.returncode != 0, "lost format control unexpectedly passed"
lost_ledger = json.loads((st / "lost.json").read_text(encoding="utf-8"))
assert any("lost_variant_tuple" in e for e in lost_ledger["errors"]), f"expected lost_variant_tuple: {lost_ledger['errors']}"

# Paired and standalone slope selection: 68 named F2 cases across 4 shards via slope.py + F1 controls
f2_cases = [l.split("\t")[0] for l in (repo / "test/mem/slope.tsv").read_text(encoding="utf-8").splitlines() if l.strip() and not l.startswith("#")]
f1_cases = [l.split("\t")[0] for l in (repo / "test/mem/slope-f1.tsv").read_text(encoding="utf-8").splitlines() if l.strip() and not l.startswith("#")]
assert len(f2_cases) == 68 and len(set(f2_cases)) == 68, f"expected 68 unique F2 slope cases, got {len(f2_cases)}"
assert len(f1_cases) >= 4 and len(set(f1_cases)) == len(f1_cases), f"unexpected F1 slope cases: {f1_cases}"
shards = {}
for k in range(1, 5):
    p = subprocess.run([sys.executable, "-I", str(repo / "scripts/mem/slope.py"), "list", "--shard", f"{k}/4"], capture_output=True, text=True, check=True)
    shards[k] = [l.strip() for l in p.stdout.splitlines() if l.strip()]
flat = [n for v in shards.values() for n in v]
assert len(flat) == 68 and set(flat) == set(f2_cases) and all(len(v) > 0 for v in shards.values()), f"unbalanced slope shards: {shards}"
PY
	fi
	# the process count is back to where it started: nothing a check began is left running
	leaked=$(for p in $(descendants $$); do [[ $p == "$BASHPID" || $before == *" $p "* ]] || ps -o pid=,args= -p "$p" 2>/dev/null; done)
	[[ -z $leaked ]] || { echo "FAIL: processes left running by the checks: $leaked"; bad=1; }
	(( bad )) || echo "plan-selftest (${ST_ONLY[*]:-all parts}): the plans of PostgreSQL 16, 17 and 18 install no flavor while the lanes run; every file and job is in scripts/ci/areas.tsv; the shards, the portability of the scripts and the loud failures hold"
	exit $bad
fi
