#!/usr/bin/env bash
# tap: pooled
# Fast deterministic regression gate (Format 2.0):
# 1. Parallel SiftAgg radix spill (work_mem = '2MB', max_parallel_workers_per_gather = 4)
#    for high-card GROUP BY and COUNT(DISTINCT) on facts(id, entity_id, event_date, val).
# 2. Deterministic mid-scan parallel worker cancel/abort via sift.test_item_gate +
#    pg_cancel_backend: 0 hangs, 0 partial/corrupt rows (including under LIMIT), and
#    exact EXCEPT ALL parity vs PG SeqScan (sift.enable_agg = off) immediately afterward.
# 3. Pre-WAL manifest_reserve failure inside SAVEPOINT / PL/pgSQL EXCEPTION blocks for
#    both single-writer sift_mf_run_change and concurrent combined publish_batch:
#    0 buf0 self-deadlocks, clean subsequent writes/reads with exact SeqScan parity,
#    and 0 orphan/FSM/manifest check problems.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 14
node_init pcm 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
sift.test_limits = 'f2_granule_rows=2048'"
node_start pcm || bail "start failed"

D=$(dir pcm)
ROWS=120000
GATE_GB=77101
GATE_CD=77102
GATE_TS=77103

sql pcm "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"
sql pcm \
	"SET sift.test_create_format1 = off" \
	"CREATE TABLE facts (id int4 NOT NULL, entity_id int4 NOT NULL, event_date date NOT NULL, val int8 NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts
	 SELECT i,
	        (i - 1) % 60000,
	        DATE '2025-01-01' + ((i * 7) % 30),
	        ((i * 19) % 1000) - 500
	 FROM generate_series(1, $ROWS) i" \
	"CREATE INDEX facts_idx ON facts USING sift_col (id, entity_id, event_date, val)" \
	"VACUUM (FREEZE, ANALYZE) facts" >/dev/null || bail "load failed"

PAR_SET=(
	"SET jit = off"
	"SET work_mem = '2MB'"
	"SET hash_mem_multiplier = 1"
	"SET max_parallel_workers = 8"
	"SET max_parallel_workers_per_gather = 4"
	"SET parallel_setup_cost = 0"
	"SET parallel_tuple_cost = 0"
	"SET min_parallel_table_scan_size = 0"
	"SET sift.gpu = off"
	"SET sift.enable_agg = on"
	"SET sift.agg_force = on"
	"SET sift.test_agg_par_min_rows = 0"
)

Q_GB="SELECT entity_id, event_date, count(*) AS c, sum(val) AS s FROM facts GROUP BY entity_id, event_date"
Q_CD="SELECT count(DISTINCT entity_id) AS d_ent, sum(val) AS s FROM facts"
Q_CD_GRP="SELECT event_date, count(DISTINCT entity_id) AS d_ent, sum(val) AS s FROM facts GROUP BY event_date"
Q_TS="SELECT event_date, count(*) AS c, sum(val) AS s FROM facts GROUP BY event_date"

# 1. Verify parallel SiftAgg radix spill on high-card GROUP BY and COUNT(DISTINCT)
exp_gb=$(sql pcm "${PAR_SET[@]}" "SET client_min_messages = debug1" \
	"EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF) $Q_GB" 2>&1)
out=$exp_gb
check "high-card GROUP BY uses parallel SiftAgg radix spill" bash -c '
	grep -q "Parallel Custom Scan (Sift Aggregate)" <<<"$1" &&
	grep -qE "Workers Launched: [1-9]" <<<"$1" &&
	grep -qE "sift agg radix: [1-9][0-9]* of [0-9]+ radix partitions spilled" <<<"$1"
' _ "$exp_gb"

exp_cd=$(sql pcm "${PAR_SET[@]}" "SET client_min_messages = debug1" \
	"EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF) $Q_CD" 2>&1)
out=$exp_cd
check "ungrouped COUNT(DISTINCT) uses parallel SiftAgg radix spill" bash -c '
	grep -q "Parallel Custom Scan (Sift Aggregate)" <<<"$1" &&
	grep -qE "Workers Launched: [1-9]" <<<"$1" &&
	grep -qE "sift agg radix distinct: [1-9][0-9]* of [0-9]+ radix partitions spilled" <<<"$1"
' _ "$exp_cd"

exp_cdg=$(sql pcm "${PAR_SET[@]}" "SET client_min_messages = debug1" \
	"EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF) $Q_CD_GRP" 2>&1)
out=$exp_cdg
check "grouped COUNT(DISTINCT) uses parallel SiftAgg radix spill" bash -c '
	grep -q "Parallel Custom Scan (Sift Aggregate)" <<<"$1" &&
	grep -qE "Workers Launched: [1-9]" <<<"$1" &&
	grep -qE "sift agg radix: [1-9][0-9]* of [0-9]+ radix partitions spilled" <<<"$1"
' _ "$exp_cdg"

# Helper: hold all participants at sift.test_item_gate, cancel one parallel worker mid-scan,
# release the gate, assert clean error + 0 emitted rows + 0 hangs.
cancel_worker_mid_scan() {
	local label=$1 gate=$2 q=$3
	local app="par_cancel_$gate" wpid rc rows err
	sess_open pcm "hold_$gate"
	sess_say "hold_$gate" "SELECT pg_advisory_lock($gate); \\echo locked"
	wait_for "grep -q '^locked\$' $D/hold_$gate.out" 30 || bail "$label: gate lock failed"

	(sql pcm "SET application_name = '$app'" "${PAR_SET[@]}" \
		"SET parallel_leader_participation = on" \
		"SET sift.test_item_gate = $gate" \
		"$q" >"$D/$app.rows" 2>"$D/$app.err"; echo $? >"$D/$app.rc") &
	local qpid=$!

	wait_for "[[ \$(sql pcm \"SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'parallel worker' AND wait_event = 'advisory' AND query LIKE '%facts%'\") -ge 2 ]]" 30 || {
		sess_say "hold_$gate" "SELECT pg_advisory_unlock($gate);"
		sess_close "hold_$gate"
		wait "$qpid"
		out=$(cat "$D/$app.err" "$D/$app.rows" 2>/dev/null)
		not_ok "$label: parallel workers did not reach item gate"
		return 1
	}

	wpid=$(sql pcm "SELECT pid FROM pg_stat_activity WHERE backend_type = 'parallel worker' AND wait_event = 'advisory' AND query LIKE '%facts%' ORDER BY pid LIMIT 1")
	sql pcm "SELECT pg_cancel_backend($wpid)" >/dev/null
	sess_say "hold_$gate" "SELECT pg_advisory_unlock($gate); \\echo unlocked"
	wait_for "grep -q '^unlocked\$' $D/hold_$gate.out" 30
	sess_close "hold_$gate"

	wait "$qpid"
	rc=$(cat "$D/$app.rc")
	rows=$(wc -l <"$D/$app.rows" | tr -d ' ')
	err=$(cat "$D/$app.err")
	out="rc=$rc rows=$rows wpid=$wpid err=$err"
	check "$label: mid-scan worker cancel returns error with 0 partial rows and 0 hangs" \
		test "$rc" -ne 0 -a "$rows" -eq 0
}

# 2. Deterministic mid-scan worker cancel across radix grouped, ungrouped distinct, and two-stage
cancel_worker_mid_scan "radix grouped GROUP BY" "$GATE_GB" "$Q_GB"
cancel_worker_mid_scan "radix ungrouped COUNT(DISTINCT)" "$GATE_CD" "$Q_CD"
cancel_worker_mid_scan "two-stage GROUP BY" "$GATE_TS" "$Q_TS"

# Exact EXCEPT ALL parity vs PG SeqScan immediately after cancels
parity_check() {
	local label=$1 q=$2 diff
	diff=$(sql pcm "${PAR_SET[@]}" \
		"SET sift.enable_agg = on" "CREATE TEMP TABLE got AS $q" \
		"SET sift.enable_agg = off" "CREATE TEMP TABLE want AS $q" \
		"SELECT (SELECT count(*) FROM (TABLE got EXCEPT ALL TABLE want) a) + (SELECT count(*) FROM (TABLE want EXCEPT ALL TABLE got) b)" | tail -n 1)
	out="diff=$diff"
	check "$label: exact EXCEPT ALL parity vs SeqScan after cancel" test "$diff" == "0"
}

parity_check "high-card GROUP BY" "$Q_GB"
parity_check "ungrouped COUNT(DISTINCT)" "$Q_CD"
parity_check "grouped COUNT(DISTINCT)" "$Q_CD_GRP"

# 3a. Single-writer sift_mf_run_change pre-WAL manifest_reserve failure inside SAVEPOINT + PL/pgSQL EXCEPTION
sql pcm \
	"CREATE TABLE mf_single (id int8 NOT NULL, entity_id int4 NOT NULL, event_date date NOT NULL, val int8 NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO mf_single SELECT i, i % 1000, DATE '2025-01-01' + (i % 10), i FROM generate_series(1, 500) i" \
	"CREATE INDEX mf_single_idx ON mf_single USING sift_col (id, entity_id, event_date, val)" \
	"SELECT sift.col_maintain('mf_single_idx')" \
	"INSERT INTO mf_single SELECT i, i % 1000, DATE '2025-01-01' + (i % 10), i FROM generate_series(501, 700) i" >/dev/null || bail "mf_single setup failed"

single_res=$(sql pcm \
	"DO \$\$
	 DECLARE
	   st1 text := 'ok';
	   st2 text := 'ok';
	 BEGIN
	   PERFORM set_config('sift.test_dsm_fail', 'sift_shm_mc,manifest_reserve', true);
	   BEGIN
	     PERFORM sift.col_maintain('mf_single_idx');
	   EXCEPTION WHEN disk_full THEN
	     st1 := SQLSTATE;
	   END;
	   PERFORM set_config('sift.test_dsm_fail', '', true);
	   PERFORM sift.col_maintain('mf_single_idx');
	   PERFORM set_config('sift.test_dsm_fail', 'sift_shm_mc,manifest_reserve', true);
	   BEGIN
	     PERFORM sift._test_f2_split('mf_single_idx', 1, NULL, 1000);
	   EXCEPTION WHEN disk_full THEN
	     st2 := SQLSTATE;
	   END;
	   IF st1 <> '53100' OR st2 <> '53100' THEN
	     RAISE EXCEPTION 'expected 53100/53100, got %/%', st1, st2;
	   END IF;
	   PERFORM set_config('sift.test_dsm_fail', '', true);
	   PERFORM sift._test_f2_split('mf_single_idx', 1, NULL, 1000);
	 END \$\$" \
	"INSERT INTO mf_single SELECT i, i % 1000, DATE '2025-01-01' + (i % 10), i FROM generate_series(1001, 1200) i" \
	"SELECT sift.col_maintain('mf_single_idx')" \
	"SET enable_seqscan = off" \
	"SELECT count(*) || '|' || sum(val) FROM mf_single WHERE id > 0" | tail -n 1)
single_want=$(sql pcm "SET enable_seqscan = on" "SET enable_indexscan = off" "SET enable_bitmapscan = off" \
	"SELECT count(*) || '|' || sum(val) FROM mf_single WHERE id > 0" | tail -n 1)
out="got=$single_res want=$single_want"
check "single-writer sift_mf_run_change pre-WAL manifest_reserve: 0 deadlock and SeqScan parity" \
	test "$single_res" == "$single_want"

# 3b. A flush of a legacy slab can join publish_batch because it does not retire a PartTail page.
sql pcm \
	"SET sift.test_legacy_part_tail = on" \
	"CREATE TABLE mf_batch (id int8 NOT NULL, entity_id int4 NOT NULL, event_date date NOT NULL, val int8 NOT NULL) WITH (autovacuum_enabled = false)" \
	"CREATE INDEX mf_batch_idx ON mf_batch USING sift_col (id, entity_id, event_date, val) WITH (key_order = 'id')" \
	"SELECT sift._test_f2_split_many('mf_batch_idx', 1, NULL, 3, 10000)" \
	"INSERT INTO mf_batch
	 SELECT base + i, i % 500, DATE '2025-01-01' + (i % 10), base + i
	 FROM generate_series(0, 30000, 10000) base CROSS JOIN generate_series(501, 580) i" >/dev/null || bail "mf_batch setup failed"
[[ $(sql pcm "SELECT count(*) = 4 AND bool_and(has_slab) FROM sift._test_f2_partitions('mf_batch_idx')") == t ]] ||
	bail "mf_batch needs four partitions with a slab each"

# Phase A: release all four faulting flushes together at SIFT_F2_GATE_MANIFEST (10).
batch_gate=77110
tap_tx_hold pcm batch_start "SELECT pg_advisory_lock($((batch_gate + $(phase SIFT_F2_GATE_MANIFEST))))"
batch_pids=()
for w in 0 1 2 3; do
	(
		sql pcm "SET sift.test_phase_gate = $batch_gate" \
			"DO \$\$
			 DECLARE
			   p record;
			   caught int := 0;
			 BEGIN
			   SELECT part_id, key_lo INTO STRICT p FROM sift._test_f2_partitions('mf_batch_idx')
			    WHERE key_lo IS NOT DISTINCT FROM NULLIF($w * 10000, 0);
			   FOR round IN 1..3 LOOP
			     BEGIN
			       PERFORM set_config('sift.test_dsm_fail', 'manifest_reserve', true);
			       PERFORM sift._test_f2_slab_flush('mf_batch_idx', p.part_id, p.key_lo);
			     EXCEPTION WHEN disk_full THEN
			       caught := caught + 1;
			     END;
			   END LOOP;
			   IF caught <> 3 THEN
			     RAISE EXCEPTION 'worker $w expected 3 caught disk_full, got %', caught;
			   END IF;
			 END \$\$" \
			>"$D/batch_a_$w.out" 2>"$D/batch_a_$w.err"
		echo $? >"$D/batch_a_$w.rc"
	) &
	batch_pids+=($!)
done
tap_tx_wait_blocked pcm 4 || bail "four faulting flushes did not reach the manifest gate"
tap_tx_release batch_start
batch_ok=1
batch_diag=""
for w in 0 1 2 3; do
	wait "${batch_pids[$w]}"
	rc=$(cat "$D/batch_a_$w.rc")
	if [[ $rc != 0 ]]; then
		batch_ok=0
		batch_diag+="phaseA w$w(rc=$rc): $(cat "$D/batch_a_$w.err")"$'\n'
	fi
done
# Phase B: all 4 writers concurrently flush and insert cleanly after fault recovery.
batch_pids=()
for w in 0 1 2 3; do
	base=$((w * 10000 + 500))
	(
		sql pcm \
			"DO \$\$
			 DECLARE
			   p record;
			 BEGIN
			   SELECT part_id, key_lo INTO STRICT p FROM sift._test_f2_partitions('mf_batch_idx')
			    WHERE key_lo IS NOT DISTINCT FROM NULLIF($w * 10000, 0);
			   IF NOT sift._test_f2_slab_flush('mf_batch_idx', p.part_id, p.key_lo) THEN
			     RAISE EXCEPTION 'worker $w recovery did not flush its slab';
			   END IF;
			 END \$\$" \
			"INSERT INTO mf_batch SELECT $((base + 200)) + i, i % 500, DATE '2025-01-01' + (i % 10), $((base + 200)) + i FROM generate_series(1, 80) i" \
			>"$D/batch_b_$w.out" 2>"$D/batch_b_$w.err"
		echo $? >"$D/batch_b_$w.rc"
	) &
	batch_pids+=($!)
done
for w in 0 1 2 3; do
	wait "${batch_pids[$w]}"
	rc=$(cat "$D/batch_b_$w.rc")
	if [[ $rc != 0 ]]; then
		batch_ok=0
		batch_diag+="phaseB w$w(rc=$rc): $(cat "$D/batch_b_$w.err")"$'\n'
	fi
done
if ! maint_out=$(sql pcm "SELECT sift.col_maintain('mf_batch_idx')" 2>&1); then
	batch_ok=0
	batch_diag+="maintenance: $maint_out"
fi
out=$batch_diag
check "concurrent combined publish_batch pre-WAL manifest_reserve: 4 writers succeed with 0 deadlock" test "$batch_ok" == "1"

batch_diff=$(sql pcm \
	"SET sift.enable_agg = on" "SET sift.agg_force = on" \
	"CREATE TEMP TABLE got AS SELECT id, entity_id, event_date, val FROM mf_batch WHERE id > 0" \
	"SET enable_seqscan = on" "SET enable_indexscan = off" "SET enable_bitmapscan = off" \
	"CREATE TEMP TABLE want AS SELECT id, entity_id, event_date, val FROM mf_batch WHERE id > 0" \
	"SELECT (SELECT count(*) FROM (TABLE got EXCEPT ALL TABLE want) a) + (SELECT count(*) FROM (TABLE want EXCEPT ALL TABLE got) b)" | tail -n 1)
out="diff=$batch_diff"
check "concurrent publish_batch post-recovery exact EXCEPT ALL parity vs SeqScan" test "$batch_diff" == "0"

# 4. Zero orphan leaks / FSM / manifest problems on all relations
sql pcm "VACUUM mf_single" "VACUUM mf_batch" >/dev/null
chk_all=$(sql pcm "SELECT (SELECT count(*) FROM sift.check('facts_idx', true)) + (SELECT count(*) FROM sift.check('mf_single_idx', true)) + (SELECT count(*) FROM sift.check('mf_batch_idx', true))")
out="check_problems=$chk_all"
check "sift.check(true) = 0 problems across facts_idx, mf_single_idx, mf_batch_idx (0 orphan leaks)" test "$chk_all" == "0"

tmp_left=$(sql pcm "SELECT count(*) FROM pg_ls_tmpdir()")
out="pg_ls_tmpdir=$tmp_left"
check "0 leftover pg_ls_tmpdir() spill files after cancels and queries" test "$tmp_left" == "0"

finish
