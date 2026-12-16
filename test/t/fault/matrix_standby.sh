#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# The fault matrix with a physical standby: for each operation family the primary is stopped in the middle and after the last directory update of the operation (sift.test_crash_dir) by an
# ERROR and by a SIGKILL of the backend (the server restarts and replays its WAL), the standby replays everything, and on the standby every sift index verifies (heapallindexed), the
# store check passes and the answers through the indexes equal the plain plan's and what the table held before; the operation runs again on the primary and the standby follows. The
# standby is promoted at the end and the same checks pass on it. SIFT_FAULT_ONLY (a regex of the operation names) picks the families, SIFT_FAULT_SLICE=K/N the Kth of N slices of them
# (every Nth family of the list of the families and then the gates).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# Format 1: the families of Format 1 segments, tombstones and tables; the f2_* families ask for Format 2 themselves (test/t/lib/crash_scenarios.bash)
node_init cm 1 "sift.test_create_format1 = on
wal_consistency_checking = 'generic'
autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0
shared_buffers = 64MB"
node_start cm || bail "start failed"
D=$(dir cm)
SIFT_TMP=$D leak_expect 400 'terminated by signal 9|terminating connection'
sql cm "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"
TIER=$(knob SIFT_FAULT_TIER full quick)
[[ $TIER != quick || -z ${SIFT_FAULT_ONLY:-} ]] || SCENARIO_SCALE=3
. "${SIFT_REPO:?}/test/t/lib/crash_scenarios.bash"
node_clone cm sb 2 "sift.async_maintenance = off
wal_retrieve_retry_interval = 100ms" || bail "standby failed"
node_start sb || bail "standby start failed"

FAMILIES=(bm25_promote bm25_merge col_promote col_merge scope_build scope_refill vacuum tbl_seal scope_cic reindex_col reindex_scope_c tbl_copy alter_refresh)
GATE_FAMILIES=(tbl_tomb:tombwrite tbl_tomb:tombmerge tbl_seal:tombrewrite tbl_copy:load f2_vacuum:f2manifest f2_compact:f2compact f2_tier:f2tier f2_scope_build:f2scope
	f2_col_delta:f2coldelta f2_col_cic:f2manifest f2_reindex_c:f2manifest f2_scope_cic:f2manifest)
declare -A SETUP OP
SLICE=${SIFT_FAULT_SLICE:-1/1} picked=0
mine() { (( picked++ % ${SLICE#*/} == ${SLICE%/*} - 1 )); } # the family is of this slice (the turns of the quick tier count every family, so that the slices run the rows of the whole)
for row in "${SCENARIOS[@]}"; do IFS='~' read -r name setup op <<<"$row"; SETUP[$name]=$setup; OP[$name]=$op; done

on_standby() { # the checks of a healthy node on the standby: indexes verify, store check, answers equal REF through the indexes and without
	local plain idx
	sql sb "$(verify_sql "${name:-}")" >&2 || return 1
	plain=$(sql sb "${PLAIN[@]}" "$QA" "$QB" 2>&1)
	[[ $plain == "$REF" ]] || { diag "the plain answers of the standby are not the primary's: $plain"; return 1; }
	idx=$(sql sb "${IDX[@]}" "$QA" "$QB" 2>&1)
	[[ $idx == "$plain" ]] || { diag "the answers through the indexes of the standby differ from its plain plan"; return 1; }
	[[ $(sql sb "SELECT count(*) FROM pg_class WHERE relname = 'tbl'") == 0 ]] ||
		[[ $(sql sb "$QT tbl") == "$(sql cm "$QT tbl_h")" ]] || { diag "the sift_table of the standby differs from the heap twin of the primary"; return 1; }
}
catch_up() { catchup cm sb; }
drop_invalid() { # an INVALID index (a build that was stopped) is dropped as an operator does, the one another depends on after it
	local ix
	for _ in 1 2 3; do
		for ix in $(sql cm "SELECT i.indexrelid::regclass FROM pg_index i WHERE NOT i.indisvalid"); do sql cm "DROP INDEX CONCURRENTLY $ix" >/dev/null 2>&1; done
	done
}

# the quick tier runs one diagonal of the (update, fault) square of a family: error in the middle and kill at the end, or kill in the middle and error at the end, by turns, so that
# every update and every fault is run in each family and all four combinations in the matrix as a whole, and one of the two faults of each gate (cancel and an immediate stop by turns); the full tier runs them all
last_name=
fi=0
for name in "${FAMILIES[@]}"; do
	[[ -z ${SIFT_FAULT_ONLY:-} || $name =~ $SIFT_FAULT_ONLY ]] || continue
	(( ++fi ))
	mine || continue
	fresh "${SETUP[$name]}" || bail "$name: setup"
	last_name=$name
	k=$(op_stmts "$name"; sql cm "${OPS[@]}" "SELECT sift._test_dir_updates()" | tail -1) || bail "$name: the operation failed in a clean state"
	(( k > 0 )) || continue
	for n in $(( (k + 1) / 2 )) "-$k"; do
		for kind in 1 0; do
			[[ $TIER == full ]] || (( (n > 0) == ((fi + (kind == 1)) % 2) )) || continue
			fresh "${SETUP[$name]}" || bail "$name: setup"
			last_name=$name
			REF=$(sql cm "${PLAIN[@]}" "$QA" "$QB" 2>&1)
			op_stmts "$name"
			sql cm "SET sift.test_crash_dir = $n" "SET sift.test_crash_kind = $kind" "${OPS[@]}" >/dev/null 2>&1
			if [[ $kind == 0 ]]; then
				wait_for "! kill -0 \"\$(head -1 \"$D/data/postmaster.pid\" 2>/dev/null)\" 2>/dev/null" 10
				node_start cm || { not_ok "$name, update $n, kind $kind: the primary did not restart"; diag "$(tail -20 "$D/postgres.log")"; continue; }
			fi
			drop_invalid
			catch_up
			if on_standby; then
				op_stmts "$name"; sql cm "${OPS[@]}" >/dev/null && catch_up && on_standby && ok "$name, update $n, $([[ $kind == 1 ]] && echo error || echo kill): the standby verifies, answers equal, and follows the operation run again" ||
					not_ok "$name, update $n, kind $kind: after the operation run again"
			else
				not_ok "$name, update $n, kind $kind: on the standby after the fault"
			fi
		done
	done
done

# the operations with no directory update of their own, stopped at their gates (a cancel, an immediate shutdown of the primary)
gi=0
for row in "${GATE_FAMILIES[@]}"; do
	name=${row%:*} gname=${row#*:}
	[[ -z ${SIFT_FAULT_ONLY:-} || $name =~ $SIFT_FAULT_ONLY ]] || continue
	(( ++gi ))
	mine || continue
	for fault in cancel immediate; do
		[[ $TIER == full || $fault == $([[ $((gi % 2)) == 1 ]] && echo cancel || echo immediate) ]] || continue
		fresh "${SETUP[$name]}" || bail "$name: setup"
		last_name=$name
		REF=$(sql cm "${PLAIN[@]}" "$QA" "$QB" 2>&1)
		gate_spec "$gname"
		[[ $name != f2_compact ]] || GATE_SET+=("SET sift.standby_conflicts = off")
		sql cm "SELECT $GATE_LOCK, pg_sleep(600)" >/dev/null 2>&1 &
		hold=$!
		wait_for "[[ -n \$(sql cm \"SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND $GATE_COND AND granted\") ]]" 30 || bail "$name: the gate was not taken"
		op_stmts "$name"
		sql cm "${GATE_SET[@]}" "${OPS[@]}" >/dev/null 2>&1 &
		op=$!
		wait_for "[[ -n \$(sql cm \"SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND $GATE_COND AND NOT granted\") ]]" 60 || { not_ok "$name, gate $gname: not reached"; continue; }
		if [[ $fault == cancel ]]; then
			sql cm "SELECT pg_cancel_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND $GATE_COND AND NOT granted" >/dev/null
			wait "$op" 2>/dev/null
			sql cm "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND $GATE_COND AND granted" >/dev/null
		else
			pg_ctl -D "$D/data" -m immediate -w stop >/dev/null 2>&1
			node_start cm || { not_ok "$name, gate $gname: the primary did not restart"; continue; }
		fi
		wait 2>/dev/null
		drop_invalid
		catch_up
		if on_standby; then
			sql cm "${OPS[@]}" >/dev/null && catch_up && on_standby && ok "$name, gate $gname, $fault: the standby verifies, answers equal, and follows the operation run again" ||
				not_ok "$name, gate $gname, $fault: after the operation run again"
		else
			not_ok "$name, gate $gname, $fault: on the standby after the fault"
		fi
	done
done

node_promote sb
wait_for "[[ \$(sql sb \"SELECT pg_is_in_recovery()\") == f ]]" 60 || bail "the standby did not promote"
if sql sb "$(verify_sql "$last_name")" >&2; then ok "the promoted standby verifies every index"; else not_ok "the promoted standby does not verify"; fi
done_testing
finish
