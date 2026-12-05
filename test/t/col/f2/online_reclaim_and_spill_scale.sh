#!/usr/bin/env bash
# Production-readiness TAP regression test covering:
#   (a) Online lock-free pack_tails, tail_shrink, and orphan sweep on a sift_col index
#       while an active foreground DML writer holds RowExclusiveLock and a reader holds
#       AccessShareLock on the fact table: 0 ShareRowExclusiveLock on facts, concurrent
#       INSERT/UPDATE/DELETE succeeds with 0 waits, pack_tails packs online, tail_shrink
#       skips cleanly while locked and shrinks once idle, and sift.check(..., true) = 0.
#   (b) True high-water peak RSS 2-point N (20,000) vs 4N (80,000) high-cardinality
#       GROUP BY spill ceiling under fixed work_mem = '256kB', hash_mem_multiplier = 1
#       on BOTH sift_col and sift_table: Sift Aggregate with Spill Count > 0, O(1)
#       bounded RSS delta growth across the 4x group jump, 0 leftover pg_ls_tmpdir()
#       files, and exact EXCEPT ALL parity vs PG SeqScan.
# A server of its own, not `# tap: pooled`: the snapshot of a backend reaches back to the oldest xid running in any database, so an open transaction of another
# test in the cluster of a lane keeps the extents the setup frees from maturing, the setup writes past them and the end of the file stays live.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 17
node_init ors 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0"
node_start ors || bail "start failed"
D=$(dir ors)

sql ors "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

NO_RSS=0
RSS_SKIP_REASON=""
if [[ ! -r /proc/self/status ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="no /proc/self/status on this platform"
elif [[ $(sql ors "SHOW debug_assertions") == on ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="debug_assertions = on"
elif [[ -n ${SIFT_PRELOAD:-} ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="sanitizer preload active"
fi

# ============================================================================
# Part (a): Online lock-free pack_tails / tail_shrink / orphan sweep under DML
# ============================================================================
# Step 1: Create sift_col index and populate it with 12,000 wide rows so the index
# file grows by ~70+ blocks.
sql ors \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id bigint NOT NULL, metric int NOT NULL, payload text NOT NULL) WITH (autovacuum_enabled = false)" \
	"CREATE INDEX facts_idx ON facts USING sift_col (id, entity_id, metric, payload) WITH (key_order = 'entity_id, id', preagg = 'off')" \
	"INSERT INTO facts
	 SELECT 10000 + g, 5000 + (g % 100), g % 500,
	        md5(g::text) || md5((g * 3)::text) || md5((g * 7)::text) || md5((g * 11)::text) || md5((g * 13)::text) || md5((g * 17)::text)
	 FROM generate_series(1, 12000) g" \
	"DO \$\$
	DECLARE
		pid bigint;
		klo bigint;
		gens bigint[];
	BEGIN
		FOR pid, klo IN SELECT part_id, key_lo FROM sift._test_f2_partitions('facts_idx') ORDER BY part_id LOOP
			PERFORM sift._test_f2_slab_flush('facts_idx', pid, klo);
			SELECT array_agg(part_gen) INTO gens FROM sift._test_f2_parts('facts_idx', pid, klo);
			IF gens IS NOT NULL AND array_length(gens, 1) > 0 THEN
				PERFORM sift._test_f2_compact('facts_idx', pid, klo, gens);
			END IF;
		END LOOP;
	END \$\$" \
	"VACUUM (FREEZE, ANALYZE) facts" >/dev/null || bail "Part (a) wide partition setup failed"

# Step 2: Open a READ COMMITTED reader holding AccessShareLock on facts & facts_idx
# (its statement snapshot ends after SELECT, so VACUUM + compact can still free dead rows,
# while AccessShareLock prevents tail_shrink from truncating until the reader commits).
sess_open ors rdr
sess_say rdr "BEGIN;" \
	"SET LOCAL sift.enable_agg = on;" \
	"SELECT count(*) FROM facts;" \
	"SELECT 'rdr_locked';"
wait_for "grep -qx rdr_locked '$D/rdr.out'" 20 || bail "reader lock failed: $(cat "$D/rdr.out")"

# Step 3: Delete the 12,000 wide trailing rows and compact (creating dead trailing blocks
# held back from truncation by rdr's AccessShareLock), then split into 16 partitions and
# create 15 standalone tiny level-1 inline parts (~880 B each) ready for pack_tails.
sql ors \
	"DELETE FROM facts WHERE id >= 10000" \
	"VACUUM facts" \
	"DO \$\$
	DECLARE
		pid bigint;
		klo bigint;
		gens bigint[];
	BEGIN
		FOR pid, klo IN SELECT part_id, key_lo FROM sift._test_f2_partitions('facts_idx') ORDER BY part_id LOOP
			SELECT array_agg(part_gen) INTO gens FROM sift._test_f2_parts('facts_idx', pid, klo);
			IF gens IS NOT NULL AND array_length(gens, 1) > 0 THEN
				PERFORM sift._test_f2_compact('facts_idx', pid, klo, gens);
			END IF;
		END LOOP;
	END \$\$" \
	"SELECT sift._test_f2_split_many('facts_idx', (SELECT part_id FROM sift._test_f2_partitions('facts_idx') LIMIT 1), NULL, 15, 100)" \
	"INSERT INTO facts
	 SELECT (ord - 1) * 10 + g * 2 - 1, coalesce(key_lo, 0) + 1, g, 't'
	 FROM (
		SELECT part_id, key_lo, row_number() OVER (ORDER BY key_lo NULLS FIRST) AS ord
		FROM sift._test_f2_partitions('facts_idx')
	 ) p, generate_series(1, 4) g
	 WHERE ord <= 15" \
	"DO \$\$
	DECLARE pid bigint; klo bigint;
	BEGIN
		FOR pid, klo IN
			SELECT part_id, key_lo
			FROM (
				SELECT part_id, key_lo, row_number() OVER (ORDER BY key_lo NULLS FIRST) AS ord
				FROM sift._test_f2_partitions('facts_idx')
			) p
			WHERE ord <= 15
			ORDER BY part_id
		LOOP
			PERFORM sift._test_f2_slab_flush('facts_idx', pid, klo);
		END LOOP;
	END \$\$" \
	"INSERT INTO facts
	 SELECT (ord - 1) * 10 + g * 2, coalesce(key_lo, 0) + 1, g, 't'
	 FROM (
		SELECT part_id, key_lo, row_number() OVER (ORDER BY key_lo NULLS FIRST) AS ord
		FROM sift._test_f2_partitions('facts_idx')
	 ) p, generate_series(1, 4) g
	 WHERE ord <= 15" \
	"DO \$\$
	DECLARE
		pid bigint;
		klo bigint;
		gens bigint[];
	BEGIN
		FOR pid, klo IN
			SELECT part_id, key_lo
			FROM (
				SELECT part_id, key_lo, row_number() OVER (ORDER BY key_lo NULLS FIRST) AS ord
				FROM sift._test_f2_partitions('facts_idx')
			) p
			WHERE ord <= 15
			ORDER BY part_id
		LOOP
			PERFORM sift._test_f2_slab_flush('facts_idx', pid, klo);
			SELECT array_agg(part_gen) INTO gens FROM sift._test_f2_parts('facts_idx', pid, klo);
			IF gens IS NOT NULL AND array_length(gens, 1) > 0 THEN
				PERFORM sift._test_f2_compact('facts_idx', pid, klo, gens);
			END IF;
		END LOOP;
	END \$\$" >/dev/null || bail "Part (a) tiny parts + trailing free blocks setup failed"

# Step 4: Open a foreground DML transaction holding RowExclusiveLock on facts & facts_idx.
sess_open ors dml
sess_say dml "BEGIN;" \
	"INSERT INTO facts VALUES (900001, 101, 42, 'held_dml');" \
	"SELECT 'dml_locked';"
wait_for "grep -qx dml_locked '$D/dml.out'" 20 || bail "dml lock failed: $(cat "$D/dml.out")"

held_locks=$(sql ors "SELECT
	(SELECT count(*) FROM pg_locks WHERE relation = 'facts'::regclass AND mode = 'RowExclusiveLock' AND granted)
	|| '|' ||
	(SELECT count(*) FROM pg_locks WHERE relation = 'facts'::regclass AND mode = 'AccessShareLock' AND granted)")
check "foreground DML RowExclusiveLock and reader AccessShareLock held on facts ($held_locks)" \
	test "${held_locks%%|*}" -ge 1 -a "${held_locks#*|}" -ge 1

# Step 5: Run pack_tails, tail_shrink (x2), and orphan sweep while DML & reader hold locks.
sql ors <<'SQL' >"$D/maint.out" 2>"$D/maint.err" &
\set ON_ERROR_STOP on
SELECT 'PACK:' || sift._test_f2_pack_tails('facts_idx');
SELECT 'SHRINK_BUSY:' || blocks_truncated || '|' || lock_skipped FROM sift._test_f2_tail_shrink('facts_idx');
SELECT 'SWEEP_BUSY:' || sift._test_f2_sweep('facts_idx');
SELECT 'SHRINK_BUSY2:' || blocks_truncated || '|' || lock_skipped FROM sift._test_f2_tail_shrink('facts_idx');
SELECT 'maint_done';
SQL
maint_pid=$!

# Concurrently execute INSERT/UPDATE/DELETE with 1s lock timeout and sample pg_locks
# to prove 0 ShareRowExclusiveLock on facts and 0 DML lock waits.
sql ors <<'SQL' >"$D/conc_dml.out" 2>"$D/conc_dml.err" &
\set ON_ERROR_STOP on
SET lock_timeout = '1s'; -- # timeout-ok: concurrent DML must not wait for pack_tails/tail_shrink/sweep; lock_timeout turns any freeze into an error
CREATE TEMP TABLE _sre_obs (sre bigint);
DO $$
DECLARE
	i int;
	sre bigint := 0;
	cur bigint;
BEGIN
	FOR i IN 1..6 LOOP
		SELECT count(*) INTO cur
		FROM pg_locks
		WHERE relation = 'facts'::regclass AND mode = 'ShareRowExclusiveLock';
		sre := greatest(sre, cur);
		INSERT INTO facts VALUES (910000 + i, 201, i, 'conc_ins_' || i);
		UPDATE facts SET metric = metric + 10 WHERE id = 910000 + i;
		DELETE FROM facts WHERE id = 910000 + i;
		SELECT count(*) INTO cur
		FROM pg_locks
		WHERE relation = 'facts'::regclass AND mode = 'ShareRowExclusiveLock';
		sre := greatest(sre, cur);
	END LOOP;
	INSERT INTO _sre_obs VALUES (sre);
END $$;
SELECT 'SRE_MAX:' || sre FROM _sre_obs;
SELECT 'conc_dml_ok';
SQL
conc_pid=$!

wait "$maint_pid"; maint_rc=$?
wait "$conc_pid"; conc_rc=$?
[[ $maint_rc -eq 0 ]] || diag "maint err: $(cat "$D/maint.err")"
[[ $conc_rc -eq 0 ]] || diag "conc_dml err: $(cat "$D/conc_dml.err")"

pack_cnt=$(sed -n 's/^PACK://p' "$D/maint.out" | tail -n 1)
shrink_busy=$(sed -n 's/^SHRINK_BUSY://p' "$D/maint.out" | tail -n 1)
sweep_busy=$(sed -n 's/^SWEEP_BUSY://p' "$D/maint.out" | tail -n 1)
sre_max=$(sed -n 's/^SRE_MAX://p' "$D/conc_dml.out" | tail -n 1)
diag "Part (a) busy phase: pack=$pack_cnt shrink_busy=$shrink_busy sweep_busy=$sweep_busy sre_max=${sre_max:-?} maint_rc=$maint_rc conc_rc=$conc_rc"

check "0 ShareRowExclusiveLock observed on facts during pack_tails/tail_shrink/sweep (sre_max=${sre_max:-?})" \
	test "$maint_rc" -eq 0 -a "${sre_max:-99}" = "0"
check "concurrent INSERT/UPDATE/DELETE under 1s lock timeout succeeded with 0 waits" \
	test "$conc_rc" -eq 0 -a "$(tail -n 1 "$D/conc_dml.out")" = "conc_dml_ok"
check "pack_tails packed tiny parts online while DML + reader locks were held (packed=${pack_cnt:-0})" \
	test "${pack_cnt:-0}" -ge 10
check "tail_shrink skipped cleanly while locked without blocking (got ${shrink_busy:-?})" \
	test "$shrink_busy" = "0|true"
check "orphan sweep completed cleanly while locked without blocking (got ${sweep_busy:-?})" \
	test "${sweep_busy:-99}" = "0"

# Step 6: Release foreground DML and reader locks so tail_shrink can truncate dead trailing blocks.
sess_say dml "COMMIT; SELECT 'dml_done';"
sess_say rdr "COMMIT; SELECT 'rdr_done';"
wait_for "grep -qx dml_done '$D/dml.out'" 20 || bail "dml commit failed"
wait_for "grep -qx rdr_done '$D/rdr.out'" 20 || bail "rdr commit failed"
sess_close dml
sess_close rdr

size_before=$(sql ors "SELECT pg_relation_size('facts_idx')")
shrink_idle=$(sql ors "SELECT blocks_truncated || '|' || lock_skipped || '|' || high_water || '|' || file_blocks FROM sift._test_f2_tail_shrink('facts_idx')")
size_after=$(sql ors "SELECT pg_relation_size('facts_idx')")
sweep_idle=$(sql ors "SELECT sift._test_f2_sweep('facts_idx')")
check_errs=$(sql ors "SELECT count(*) FROM sift.check('facts_idx', true)")
IFS='|' read -r trunc_idle skipped_idle hw_idle fb_idle <<<"$shrink_idle"
diag "Part (a) idle phase: shrink=$shrink_idle size_before=$size_before size_after=$size_after sweep_idle=$sweep_idle check_errs=$check_errs"

check "tail_shrink truncated dead trailing blocks once idle (truncated=${trunc_idle:-0}, skipped=${skipped_idle:-?}, size $size_before -> $size_after)" \
	test "${skipped_idle:-true}" = "false" -a "${trunc_idle:-0}" -gt 0 -a "$size_after" -lt "$size_before"
check "sift.check('facts_idx', true) returns 0 errors and idle sweep returns 0 (errs=$check_errs, sweep=$sweep_idle)" \
	test "$check_errs" = "0" -a "$sweep_idle" = "0"

sql ors "DROP TABLE facts" >/dev/null || bail "Part (a) cleanup failed"

# ============================================================================
# Part (b): 2-point N (20,000) vs 4N (80,000) GROUP BY spill peak RSS ceiling
#           on BOTH sift_col and sift_table under work_mem = '256kB'
# ============================================================================
sql ors \
	"CREATE TABLE spill_col_1x (id int NOT NULL, entity_id int NOT NULL, metric int NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO spill_col_1x SELECT g, (g - 1) % 20000, (g * 37) % 1000 FROM generate_series(1, 40000) g" \
	"CREATE INDEX spill_col_1x_idx ON spill_col_1x USING sift_col (id, entity_id, metric)" \
	"VACUUM (FREEZE, ANALYZE) spill_col_1x" \
	"CREATE TABLE spill_col_4x (id int NOT NULL, entity_id int NOT NULL, metric int NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO spill_col_4x SELECT g, (g - 1) % 80000, (g * 37) % 1000 FROM generate_series(1, 160000) g" \
	"CREATE INDEX spill_col_4x_idx ON spill_col_4x USING sift_col (id, entity_id, metric)" \
	"VACUUM (FREEZE, ANALYZE) spill_col_4x" \
	"CREATE TABLE spill_tbl_1x (id int NOT NULL, entity_id int NOT NULL, metric int NOT NULL) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO spill_tbl_1x SELECT * FROM spill_col_1x" \
	"VACUUM (FREEZE, ANALYZE) spill_tbl_1x" \
	"CREATE TABLE spill_tbl_4x (id int NOT NULL, entity_id int NOT NULL, metric int NOT NULL) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO spill_tbl_4x SELECT * FROM spill_col_4x" \
	"VACUUM (FREEZE, ANALYZE) spill_tbl_4x" >/dev/null || bail "Part (b) fixture setup failed"

SPILL_SETTINGS="SET work_mem = '256kB';
SET hash_mem_multiplier = 1;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock ors)" -p "$(port ors)" -U postgres -d "$(node_db ors)"
}

check_explain_spill() {
	local tbl=$1
	psql_fresh <<-SQL | sed -n 's/^PLAN://p' | tail -n 1
		$SPILL_SETTINGS
		CREATE TEMP TABLE _plan_obs (val text);
		DO \$\$
		DECLARE
			j jsonb;
			is_agg bool;
			spills bigint;
			tmp bigint;
		BEGIN
			EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) '
				|| 'SELECT entity_id, count(*) AS c, sum(metric) AS s, min(metric) AS mn, max(metric) AS mx FROM $tbl GROUP BY entity_id'
				INTO j;
			is_agg := jsonb_path_exists(j, '\$.**."Custom Plan Provider" ? (@ == "Sift Aggregate")');
			spills := coalesce(jsonb_path_query_first(j, '\$.**."Spill Count"')::bigint, 0);
			SELECT count(*) INTO tmp FROM pg_ls_tmpdir();
			INSERT INTO _plan_obs VALUES (is_agg || '|' || spills || '|' || tmp);
		END \$\$;
		SELECT 'PLAN:' || val FROM _plan_obs;
	SQL
}

measure_rss_spill() {
	local tbl=$1
	local q="SELECT entity_id, count(*) AS c, sum(metric) AS s, min(metric) AS mn, max(metric) AS mx FROM $tbl GROUP BY entity_id"
	# Warm up caches in a separate backend before measuring.
	psql_fresh <<-SQL >/dev/null
		$SPILL_SETTINGS
		\o /dev/null
		$q;
		\o
	SQL
	# Fresh backend for true peak anonymous RSS measurement.
	psql_fresh <<-SQL
		$SPILL_SETTINGS
		SELECT sift._test_thp_disable();
		SELECT sift._test_malloc_stats(true) IS NOT NULL;
		SELECT sift._test_rss_peak_stop() IS NOT NULL;
		SELECT 'BASE|' || sift._test_rss_peak_start();
		\o /dev/null
		$q;
		\o
		SELECT 'PEAK|' || sift._test_rss_peak_stop();
		SELECT 'TMP|' || count(*) FROM pg_ls_tmpdir();
	SQL
}

parity_except_all() {
	local tbl=$1
	local q="SELECT entity_id, count(*) AS c, sum(metric) AS s, min(metric) AS mn, max(metric) AS mx FROM $tbl GROUP BY entity_id"
	psql_fresh <<-SQL | sed -n 's/^PAR://p' | tail -n 1
		BEGIN;
		$SPILL_SETTINGS
		CREATE TEMP TABLE _got ON COMMIT DROP AS $q;
		SELECT count(*) AS tmp_after_sift FROM pg_ls_tmpdir() \gset
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL enable_indexonlyscan = off;
		CREATE TEMP TABLE _want ON COMMIT DROP AS $q;
		SET LOCAL work_mem = '32MB';
		SELECT 'PAR:'
		     || ((SELECT count(*) FROM (SELECT * FROM _got EXCEPT ALL SELECT * FROM _want) a)
		       + (SELECT count(*) FROM (SELECT * FROM _want EXCEPT ALL SELECT * FROM _got) b))
		     || '|' || (SELECT count(*) FROM _got)
		     || '|' || :tmp_after_sift;
		COMMIT;
	SQL
}

run_spill_engine() {
	local label=$1 t1=$2 t4=$3
	local p1 p4 agg1 sp1 tmp1 agg4 sp4 tmp4 par diff rows tmp_par

	p1=$(check_explain_spill "$t1")
	p4=$(check_explain_spill "$t4")
	IFS='|' read -r agg1 sp1 tmp1 <<<"$p1"
	IFS='|' read -r agg4 sp4 tmp4 <<<"$p4"
	diag "$label explain: 1x=($p1) 4x=($p4)"

	check "$label: Sift Aggregate executes with Spill Count > 0 at 1x ($sp1) and 4x ($sp4) and 0 tmp files" \
		test "$agg1" = "true" -a "${sp1:-0}" -gt 0 -a "${tmp1:-9}" -eq 0 \
		  -a "$agg4" = "true" -a "${sp4:-0}" -gt 0 -a "${tmp4:-9}" -eq 0

	par=$(parity_except_all "$t4")
	IFS='|' read -r diff rows tmp_par <<<"$par"
	check "$label: exact EXCEPT ALL parity vs PG SeqScan at 4N=80,000 groups (diff=${diff:-?}, rows=${rows:-?}, tmp=${tmp_par:-?})" \
		test "${diff:-9}" = "0" -a "${rows:-0}" = "80000" -a "${tmp_par:-9}" = "0"

	if (( NO_RSS )); then
		skip 2 "$label: RSS peak ceiling skipped ($RSS_SKIP_REASON)"
		return
	fi

	# O(1) ceiling across 4x (+60,000) group jump: 2 * work_mem (512kB) + 1024kB = 1536kB.
	local r1 r4 b1 k1 m1 b4 k4 m4 d1 d4 growth max_growth_kb=1536
	r1=$(measure_rss_spill "$t1")
	r4=$(measure_rss_spill "$t4")
	b1=$(sed -n 's/^BASE|//p' <<<"$r1" | tail -n 1)
	k1=$(sed -n 's/^PEAK|//p' <<<"$r1" | tail -n 1)
	m1=$(sed -n 's/^TMP|//p' <<<"$r1" | tail -n 1)
	b4=$(sed -n 's/^BASE|//p' <<<"$r4" | tail -n 1)
	k4=$(sed -n 's/^PEAK|//p' <<<"$r4" | tail -n 1)
	m4=$(sed -n 's/^TMP|//p' <<<"$r4" | tail -n 1)
	d1=$((k1 - b1))
	d4=$((k4 - b4))
	growth=$((d4 - d1))
	diag "$label RSS: 1x base=${b1}kB peak=${k1}kB delta=${d1}kB tmp=${m1}; 4x base=${b4}kB peak=${k4}kB delta=${d4}kB tmp=${m4}; growth=${growth}kB (limit ${max_growth_kb}kB)"

	check "$label: 0 leftover pg_ls_tmpdir() files after measured 1x ($m1) and 4x ($m4) spill runs" \
		test "${m1:-9}" -eq 0 -a "${m4:-9}" -eq 0
	check "$label: 4x group jump peak RSS delta growth is O(1)-bounded (${growth}kB <= ${max_growth_kb}kB)" \
		test "$growth" -le "$max_growth_kb"
}

run_spill_engine "sift_col" spill_col_1x spill_col_4x
run_spill_engine "sift_table" spill_tbl_1x spill_tbl_4x

sql ors "DROP TABLE spill_col_1x, spill_col_4x, spill_tbl_1x, spill_tbl_4x" >/dev/null || bail "Part (b) cleanup failed"

traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log ors) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0

finish
