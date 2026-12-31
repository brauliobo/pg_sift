#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# The background workers of the maintenance, stopped in the middle of a step: a maintenance worker of a Format 1 sift_col index (the format whose worker promotes) held when it enters its promote phase (sift.test_progress_gate, a gate of the
# worker only, no sleep), the worker that flushes the slab of a Format 2 sift_col index held where the flush starts (sift.test_phase_gate, the gate of the slab flush; the statements of the test
# turn it off for themselves), and the worker that promotes a sealed buffer of a BM25 index held in its step (sift.test_step_gate), each ended by a terminate of the worker and by an
# immediate shutdown of the server. Afterwards nobody holds a lock, no progress slot is left, the index verifies, the answers through it are the table's, and the maintenance resumes: the
# next request starts a worker that finishes what is due (no write buffer rows left in the sift_col index, no slab left of the Format 2 one, no sealed buffer left of the BM25 index).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# One maintenance worker at a time so terminating the gated worker leaves no sibling worker napping to re-claim the index before the lock check.
node_init wk 1 "autovacuum = off
sift.test_col_net = off
sift.maintenance_naptime = 200
sift.max_maint_workers = 1
max_worker_processes = 8"
node_start wk || bail "start failed"
D=$(dir wk)
SIFT_TMP=$D leak_expect 20 'terminated by signal 9|terminating connection|terminating background worker'
sql wk "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

COL_ROWS=$(knob SIFT_FAULT_WORKER_ROWS 20000 6500)
setup() { # KIND: a fresh table with an index of the kind
	sql wk "DROP TABLE IF EXISTS facts, docs CASCADE" >/dev/null
	case $1 in
		col) sql wk "SET sift.test_create_format1 = on" "CREATE TABLE facts (id int, key int, amount numeric(10,2), pad text)" \
			"INSERT INTO facts SELECT g, g % 1000, g % 997, repeat('x', 150) FROM generate_series(1, $COL_ROWS) g" \
			"CREATE INDEX facts_idx ON facts USING sift_col (id, key, amount)" "VACUUM facts" >/dev/null ;;
		col_f2) sql wk "SET sift.test_create_format1 = off" "CREATE TABLE facts (id int, key int, amount numeric(10,2), pad text)" \
			"INSERT INTO facts SELECT g, g % 1000, g % 997, repeat('x', 150) FROM generate_series(1, $COL_ROWS) g" \
			"CREATE INDEX facts_idx ON facts USING sift_col (id, key, amount)" "VACUUM facts" >/dev/null ;;
		bm25) sql wk "CREATE TABLE docs (id int, body text)" "CREATE INDEX docs_idx ON docs USING sift (body) WITH (write_buffer_limit = 256)" >/dev/null ;;
	esac
}
trigger() { # KIND: makes the worker start
	case $1 in
		col) sql wk "UPDATE facts SET amount = amount + 1 WHERE id % 100 = 1" "DELETE FROM facts WHERE id % 100 = 51" \
			"INSERT INTO facts SELECT 100000 + g, g % 1000, g % 997, repeat('x', 150) FROM generate_series(1, 600) g" "VACUUM facts" >/dev/null ;;
		col_f2) sql wk "SET sift.test_phase_gate = 0" "UPDATE facts SET amount = amount + 1 WHERE id % 100 = 1" "DELETE FROM facts WHERE id % 100 = 51" \
			"INSERT INTO facts SELECT 100000 + g, g % 1000, g % 997, repeat('x', 150) FROM generate_series(1, 600) g" \
			"SELECT sift._test_maint_enqueue('facts_idx'::regclass::oid, 1)" >/dev/null ;;
		# The first batch seals a buffer and two batches stay below the inserter's self-promotion threshold.
		bm25) sql wk "INSERT INTO docs SELECT i, 'alpha' || i % 5 || ' beta' || i % 11 FROM generate_series(1, 6000) i" >/dev/null ;;
	esac
}
configure() { # KIND on|off
	local setting
	if [[ $2 == on ]]; then
		case $1 in
			col) setting='sift.test_progress_gate = 1' ;;
			col_f2) setting='sift.test_phase_gate = 7000' ;;
			bm25) setting='sift.test_step_gate = on' ;;
		esac
		sql wk "ALTER DATABASE postgres SET sift.async_maintenance = on" "ALTER DATABASE postgres SET $setting" >/dev/null
	else
		sql wk "ALTER DATABASE postgres RESET sift.test_progress_gate" "ALTER DATABASE postgres RESET sift.test_step_gate" "ALTER DATABASE postgres RESET sift.test_phase_gate" >/dev/null
	fi
}
# the advisory lock the worker of each kind waits for at its gate, and the condition of pg_locks that finds it
LOCK_col="pg_advisory_lock(20983, 12)" LOCK_col_f2="pg_advisory_lock($((7000 + $(phase SIFT_F2_GATE_SLAB_FLUSH))))" LOCK_bm25="pg_advisory_lock(20983, 17)"
GATE_col="classid = 20983 AND objid = 12 AND objsubid = 2" GATE_col_f2="classid = 0 AND objid = $((7000 + $(phase SIFT_F2_GATE_SLAB_FLUSH))) AND objsubid = 1" GATE_bm25="classid = 20983 AND objid = 17 AND objsubid = 2"
waiting() { [[ $(sql wk "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND $1 AND NOT granted") -ge 1 ]]; }
worker_pid() { sql wk "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND $1 AND NOT granted LIMIT 1"; }
answers() { # KIND: the answers through the index and without it, equal
	local q off on
	case $1 in
		col | col_f2) q="SELECT count(*), sum(amount), count(DISTINCT key) FROM facts"; off=("SET sift.enable_agg = off" "SET sift.enable_scan = off"); on=("SET sift.enable_agg = on" "SET seq_page_cost = 10000") ;;
		bm25) q="SELECT count(*), sum(id) FROM docs WHERE body @@> 'alpha3 beta4'"; off=("SET sift.enable_scan = off" "SET enable_indexscan = off" "SET enable_bitmapscan = off"); on=("SET seq_page_cost = 10000" "SET enable_seqscan = off") ;;
	esac
	[[ $(sql wk "${off[@]}" "$q") == "$(sql wk "${on[@]}" "$q")" ]]
}
verified() { # KIND
	case $1 in
		col | col_f2) sql wk "SELECT sift.col_verify('facts_idx', true)" "SELECT sift._test_check('facts_idx')" >/dev/null ;;
		bm25) sql wk "SELECT sift.verify('docs_idx', true)" "SELECT sift._test_check('docs_idx')" >/dev/null ;;
	esac
}
settled() { # KIND: the maintenance has nothing left
	case $1 in
		col) [[ $(sql wk "SELECT coalesce(sum(rows), 0) FROM sift.col_segments('facts_idx') WHERE kind <> 'immutable'") == 0 ]] ;;
		col_f2) [[ $(sql wk "SELECT count(*) FROM sift.col_segments('facts_idx') WHERE kind = 'buffer'") == 0 ]] ;;
		bm25) [[ $(sql wk "SELECT count(*) FROM sift.segments('docs_idx') WHERE kind = 'sealed buffer'") == 0 ]] ;;
	esac
}

for kind in ${SIFT_WORKER_KINDS:-col col_f2 bm25}; do
	for fault in terminate immediate; do
		id="$kind worker, $fault"
		lock=LOCK_$kind gate=GATE_$kind
		wait_for '[[ $(sql wk "SELECT count(*) FROM pg_stat_activity WHERE backend_type LIKE '"'sift %'"'") == 0 ]]' 60 || bail "$id: a worker of the step before is still alive"
		setup "$kind"
		tap_tx_hold wk worker_gate "SELECT ${!lock}"
		configure "$kind" on
		trigger "$kind"
		check "$id: the worker waits at its gate" wait_for "waiting '${!gate}'" 60
		pid=$(worker_pid "${!gate}")
		if [[ $fault == terminate ]]; then
			sql wk "SELECT pg_terminate_backend($pid)" >/dev/null
			wait_for "[[ -z \$(sql wk \"SELECT 1 FROM pg_stat_activity WHERE pid = $pid\") ]]" 30
			gate_pid=$(tap_tx_pgpid worker_gate)
			tap_tx_release worker_gate
			[[ -z $gate_pid ]] || wait_for "[[ -z \$(sql wk \"SELECT 1 FROM pg_stat_activity WHERE pid = $gate_pid\") ]]" 30
		else
			pg_ctl -D "$D/data" -m immediate -w stop >/dev/null 2>&1
			tap_tx_release worker_gate
			node_start wk || bail "$id: restart failed"
		fi
		configure "$kind" off
		check "$id: nobody holds a lock" test "$(sql wk "SELECT count(*) FROM pg_locks WHERE pid IS DISTINCT FROM pg_backend_pid() AND locktype <> 'virtualxid'")" == 0
		check "$id: no progress slot is left" test "$(sql wk "SELECT count(*) FROM sift._progress()")" == 0
		check "$id: the index verifies" verified "$kind"
		check "$id: the answers through the index are the table's" answers "$kind"
		trigger "$kind"
		check "$id: the maintenance resumes and finishes" wait_for "settled $kind" 120
		check "$id: the index verifies after the maintenance" verified "$kind"
		check "$id: and answers as the table does" answers "$kind"
	done
done
done_testing
finish
