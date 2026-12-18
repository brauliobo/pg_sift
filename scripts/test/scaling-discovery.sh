#!/usr/bin/env bash
# Offline verification of scaling gate discovery, named-ID matching and status propagation:
# - scripts/run/par-sorts-gate.py and test/scaling/group_scale.py resolve defaults from repo root across working directories
# - missing TSV, empty match and duplicate IDs fail nonzero
# - test/t/agg/par_sorts.sh and test/t/agg/viability_gate.sh compare named IDs (not counts) and propagate list/run errors
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
tmp=$(mktemp -d "${SIFT_TMP:-${TMPDIR:-$REPO}}/scaling-discovery.XXXXXX") || exit 1
trap 'rm -rf "$tmp"' EXIT

bad=0
fail() { echo "FAIL: $*"; bad=1; }

expected_sorts=$'pairsort_query_many_runs\npar_group_unique_int\ndu64g_sparse_groups\nhybrid_agg_rescan\npar_count_distinct_int\npar_group_radix_files'
expected_groups=$'g2_numeric\ng2_uuid\ng2_interval\ng2_minmax_text\ng4_gen_stale\ng4_gen_array_agg\ng4_gen_sorted3\ng5_unique_int\ng3_pct_unnest\ng3_pct_unnest_one\ng10_unique_int\ng4_gen_jsonb_agg\ng4_gen_json_agg\ng4_gen_distinct\ng4_gen_orderby\ng4_gen_within\ng4_gen_grand_total\ng4_gen_topn_lock'

mkdir -p "$tmp/other_cwd"

# 1. Default discovery from two working directories without env overrides
for wd in "$REPO" "$tmp/other_cwd"; do
	out=$(cd "$wd" && env -u PAR_SORTS_TSV python3 -I "$REPO/scripts/run/par-sorts-gate.py" list 2>"$tmp/err")
	rc=$?
	if (( rc != 0 )) || [[ $out != "$expected_sorts" ]]; then
		fail "par-sorts-gate.py list from $wd: rc=$rc out=[$out] err=[$(cat "$tmp/err")]"
	fi

	out=$(cd "$wd" && env -u GROUP_SCALE_TSV python3 -I "$REPO/test/scaling/group_scale.py" list 2>"$tmp/err")
	rc=$?
	if (( rc != 0 )) || [[ $out != "$expected_groups" ]]; then
		fail "group_scale.py list from $wd: rc=$rc out=[$out] err=[$(cat "$tmp/err")]"
	fi
done

# 2. Negative checks for Python entry points: missing TSV, empty match, duplicate ID
dup_sorts=$tmp/dup_sorts.tsv
printf 'dup_a\tmem\t100\tnone\t128\t0\t\tselect 1;\ndup_a\tmem\t100\tnone\t128\t0\t\tselect 1;\n' >"$dup_sorts"
dup_groups=$tmp/dup_groups.tsv
printf 'dup_g\t2\tselect 1\t\ndup_g\t2\tselect 1\t\n' >"$dup_groups"

nopg=$tmp/nopg
mkdir -p "$nopg"
cat >"$nopg/psql" <<'EOF'
#!/usr/bin/env bash
echo "ERROR: stub psql should not be reached" >&2
exit 1
EOF
chmod +x "$nopg/psql"

check_py_reject() {
	local label=$1
	shift
	local out rc
	out=$(PATH="$nopg:$PATH" timeout 3 "$@" 2>&1)
	rc=$?
	if (( rc == 0 )) || (( rc == 124 )) || [[ $out == *"stub psql should not be reached"* ]]; then
		fail "$label: expected immediate validation rejection (rc=$rc)"
	fi
}

for mode in list run; do
	check_py_reject "par-sorts-gate.py $mode missing TSV" \
		env PAR_SORTS_TSV="$tmp/absent.tsv" python3 -I "$REPO/scripts/run/par-sorts-gate.py" "$mode"
	check_py_reject "par-sorts-gate.py $mode empty match" \
		env -u PAR_SORTS_TSV python3 -I "$REPO/scripts/run/par-sorts-gate.py" "$mode" --only '^no_such_case$'
	check_py_reject "par-sorts-gate.py $mode duplicate ID" \
		env PAR_SORTS_TSV="$dup_sorts" python3 -I "$REPO/scripts/run/par-sorts-gate.py" "$mode"

	check_py_reject "group_scale.py $mode missing TSV" \
		env GROUP_SCALE_TSV="$tmp/absent.tsv" python3 -I "$REPO/test/scaling/group_scale.py" "$mode"
	check_py_reject "group_scale.py $mode empty match" \
		env -u GROUP_SCALE_TSV python3 -I "$REPO/test/scaling/group_scale.py" "$mode" --only '^no_such_case$'
	check_py_reject "group_scale.py $mode duplicate ID" \
		env GROUP_SCALE_TSV="$dup_groups" python3 -I "$REPO/test/scaling/group_scale.py" "$mode"
done

# 3. Stubbed offline checks for test/t/agg/par_sorts.sh and test/t/agg/viability_gate.sh
bin=$tmp/bin
mkdir -p "$bin" "$tmp/pg" "$tmp/root"

cat >"$bin/pg_config" <<EOF
#!/usr/bin/env bash
case \${1:-} in
	--version) echo "PostgreSQL 18.0" ;;
	--sharedir|--pkglibdir) echo "$tmp/pg" ;;
	*) echo "$tmp/pg" ;;
esac
EOF

cat >"$bin/initdb" <<'EOF'
#!/usr/bin/env bash
d=
while (($#)); do
	case $1 in
		-D) d=$2; shift 2 ;;
		-D*) d=${1#-D}; shift ;;
		*) shift ;;
	esac
done
mkdir -p "$d/base"
: >"$d/postgresql.conf"
echo 18 >"$d/PG_VERSION"
EOF

cat >"$bin/pg_ctl" <<'EOF'
#!/usr/bin/env bash
d= log= action=
while (($#)); do
	case $1 in
		-D) d=$2; shift 2 ;;
		-l) log=$2; shift 2 ;;
		start|stop) action=$1; shift ;;
		-m|-t) shift 2 ;;
		*) shift ;;
	esac
done
case $action in
	start)
		mkdir -p "$d"
		printf '999999\n%s\n' "$d" >"$d/postmaster.pid"
		[[ -z $log ]] || : >"$log"
		;;
	stop)
		rm -f "$d/postmaster.pid"
		;;
esac
EOF

cat >"$bin/psql" <<'EOF'
#!/usr/bin/env bash
for a in "$@"; do
	case $a in
		*"SHOW debug_assertions"*) echo off; exit 0 ;;
	esac
done
exit 0
EOF

cat >"$bin/python3" <<'EOF'
#!/usr/bin/env bash
# Stub python3 for TAP gate wrapper scenarios: STUB_LIST_OUT, STUB_LIST_RC, STUB_RUN_OUT, STUB_RUN_RC
cmd=
for a in "$@"; do
	case $a in list|run) cmd=$a; break ;; esac
done
case $cmd in
	list)
		[[ -z ${STUB_LIST_OUT:-} ]] || printf '%s\n' "$STUB_LIST_OUT"
		exit "${STUB_LIST_RC:-0}"
		;;
	run)
		[[ -z ${STUB_RUN_OUT:-} ]] || printf '%s\n' "$STUB_RUN_OUT"
		exit "${STUB_RUN_RC:-0}"
		;;
	*)
		echo "unexpected stub python3 args: $*" >&2
		exit 2
		;;
esac
EOF

chmod +x "$bin"/*

run_tap() {
	local script=$1 expect_ok=$2 label=$3
	shift 3
	local tap_tmp=$tmp/tap_${RANDOM}_${BASHPID}
	mkdir -p "$tap_tmp"
	local out rc
	out=$(env PATH="$bin:$PATH" SIFT_REPO="$REPO" SIFT_ROOT="$tmp/root" SIFT_TMP="$tap_tmp" SIFT_PORT=56200 "$@" \
		bash "$REPO/$script" 2>&1)
	rc=$?
	rm -rf "$tap_tmp"
	if [[ $expect_ok == pass && $rc -ne 0 ]]; then
		fail "$script ($label): expected pass, got rc=$rc"$'\n'"$out"
	elif [[ $expect_ok == fail && $rc -eq 0 ]]; then
		fail "$script ($label): expected fail, got rc=0"$'\n'"$out"
	fi
}

ps_ok=$'CASE alpha | 10.0 | 10.0 | 10.0 | a_mem 1.00 | b_exact 0.0 | b_rss 0.0 | temp 0 tmp_x 0.00 | a_time 1.00 | cap 1.0/9.0 | files_at_once 0 left 0 leaks 0 | PASS\nCASE beta | 10.0 | 10.0 | 10.0 | a_mem 1.00 | b_exact 0.0 | b_rss 0.0 | temp 0 tmp_x 0.00 | a_time 1.00 | cap 1.0/9.0 | files_at_once 0 left 0 leaks 0 | PASS'
ps_dup=$'CASE alpha | 10.0 | 10.0 | 10.0 | PASS\nCASE alpha | 10.0 | 10.0 | 10.0 | PASS'
ps_wrong=$'CASE alpha | 10.0 | 10.0 | 10.0 | PASS\nCASE gamma | 10.0 | 10.0 | 10.0 | PASS'
ps_trunc=$'CASE alpha | 10.0 | 10.0 | 10.0 | PASS'

vg_ok=$'GATE_HEADER case | verdict\nGATE_ROW alpha | 5.0MB | PASS\nGATE_ROW beta | 5.0MB | PASS'
vg_dup=$'GATE_HEADER case | verdict\nGATE_ROW alpha | 5.0MB | PASS\nGATE_ROW alpha | 5.0MB | PASS'
vg_wrong=$'GATE_HEADER case | verdict\nGATE_ROW alpha | 5.0MB | PASS\nGATE_ROW gamma | 5.0MB | PASS'
vg_trunc=$'GATE_HEADER case | verdict\nGATE_ROW alpha | 5.0MB | PASS'

(
	bad=0
	run_tap test/t/agg/par_sorts.sh pass "clean pass" \
		STUB_LIST_OUT=$'alpha\nbeta' STUB_LIST_RC=0 STUB_RUN_OUT="$ps_ok" STUB_RUN_RC=0
	run_tap test/t/agg/par_sorts.sh fail "both list and run fail empty" \
		STUB_LIST_OUT='' STUB_LIST_RC=1 STUB_RUN_OUT='' STUB_RUN_RC=1
	run_tap test/t/agg/par_sorts.sh fail "empty match" \
		STUB_LIST_OUT='' STUB_LIST_RC=0 STUB_RUN_OUT='' STUB_RUN_RC=0
	run_tap test/t/agg/par_sorts.sh fail "duplicate row hides missing case" \
		STUB_LIST_OUT=$'alpha\nbeta' STUB_LIST_RC=0 STUB_RUN_OUT="$ps_dup" STUB_RUN_RC=0
	run_tap test/t/agg/par_sorts.sh fail "duplicate ID in list" \
		STUB_LIST_OUT=$'alpha\nalpha' STUB_LIST_RC=0 STUB_RUN_OUT="$ps_dup" STUB_RUN_RC=0
	run_tap test/t/agg/par_sorts.sh fail "mismatched case ID" \
		STUB_LIST_OUT=$'alpha\nbeta' STUB_LIST_RC=0 STUB_RUN_OUT="$ps_wrong" STUB_RUN_RC=0
	run_tap test/t/agg/par_sorts.sh fail "truncated run" \
		STUB_LIST_OUT=$'alpha\nbeta' STUB_LIST_RC=0 STUB_RUN_OUT="$ps_trunc" STUB_RUN_RC=0
	run_tap test/t/agg/par_sorts.sh fail "late error after all rows pass" \
		STUB_LIST_OUT=$'alpha\nbeta' STUB_LIST_RC=0 STUB_RUN_OUT="$ps_ok" STUB_RUN_RC=1
	run_tap test/t/agg/par_sorts.sh fail "list error with matching output" \
		STUB_LIST_OUT=$'alpha\nbeta' STUB_LIST_RC=1 STUB_RUN_OUT="$ps_ok" STUB_RUN_RC=0
	exit "$bad"
) &
p_ps=$!

(
	bad=0
	run_tap test/t/agg/viability_gate.sh pass "clean pass" \
		STUB_LIST_OUT=$'alpha\nbeta' STUB_LIST_RC=0 STUB_RUN_OUT="$vg_ok" STUB_RUN_RC=0
	run_tap test/t/agg/viability_gate.sh fail "both list and run fail empty" \
		STUB_LIST_OUT='' STUB_LIST_RC=1 STUB_RUN_OUT='' STUB_RUN_RC=1
	run_tap test/t/agg/viability_gate.sh fail "empty match" \
		STUB_LIST_OUT='' STUB_LIST_RC=0 STUB_RUN_OUT='' STUB_RUN_RC=0
	run_tap test/t/agg/viability_gate.sh fail "duplicate row hides missing case" \
		STUB_LIST_OUT=$'alpha\nbeta' STUB_LIST_RC=0 STUB_RUN_OUT="$vg_dup" STUB_RUN_RC=0
	run_tap test/t/agg/viability_gate.sh fail "duplicate ID in list" \
		STUB_LIST_OUT=$'alpha\nalpha' STUB_LIST_RC=0 STUB_RUN_OUT="$vg_dup" STUB_RUN_RC=0
	run_tap test/t/agg/viability_gate.sh fail "mismatched case ID" \
		STUB_LIST_OUT=$'alpha\nbeta' STUB_LIST_RC=0 STUB_RUN_OUT="$vg_wrong" STUB_RUN_RC=0
	run_tap test/t/agg/viability_gate.sh fail "truncated run" \
		STUB_LIST_OUT=$'alpha\nbeta' STUB_LIST_RC=0 STUB_RUN_OUT="$vg_trunc" STUB_RUN_RC=0
	run_tap test/t/agg/viability_gate.sh fail "late error after all rows pass" \
		STUB_LIST_OUT=$'alpha\nbeta' STUB_LIST_RC=0 STUB_RUN_OUT="$vg_ok" STUB_RUN_RC=1
	run_tap test/t/agg/viability_gate.sh fail "list error with matching output" \
		STUB_LIST_OUT=$'alpha\nbeta' STUB_LIST_RC=1 STUB_RUN_OUT="$vg_ok" STUB_RUN_RC=0
	exit "$bad"
) &
p_vg=$!

wait "$p_ps" || bad=1
wait "$p_vg" || bad=1

(( bad )) || echo "scaling-discovery: ok"
exit "$bad"
