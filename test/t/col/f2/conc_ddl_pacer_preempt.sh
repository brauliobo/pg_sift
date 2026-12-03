#!/usr/bin/env bash
# Production-readiness TAP gate covering:
#   (a) Live 2-DB pacer isolation (db_busy foreground spike throttles/defers db_busy while
#       db_quiet stays full / delay_ms = 0 and drains async maintenance cleanly) plus live
#       P0 maintenance preemption (TRACK_SEAL + SLAB_FLUSH complete promptly alongside P1).
#   (b) Bounded multi-session concurrency + DDL storm (readers with sift.enable_agg = on,
#       DML writers, maintain/VACUUM/scope refresh, and TRUNCATE + CREATE/DROP churn on both
#       sift_col with scope and sift_table): 0 crashes, 0 deadlocks, 0 sift.check errors,
#       exact EXCEPT ALL parity vs PG SeqScan, and zero leaked SHM/orphan files.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 14
node_init cdp 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
max_worker_processes = 12
max_connections = 60"
node_start cdp || bail "start failed"
D=$(dir cdp)

sql_db() {
	local db=$1
	shift
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock cdp)" -p "$(port cdp)" -U postgres -d "$db" "${@/#/--command=}"
}

sql cdp "CREATE DATABASE db_busy" "CREATE DATABASE db_quiet" >/dev/null || bail "create db failed"
sql_db db_busy "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "ext db_busy failed"
sql_db db_quiet "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "ext db_quiet failed"

# ============================================================================
# Part (a): Live 2-DB pacer isolation & live P0 preemption
# ============================================================================
sql_db db_busy \
	"SET sift.test_limits = 'f2_granule_rows=512'" \
	"SET maintenance_work_mem = '512kB'" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, metric int NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT g, 1 + (g % 80), g % 500, md5(g::text) FROM generate_series(1, 6000) g" \
	"CREATE INDEX facts_idx ON facts USING sift_col (id, entity_id, metric, label) WITH (key_order = 'entity_id, id')" \
	"VACUUM (FREEZE) facts" >/dev/null || bail "db_busy setup failed"

sql_db db_quiet \
	"SET sift.test_limits = 'f2_granule_rows=512'" \
	"SET maintenance_work_mem = '512kB'" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, metric int NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT g, 1 + (g % 80), g % 500, md5(g::text) FROM generate_series(1, 6000) g" \
	"CREATE INDEX facts_idx ON facts USING sift_col (id, entity_id, metric, label) WITH (key_order = 'entity_id, id')" \
	"VACUUM (FREEZE) facts" >/dev/null || bail "db_quiet setup failed"

# Reset pacer state and establish low baseline in db_busy, then spike db_busy foreground latency.
sql_db db_busy "SELECT sift._test_pacer_reset()" \
	"SELECT sift._test_pacer_foreground(1000, 64)" >/dev/null || bail "pacer baseline failed"

# Drive continuous foreground spike in db_busy until _stop_busy is created (safety cap 15s).
sql_db db_busy <<'SQL' >"$D/busy_load.out" 2>"$D/busy_load.err" &
\set ON_ERROR_STOP on
DO $$
DECLARE
	t_end timestamptz := clock_timestamp() + interval '15 seconds';
BEGIN
	PERFORM sift._test_pacer_foreground(50000, 1024);
	WHILE clock_timestamp() < t_end AND to_regclass('public._stop_busy') IS NULL LOOP
		PERFORM sift._test_pacer_foreground(50000, 64);
		PERFORM count(*) FROM facts WHERE entity_id <= 16;
		PERFORM pg_sleep(0.05);
	END LOOP;
END $$;
SQL
busy_pid=$!

# Trigger maintenance sampling in db_busy (P2 split/merge + P1 compact) so db_busy slot records throttle/defer.
sql_db db_busy "DELETE FROM facts WHERE id % 4 = 0" "VACUUM facts" \
	"SELECT sift._test_maint_enqueue('facts_idx'::regclass::oid, 3)" \
	"SELECT sift._test_maint_enqueue('facts_idx'::regclass::oid, 7)" >/dev/null || bail "db_busy maint trigger failed"

wait_for "[[ \$(sql_db db_busy \"SELECT pacer_mode IN ('throttled', 'deferred') AND pacer_delay_ms > 0 FROM sift_internal.maint_pacer()\") == t ]]" 15
busy_pacer=$(sql_db db_busy "SELECT pacer_mode || '|' || pacer_delay_ms FROM sift_internal.maint_pacer()")
quiet_pacer=$(sql_db db_quiet "SELECT pacer_mode || '|' || pacer_delay_ms FROM sift_internal.maint_pacer()")
diag "pacer isolation: db_busy=$busy_pacer db_quiet=$quiet_pacer"

check "2-DB isolation: db_busy pacer throttled/deferred under foreground spike ($busy_pacer)" \
	test "$(sql_db db_busy "SELECT pacer_mode IN ('throttled', 'deferred') AND pacer_delay_ms > 0 FROM sift_internal.maint_pacer()")" = "t"
check "2-DB isolation: db_quiet pacer remained unthrottled full|0 ($quiet_pacer)" \
	test "$quiet_pacer" = "full|0"

# While db_busy is under load, dirty db_quiet and verify async maintenance drains db_quiet cleanly.
sql_db db_quiet "DELETE FROM facts WHERE id % 4 = 0" "VACUUM facts" \
	"SELECT sift._test_maint_enqueue('facts_idx'::regclass::oid, 3)" >/dev/null || bail "db_quiet maint trigger failed"

wait_for "[[ \$(sql_db db_quiet \"SELECT dead_rows FROM sift.status('facts_idx')\") == 0 ]]" 20 || bail "db_quiet dead_rows did not drain"
quiet_pacer_after=$(sql_db db_quiet "SELECT pacer_mode || '|' || pacer_delay_ms FROM sift_internal.maint_pacer()")
sql_db db_busy "CREATE TABLE _stop_busy ()" >/dev/null
wait "$busy_pid" || bail "busy_load failed: $(cat "$D/busy_load.err")"
sql_db db_busy "DROP TABLE _stop_busy" >/dev/null

wait_for "[[ \$(sql_db db_quiet \"SELECT pending FROM sift._test_maint_stats()\") == 0 ]]" 20 || bail "maint queue did not drain"
q_dead=$(sql_db db_quiet "SELECT dead_rows FROM sift.status('facts_idx')")
q_fails=$(sql_db db_quiet "SELECT maint_failures FROM sift.status('facts_idx')")
q_pend=$(sql_db db_quiet "SELECT pending FROM sift._test_maint_stats()")
diag "db_quiet after drain: pacer=$quiet_pacer_after pending=$q_pend dead_rows=$q_dead fails=$q_fails"

check "2-DB isolation: db_quiet drained cleanly (pending=$q_pend dead_rows=$q_dead fails=$q_fails)" \
	test "$q_pend" -eq 0 -a "$q_dead" -eq 0 -a "$q_fails" -eq 0
check "2-DB isolation: db_quiet stayed full|0 during drain ($quiet_pacer_after)" \
	test "$quiet_pacer_after" = "full|0"

# Live P0 preemption: enqueue P1 compaction + P0 TRACK_SEAL (kind=9) + P0 SLAB_FLUSH (kind=1)
# and verify P0 completes promptly without starvation.
sql_db db_quiet \
	"SELECT sift._test_pacer_reset()" \
	"CREATE TABLE facts_seal (id int PRIMARY KEY, entity_id int NOT NULL, metric int NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts_seal SELECT g, 1 + (g % 40), g % 200 FROM generate_series(1, 10000) g" \
	"VACUUM (FREEZE) facts_seal" \
	"CREATE INDEX facts_seal_idx ON facts_seal USING sift_col (id, entity_id, metric) WITH (track_changes = 'ctid')" \
	"ALTER INDEX facts_seal_idx SET (track_changes = 'off')" \
	"DELETE FROM facts_seal WHERE id % 10 = 0" \
	"ALTER INDEX facts_seal_idx SET (track_changes = 'ctid')" \
	"DELETE FROM facts WHERE id % 5 = 1" \
	"INSERT INTO facts SELECT 50000 + g, 1 + (g % 80), g % 300, 'slab' FROM generate_series(1, 200) g" >/dev/null || bail "preempt setup failed"

sql_db db_busy "DELETE FROM facts WHERE id % 5 = 1" "VACUUM facts" >/dev/null || bail "db_busy preempt dml failed"

t0_ms=$(date +%s%3N)
sql_db db_busy "SELECT sift._test_maint_enqueue('facts_idx'::regclass::oid, 3)" >/dev/null
sql_db db_quiet \
	"SELECT sift._test_maint_enqueue('facts_idx'::regclass::oid, 3)" \
	"SELECT sift._test_maint_enqueue('facts_idx'::regclass::oid, 1)" \
	"SELECT sift._test_maint_enqueue('facts_seal_idx'::regclass::oid, 9)" >/dev/null || bail "preempt enqueue failed"

wait_for "[[ \$(sql_db db_quiet \"SELECT triggers AND complete AND heap_free FROM sift.col_tracking('facts_seal_idx')\") == t ]]" 15 || bail "P0 TRACK_SEAL starved"
t1_ms=$(date +%s%3N)
p0_ms=$((t1_ms - t0_ms))
wait_for "[[ \$(sql_db db_quiet \"SELECT pending FROM sift._test_maint_stats()\") == 0 ]]" 20 || bail "preempt queue did not drain"
diag "P0 TRACK_SEAL + SLAB_FLUSH completed in ${p0_ms}ms alongside P1 compaction"

check "P0 preemption: TRACK_SEAL sealed online promptly without starvation (${p0_ms}ms)" \
	test "$(sql_db db_quiet "SELECT triggers AND complete AND heap_free FROM sift.col_tracking('facts_seal_idx')")" = "t"
check "P0 preemption: zero maint failures and clean sift.check on sealed + quiet indexes" \
	test "$(sql_db db_quiet "SELECT (SELECT maint_failures FROM sift.status('facts_seal_idx')) + (SELECT maint_failures FROM sift.status('facts_idx')) + (SELECT count(*) FROM sift.check('facts_seal_idx', true)) + (SELECT count(*) FROM sift.check('facts_idx', true))")" = "0"

# ============================================================================
# Part (b): Bounded 4s multi-session concurrency + DDL storm (sift_col + sift_table)
# ============================================================================
sql_db db_quiet \
	"DROP TABLE facts, facts_seal" \
	"CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO entity_groups SELECT e, 1 + ((e - 1) / 10) FROM generate_series(1, 120) e" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamptz NOT NULL, metric int NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT g, 1 + (g % 120), timestamptz '2025-01-01 00:00:00+00' + (g % 2000) * interval '10 minutes', g % 500 FROM generate_series(1, 12000) g" \
	"CREATE INDEX facts_idx ON facts USING sift_col (id, entity_id, event_date, metric) WITH (key_order = 'entity_id, event_date', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid')" \
	"CREATE TABLE facts_tbl (id int, entity_id int NOT NULL, event_date timestamptz NOT NULL, metric int NOT NULL) USING sift_table WITH (autovacuum_enabled = false)" \
	"SELECT sift.table_set_option('facts_tbl', 'key_order', 'entity_id, id')" \
	"INSERT INTO facts_tbl SELECT id, entity_id, event_date, metric FROM facts" \
	"VACUUM (FREEZE, ANALYZE) facts, facts_tbl, entity_groups" >/dev/null || bail "storm setup failed"

# Session 1: Continuous readers (sift.enable_agg = on) on both sift_col (scoped) and sift_table
sql_db db_quiet <<'SQL' >"$D/storm_reader.out" 2>"$D/storm_reader.err" &
\set ON_ERROR_STOP on
SET sift.enable_agg = on;
SET max_parallel_workers_per_gather = 0;
DO $$
DECLARE
	t_end timestamptz := clock_timestamp() + interval '4 seconds';
	n int := 0;
	c bigint;
	s bigint;
BEGIN
	WHILE clock_timestamp() < t_end LOOP
		SELECT count(*), coalesce(sum(f.metric), 0) INTO c, s
		FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
		WHERE g.group_id = 1 + (n % 12);
		SELECT count(*), coalesce(sum(metric), 0) INTO c, s
		FROM facts_tbl WHERE entity_id BETWEEN 1 AND 60;
		n := n + 1;
	END LOOP;
	RAISE NOTICE 'readers=%', n;
END $$;
SELECT 'reader_ok';
SQL
r_pid=$!

# Session 2: Concurrent DML writers (INSERT / UPDATE / DELETE) on facts, facts_tbl, entity_groups
sql_db db_quiet <<'SQL' >"$D/storm_writer.out" 2>"$D/storm_writer.err" &
\set ON_ERROR_STOP on
DO $$
DECLARE
	t_end timestamptz := clock_timestamp() + interval '4 seconds';
	r int := 0;
BEGIN
	WHILE clock_timestamp() < t_end LOOP
		r := r + 1;
		INSERT INTO facts
		SELECT 100000 + r * 100 + g, 1 + ((r + g) % 120),
			timestamptz '2025-02-01 00:00:00+00' + (r + g) * interval '1 minute',
			(r * 7 + g) % 400
		FROM generate_series(1, 20) g;
		UPDATE facts SET metric = metric + 1 WHERE id BETWEEN (r * 10) AND (r * 10 + 4);
		DELETE FROM facts WHERE id BETWEEN (r * 10 + 5) AND (r * 10 + 9);

		INSERT INTO facts_tbl
		SELECT 100000 + r * 100 + g, 1 + ((r + g) % 120),
			timestamptz '2025-02-01 00:00:00+00' + (r + g) * interval '1 minute',
			(r * 7 + g) % 400
		FROM generate_series(1, 20) g;
		UPDATE facts_tbl SET metric = metric + 1 WHERE id BETWEEN (r * 10) AND (r * 10 + 4);
		DELETE FROM facts_tbl WHERE id BETWEEN (r * 10 + 5) AND (r * 10 + 9);

		IF r % 3 = 0 THEN
			INSERT INTO entity_groups VALUES (121 + (r % 10), 1 + (r % 12)) ON CONFLICT DO NOTHING;
		ELSE
			DELETE FROM entity_groups WHERE entity_id = 121 + (r % 10);
		END IF;
		COMMIT;
	END LOOP;
END $$;
SELECT 'writer_ok';
SQL
w_pid=$!

# Session 3: Concurrent maintenance (sift.maintain / VACUUM / scope refresh)
sql_db db_quiet <<'SQL' >"$D/storm_maint.out" 2>"$D/storm_maint.err" &
\set ON_ERROR_STOP on
DO $$
DECLARE
	t_end timestamptz := clock_timestamp() + interval '4 seconds';
	r int := 0;
BEGIN
	WHILE clock_timestamp() < t_end LOOP
		r := r + 1;
		PERFORM sift.maintain('facts_idx');
		COMMIT;
		PERFORM sift.maintain('facts_tbl');
		COMMIT;
		PERFORM sift._test_f2_scope_refresh('facts_idx');
		COMMIT;
	END LOOP;
END $$;
VACUUM facts;
VACUUM facts_tbl;
SELECT 'maint_ok';
SQL
m_pid=$!

# Session 4: Concurrent DDL churn (TRUNCATE + CREATE/DROP on sift_col and sift_table)
sql_db db_quiet <<'SQL' >"$D/storm_ddl.out" 2>"$D/storm_ddl.err" &
\set ON_ERROR_STOP on
SET sift.test_create_format1 = off;
DO $$
DECLARE
	t_end timestamptz := clock_timestamp() + interval '4 seconds';
	i int := 0;
BEGIN
	WHILE clock_timestamp() < t_end LOOP
		i := i + 1;
		EXECUTE format('CREATE TABLE churn_c_%s (id int, k int, v int) WITH (autovacuum_enabled = false)', i);
		EXECUTE format('CREATE INDEX churn_c_%s_idx ON churn_c_%s USING sift_col (id, k, v) WITH (key_order = ''k, id'')', i, i);
		EXECUTE format('INSERT INTO churn_c_%s SELECT g, g %% 16, g %% 100 FROM generate_series(1, 400) g', i);
		EXECUTE format('TRUNCATE churn_c_%s', i);
		EXECUTE format('INSERT INTO churn_c_%s SELECT g, g %% 8, g %% 50 FROM generate_series(1, 200) g', i);
		EXECUTE format('DROP TABLE churn_c_%s', i);

		EXECUTE format('CREATE TABLE churn_t_%s (id int, k int, v int) USING sift_table WITH (autovacuum_enabled = false)', i);
		EXECUTE format('INSERT INTO churn_t_%s SELECT g, g %% 16, g %% 100 FROM generate_series(1, 400) g', i);
		EXECUTE format('TRUNCATE churn_t_%s', i);
		EXECUTE format('INSERT INTO churn_t_%s SELECT g, g %% 8, g %% 50 FROM generate_series(1, 200) g', i);
		EXECUTE format('DROP TABLE churn_t_%s', i);
		COMMIT;
	END LOOP;
END $$;
SELECT 'ddl_ok';
SQL
d_pid=$!

wait "$r_pid"; r_rc=$?
wait "$w_pid"; w_rc=$?
wait "$m_pid"; m_rc=$?
wait "$d_pid"; d_rc=$?

[[ $r_rc -eq 0 ]] || diag "reader err: $(cat "$D/storm_reader.err")"
[[ $w_rc -eq 0 ]] || diag "writer err: $(cat "$D/storm_writer.err")"
[[ $m_rc -eq 0 ]] || diag "maint err: $(cat "$D/storm_maint.err")"
[[ $d_rc -eq 0 ]] || diag "ddl err: $(cat "$D/storm_ddl.err")"

check "storm: reader session exited cleanly ($r_rc)" test "$r_rc" -eq 0 -a "$(tail -n 1 "$D/storm_reader.out")" = "reader_ok"
check "storm: DML writer session exited cleanly ($w_rc)" test "$w_rc" -eq 0 -a "$(tail -n 1 "$D/storm_writer.out")" = "writer_ok"
check "storm: maint/VACUUM/scope refresh session exited cleanly ($m_rc)" test "$m_rc" -eq 0 -a "$(tail -n 1 "$D/storm_maint.out")" = "maint_ok"
check "storm: DDL TRUNCATE/CREATE/DROP churn session exited cleanly ($d_rc)" test "$d_rc" -eq 0 -a "$(tail -n 1 "$D/storm_ddl.out")" = "ddl_ok"

# Wait for background maintenance workers to settle, then verify integrity, parity, and zero leaks.
wait_for "[[ \$(sql_db db_quiet \"SELECT pending FROM sift._test_maint_stats()\") == 0 ]]" 30 || bail "post-storm maint did not settle"
sql_db db_quiet "VACUUM facts" "VACUUM facts_tbl" >/dev/null || bail "post-storm vacuum failed"

deadlocks=$(grep -cE 'deadlock detected|PANIC:|terminated by signal' "$D/postgres.log" || true)
check "storm: 0 crashes and 0 deadlocks in server log ($deadlocks)" test "$deadlocks" -eq 0

col_probs=$(sql_db db_quiet "SELECT count(*) FROM sift.check('facts_idx', true)")
tbl_probs=$(sql_db db_quiet "SELECT count(*) FROM sift.check('facts_tbl', true)")
check "storm: sift.check(..., true) reports 0 problems on sift_col ($col_probs) and sift_table ($tbl_probs)" \
	test "$col_probs" -eq 0 -a "$tbl_probs" -eq 0

parity_except_all() {
	local q=$1
	sql_db db_quiet "BEGIN ISOLATION LEVEL REPEATABLE READ;
		SET LOCAL sift.enable_agg = on;
		SET LOCAL max_parallel_workers_per_gather = 0;
		CREATE TEMP TABLE _a ON COMMIT DROP AS $q;
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL enable_indexonlyscan = off;
		CREATE TEMP TABLE _b ON COMMIT DROP AS $q;
		SELECT (SELECT count(*) FROM (SELECT * FROM _a EXCEPT ALL SELECT * FROM _b) x)
		     + (SELECT count(*) FROM (SELECT * FROM _b EXCEPT ALL SELECT * FROM _a) y);
		COMMIT;" | tail -n 1
}

p_col=$(parity_except_all "SELECT g.group_id, count(*), sum(f.metric), min(f.metric), max(f.metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id GROUP BY 1 ORDER BY 1")
p_tbl=$(parity_except_all "SELECT entity_id % 16 AS b, count(*), sum(metric), min(metric), max(metric) FROM facts_tbl GROUP BY 1 ORDER BY 1")
check "storm: exact EXCEPT ALL parity vs PG SeqScan (sift_col diff=$p_col, sift_table diff=$p_tbl)" \
	test "$p_col" = "0" -a "$p_tbl" = "0"

# Drop churn + test tables and verify zero leftover relations/orphans (finish runs full leakcheck).
col_orphans=$(sql_db db_quiet "SELECT sift._test_f2_sweep('facts_idx')")
tbl_orphans=$(sql_db db_quiet "SELECT sift._test_f2_sweep('facts_tbl')")
leftover_churn=$(sql_db db_quiet "SELECT count(*) FROM pg_class WHERE relname LIKE 'churn_%'")
sql_db db_quiet "DROP TABLE facts, facts_tbl, entity_groups" >/dev/null || bail "final drop failed"
sql_db db_busy "DROP TABLE facts" >/dev/null || bail "busy drop failed"
check "storm: 0 orphan files and 0 leftover churn tables (col=$col_orphans tbl=$tbl_orphans churn=$leftover_churn)" \
	test "$col_orphans" -eq 0 -a "$tbl_orphans" -eq 0 -a "$leftover_churn" -eq 0

finish
