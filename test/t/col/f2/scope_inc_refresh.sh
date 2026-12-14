#!/usr/bin/env bash
# Format 2.0 sift_scope incremental refresh TAP regression suite (Cases C & F):
#   - 4-partition facts / dim_pairs fixture (facts_base + facts_scope)
#   - Case C: Gated concurrent REINDEX INDEX CONCURRENTLY facts_scope racing
#             mid-build bridged compaction on partition 1 + concurrent DML,
#             verifying valid index + journal, exact EXCEPT ALL parity vs PG SeqScan,
#             sift.check('facts_scope', true) = 0, and pg_ls_tmpdir() = 0.
#   - Case F: Parallel full rebuild (max_parallel_maintenance_workers = 2) with
#             telemetry verification (full_builds >= 1, parallel_workers_launched >= 1)
#             and concurrent queued DDL deadlock check (ALTER INDEX + ALTER TABLE).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 18
node_init sir 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_worker_processes = 12
max_parallel_workers = 8
max_parallel_maintenance_workers = 2
max_parallel_workers_per_gather = 2
maintenance_work_mem = '64MB'"
node_start sir || bail "start failed"
D=$(dir sir)

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock sir)" -p "$(port sir)" -U postgres -d "$(node_db sir)" "$@"
}

sql sir "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# Seed deterministic 4-partition facts / dim_pairs fixture.
psql_fresh <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '32MB';
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE dim_pairs (
	member_id int NOT NULL,
	scope_key int NOT NULL,
	PRIMARY KEY (member_id, scope_key)
) WITH (autovacuum_enabled = false);

INSERT INTO dim_pairs
SELECT m, ((m - 1) / 40) + 1
FROM generate_series(1, 320) m;

CREATE TABLE facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	kind int NOT NULL,
	metric int NOT NULL,
	active bool NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

CREATE INDEX facts_base ON facts
	USING sift_col (id, member_id, event_day, kind, metric, active)
	WITH (key_order = 'member_id, event_day', preagg = 'off', track_changes = 'ctid');

SELECT sift._test_f2_split_many('facts_base', 1, NULL, 3, 80);

INSERT INTO facts
SELECT
	i,
	1 + ((i - 1) % 320),
	date '2025-01-01' + ((i * 7) % 90),
	i % 4,
	100 + ((i * 19) % 500),
	(i % 11) <> 0
FROM generate_series(1, 16000) i;

SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;

SELECT bool_and(c.done)
FROM sift._test_f2_partitions('facts_base') part
CROSS JOIN LATERAL (
	SELECT array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', part.part_id, part.key_lo) p
) g
CROSS JOIN LATERAL sift._test_f2_compact('facts_base', part.part_id, part.key_lo, g.ids) c;

ANALYZE facts, dim_pairs;

CREATE INDEX facts_scope ON facts USING sift_scope (member_id, event_day)
	WITH (base = 'facts_base', pairs = 'dim_pairs(member_id, scope_key)',
		  dims = 'kind', measures = 'metric', ring_cols = 'id, kind, metric',
		  topk = '12', refresh = 'manual')
	WHERE active;
SQL

check "fixture: 4 base partitions intact" \
	test "$(sql sir "SELECT count(*) FROM sift._test_f2_partitions('facts_base')")" = "4"

verify_parity() {
	local label=$1 diff_cnt
	diff_cnt=$(psql_fresh <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_workers_per_gather = 0;

SET sift.agg_force = on;
SET sift.enable_agg = on;
CREATE TEMP TABLE got_agg AS
SELECT d.scope_key, f.kind, count(*) AS c, sum(f.metric) AS s, min(f.metric) AS mn, max(f.metric) AS mx
FROM facts f JOIN dim_pairs d USING (member_id)
WHERE d.scope_key IN (1, 3, 5, 8) AND f.active
GROUP BY d.scope_key, f.kind;

CREATE TEMP TABLE got_top AS
SELECT id, member_id, event_day, kind, metric
FROM facts
WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1)
ORDER BY metric DESC, id DESC LIMIT 12;

SET sift.agg_force = off;
SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
CREATE TEMP TABLE exp_agg AS
SELECT d.scope_key, f.kind, count(*) AS c, sum(f.metric) AS s, min(f.metric) AS mn, max(f.metric) AS mx
FROM facts f JOIN dim_pairs d USING (member_id)
WHERE d.scope_key IN (1, 3, 5, 8) AND f.active
GROUP BY d.scope_key, f.kind;

CREATE TEMP TABLE exp_top AS
SELECT id, member_id, event_day, kind, metric
FROM facts
WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1)
ORDER BY metric DESC, id DESC LIMIT 12;

SELECT
	(SELECT count(*) FROM (SELECT * FROM got_agg EXCEPT ALL SELECT * FROM exp_agg) d1) +
	(SELECT count(*) FROM (SELECT * FROM exp_agg EXCEPT ALL SELECT * FROM got_agg) d2) +
	(SELECT count(*) FROM (SELECT * FROM got_top EXCEPT ALL SELECT * FROM exp_top) d3) +
	(SELECT count(*) FROM (SELECT * FROM exp_top EXCEPT ALL SELECT * FROM got_top) d4);
SQL
	)
	check "$label: exact EXCEPT ALL parity vs PG SeqScan (diffs=${diff_cnt:-err})" \
		test "$diff_cnt" = "0"
}

verify_parity "init"

# ============================================================================
# Case C: Gated concurrent REINDEX + mid-build compaction + DML
# ============================================================================
# Seed a second L2 part in partition 1 so bridged compaction runs during REINDEX CONCURRENTLY.
psql_fresh <<'SQL' >/dev/null || bail "case C seed failed"
SET sift.test_limits = 'f2_granule_rows=64';
INSERT INTO facts
SELECT 40000 + i, 1 + (i % 40), date '2025-02-10' + (i % 20), i % 4, 210 + (i % 90), true
FROM generate_series(1, 320) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab;
WITH g AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level < 2
)
SELECT done FROM g, sift._test_f2_compact('facts_base', 1, NULL, g.ids) WHERE g.ids IS NOT NULL;
WITH g AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level < 2
)
SELECT done FROM g, sift._test_f2_compact('facts_base', 1, NULL, g.ids) WHERE g.ids IS NOT NULL;
SELECT busy FROM sift.maintain('facts_scope');
SQL

# Gate: session 1 runs REINDEX INDEX CONCURRENTLY facts_scope while session 2 runs
# mid-build bridged compaction on partition 1 plus DML on facts and dim_pairs.
psql_fresh >"$D/case_c_ric.out" 2>"$D/case_c_ric.err" <<'SQL' &
SET statement_timeout = '15s'; -- # timeout-ok: bounds concurrent REINDEX + mid-build compaction gate
SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=64';
REINDEX INDEX CONCURRENTLY facts_scope;
SELECT 'ric_ok';
SQL
ric_pid=$!

psql_fresh >"$D/case_c_mut.out" 2>"$D/case_c_mut.err" <<'SQL' &
SET statement_timeout = '15s'; -- # timeout-ok: bounds concurrent REINDEX + mid-build compaction gate
SET sift.test_limits = 'f2_granule_rows=64';
DO $$
DECLARE
	ids bigint[];
	k int := 0;
BEGIN
	-- Compact partition 1 L2 parts with bridge lineage enabled while RIC is active.
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] INTO ids
	FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 2;
	IF ids IS NOT NULL AND array_length(ids, 1) >= 2 THEN
		PERFORM sift._test_f2_scope_compact_bridged('facts_base', 1, NULL, ids);
	END IF;
	COMMIT;
	WHILE k < 3 LOOP
		INSERT INTO facts VALUES (50000 + k, 1 + k, date '2025-03-15', k % 4, 700 + k, true);
		UPDATE facts SET metric = metric + 5 WHERE id = 10 + k;
		INSERT INTO dim_pairs VALUES (1000 + k, 1) ON CONFLICT DO NOTHING;
		COMMIT;
		k := k + 1;
	END LOOP;
END $$;
SELECT 'mut_ok';
SQL
mut_pid=$!

wait "$ric_pid"; ric_rc=$?
wait "$mut_pid"; mut_rc=$?
[[ $ric_rc -eq 0 ]] || diag "Case C ric err: $(cat "$D/case_c_ric.err")"
[[ $mut_rc -eq 0 ]] || diag "Case C mut err: $(cat "$D/case_c_mut.err")"

check "Case C: REINDEX CONCURRENTLY + mid-build compaction finished cleanly (ric=$ric_rc mut=$mut_rc)" \
	test "$ric_rc" -eq 0 -a "$mut_rc" -eq 0 \
		-a "$(tail -n 1 "$D/case_c_ric.out")" = "ric_ok" \
		-a "$(tail -n 1 "$D/case_c_mut.out")" = "mut_ok"

check "Case C: facts_scope and pair journal remain valid" \
	test "$(sql sir "SELECT bool_and(indisvalid) FROM pg_index WHERE indexrelid IN ('facts_scope'::regclass, 'dim_pairs_member_id_scope_key_sift_journal'::regclass)")" = "t"

sql sir "SET sift.test_limits = 'f2_granule_rows=64'; SELECT busy FROM sift.maintain('facts_scope');" >/dev/null || bail "Case C post-maintain failed"
verify_parity "Case C"
check "Case C: sift.check('facts_scope', true) = 0" \
	test "$(sql sir "SELECT count(*) FROM sift.check('facts_scope', true)")" = "0"
check "Case C: pg_ls_tmpdir() = 0" \
	test "$(sql sir "SELECT count(*) FROM pg_ls_tmpdir()")" = "0"

# ============================================================================
# Case F: Parallel full rebuild + queued DDL deadlock check
# ============================================================================
# Run parallel REINDEX INDEX facts_scope and assert telemetry counters.
par_stats=$(psql_fresh <<'SQL'
SET max_parallel_maintenance_workers = 2;
SET max_parallel_workers = 8;
SET maintenance_work_mem = '64MB';
SET sift.test_limits = 'f2_granule_rows=64';
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
REINDEX INDEX facts_scope;
SELECT full_builds || '|' || rebuild_reason || '|' || parallel_workers_launched
FROM sift._test_f2_scope_refresh_stats(true);
SQL
)
par_line=$(tail -n 1 <<<"$par_stats")
IFS='|' read -r par_full par_reason par_workers <<<"$par_line"
diag "Case F (parallel REINDEX): full_builds=${par_full:-0} reason=${par_reason:-none} workers=${par_workers:-0}"

check "Case F: parallel REINDEX recorded full_builds >= 1 (got ${par_full:-0})" \
	test "${par_full:-0}" -ge 1
check "Case F: parallel REINDEX launched >= 1 worker (got ${par_workers:-0})" \
	test "${par_workers:-0}" -ge 1
verify_parity "Case F (parallel REINDEX)"
check "Case F: sift.check('facts_scope', true) = 0 after parallel REINDEX" \
	test "$(sql sir "SELECT count(*) FROM sift.check('facts_scope', true)")" = "0"

# Concurrent queued DDL deadlock gate: race parallel full rebuild (REINDEX and
# sift.maintain after journal reset) against queued ALTER INDEX and ALTER TABLE.
run_ddl_race() {
	local tag=$1 rebuild_sql=$2 ddl_sql=$3
	local r_rc d_rc r_pid d_pid
	psql_fresh >"$D/race_${tag}_rebuild.out" 2>"$D/race_${tag}_rebuild.err" <<SQL &
SET statement_timeout = '10s'; -- # timeout-ok: bounds cross-process leader/worker deadlock with queued DDL waiters
SET max_parallel_maintenance_workers = 2;
SET max_parallel_workers = 8;
SET maintenance_work_mem = '64MB';
SET sift.test_limits = 'f2_granule_rows=64';
$rebuild_sql
SELECT 'rebuild_ok';
SQL
	r_pid=$!

	psql_fresh >"$D/race_${tag}_ddl.out" 2>"$D/race_${tag}_ddl.err" <<SQL &
SET statement_timeout = '10s'; -- # timeout-ok: bounds cross-process leader/worker deadlock with queued DDL waiters
DO \$\$
DECLARE
	k int := 0;
BEGIN
	WHILE k < 4 LOOP
		BEGIN
			EXECUTE \$ddl\$$ddl_sql\$ddl\$;
			k := k + 1;
		EXCEPTION WHEN lock_not_available THEN
			PERFORM pg_sleep(0.01);
		END;
		COMMIT;
	END LOOP;
END \$\$;
SELECT 'ddl_ok';
SQL
	d_pid=$!

	wait "$r_pid"; r_rc=$?
	wait "$d_pid"; d_rc=$?
	[[ $r_rc -eq 0 ]] || diag "race $tag rebuild err: $(cat "$D/race_${tag}_rebuild.err")"
	[[ $d_rc -eq 0 ]] || diag "race $tag ddl err: $(cat "$D/race_${tag}_ddl.err")"
	check "Case F ($tag): parallel rebuild + queued DDL finished cleanly (rebuild=$r_rc ddl=$d_rc)" \
		test "$r_rc" -eq 0 -a "$d_rc" -eq 0 \
			-a "$(tail -n 1 "$D/race_${tag}_rebuild.out")" = "rebuild_ok" \
			-a "$(tail -n 1 "$D/race_${tag}_ddl.out")" = "ddl_ok"
}

run_ddl_race "reindex_alter_index" \
	"REINDEX INDEX facts_scope;" \
	"ALTER INDEX facts_scope SET (refresh = 'manual')"

run_ddl_race "reindex_alter_table" \
	"REINDEX INDEX facts_scope;" \
	"ALTER TABLE facts SET (fillfactor = 90)"

# Trigger a full rebuild via sift.maintain() (journal reset) racing queued ALTER TABLE.
psql_fresh <<'SQL' >/dev/null || bail "Case F journal reset failed"
TRUNCATE dim_pairs;
INSERT INTO dim_pairs
SELECT m, ((m - 1) / 40) + 1
FROM generate_series(1, 320) m;
SQL

run_ddl_race "maintain_alter_table" \
	"SELECT busy FROM sift.maintain('facts_scope');" \
	"ALTER TABLE facts SET (fillfactor = 95)"

verify_parity "Case F (post DDL races)"
check "Case F: sift.check('facts_scope', true) = 0 after DDL races" \
	test "$(sql sir "SELECT count(*) FROM sift.check('facts_scope', true)")" = "0"
check "Case F: pg_ls_tmpdir() = 0 after DDL races" \
	test "$(sql sir "SELECT count(*) FROM pg_ls_tmpdir()")" = "0"
check "Case F: 4 base partitions still intact" \
	test "$(sql sir "SELECT count(*) FROM sift._test_f2_partitions('facts_base')")" = "4"

finish
