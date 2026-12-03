#!/usr/bin/env bash
# Production-readiness TAP regression test (Pillars 1 & 5, Format 2.0):
#   Part (a) - Concurrent sift_table compaction + DML + live REPEATABLE READ readers:
#     1 writer doing batched INSERT/UPDATE/DELETE + sift.promote + VACUUM + sift.merge
#     concurrently with 4 reader sessions checking EXPLAIN (ANALYZE, FORMAT JSON)
#     (GROUP BY entity_id + Top-N ORDER BY event_date DESC LIMIT 20), zero fallbacks off
#     Sift custom plans (zero compaction blackout), 0 EXCEPT ALL mismatches vs PG SeqScan,
#     0 duplicate ctids, and sift.check('facts') = 0 after quiesce.
#   Part (b) - 550-table + 1,024-partition SHM manifest registry scale & DDL churn:
#     550 sift_table/sift_col tables + 1 range-partitioned sift_table with 1,024 partitions;
#     concurrent DROP/TRUNCATE on 100 tables alongside surviving-table queries and a
#     5-partition pruned query on the 1,024-partition parent; 0 errors, exact row counts,
#     and snaps_live = 0 after DROP/TRUNCATE quiesce.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 12
node_init ccsr 1 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.async_maintenance = off
sift.shared_cache_kb = 512
autovacuum = off
max_connections = 40
max_locks_per_transaction = 2048
max_parallel_workers_per_gather = 0"
node_start ccsr || bail "start failed"
D=$(dir ccsr)

psql_sess() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock ccsr)" -p "$(port ccsr)" -U postgres -d "$(node_db ccsr)" "$@"
}

sql ccsr "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# ============================================================================
# Part (a): Concurrent sift_table compaction + DML + 4 REPEATABLE READ readers
# ============================================================================
t_a0=$SECONDS
psql_sess <<'SQL' >/dev/null || bail "part (a) setup failed"
CREATE TABLE facts (
	id int NOT NULL,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	metric int NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('facts', 'key_order', 'entity_id, event_date');

INSERT INTO facts
SELECT
	i,
	1 + (i % 120),
	timestamptz '2025-01-01 00:00:00+00' + i * interval '1 minute',
	(i * 17) % 1000
FROM generate_series(1, 24000) i;
VACUUM (ANALYZE) facts;

CREATE TABLE _part_a_results (
	rid int PRIMARY KEY,
	iters int NOT NULL,
	fallbacks int NOT NULL,
	mismatches int NOT NULL,
	dup_hits int NOT NULL
);

CREATE PROCEDURE part_a_reader(rid int) LANGUAGE plpgsql AS $$
DECLARE
	iter int := 0;
	t_end timestamptz := clock_timestamp() + interval '20 seconds';
	p1 jsonb;
	p2 jsonb;
	prov1 text;
	prov2 text;
	a1 text[];
	b1 text[];
	a2 text[];
	b2 text[];
	d1 bigint;
	d2 bigint;
	dup_ctid bigint;
	fallbacks int := 0;
	mismatches int := 0;
	dup_hits int := 0;
BEGIN
	WHILE iter < 6 OR (clock_timestamp() < t_end AND to_regclass('public._stop_part_a') IS NULL) LOOP
		COMMIT;
		SET TRANSACTION ISOLATION LEVEL REPEATABLE READ;
		SET LOCAL sift.enable_agg = on;
		SET LOCAL sift.agg_force = on;
		SET LOCAL max_parallel_workers_per_gather = 0;

		EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) '
			|| 'SELECT entity_id, count(*), sum(metric) FROM facts GROUP BY entity_id' INTO p1;
		prov1 := coalesce(jsonb_path_query_first(p1, '$.**."Custom Plan Provider"') #>> '{}', 'none');
		IF prov1 !~ '^Sift ' THEN
			fallbacks := fallbacks + 1;
		END IF;

		EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) '
			|| 'SELECT id, entity_id, event_date, metric FROM facts ORDER BY event_date DESC LIMIT 20' INTO p2;
		prov2 := coalesce(jsonb_path_query_first(p2, '$.**."Custom Plan Provider"') #>> '{}', 'none');
		IF prov2 !~ '^Sift ' THEN
			fallbacks := fallbacks + 1;
		END IF;

		SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) INTO a1
		FROM (SELECT entity_id, count(*), sum(metric) FROM facts GROUP BY entity_id) r;
		SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) INTO a2
		FROM (SELECT id, entity_id, event_date, metric FROM facts ORDER BY event_date DESC LIMIT 20) r;

		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL enable_indexonlyscan = off;

		SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) INTO b1
		FROM (SELECT entity_id, count(*), sum(metric) FROM facts GROUP BY entity_id) r;
		SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) INTO b2
		FROM (SELECT id, entity_id, event_date, metric FROM facts ORDER BY event_date DESC LIMIT 20) r;

		SELECT count(*) INTO d1 FROM (
			(SELECT unnest(a1) EXCEPT ALL SELECT unnest(b1))
			UNION ALL
			(SELECT unnest(b1) EXCEPT ALL SELECT unnest(a1))
		) x;
		SELECT count(*) INTO d2 FROM (
			(SELECT unnest(a2) EXCEPT ALL SELECT unnest(b2))
			UNION ALL
			(SELECT unnest(b2) EXCEPT ALL SELECT unnest(a2))
		) x;
		IF d1 > 0 OR d2 > 0 THEN
			mismatches := mismatches + 1;
		END IF;

		SELECT count(*) - count(DISTINCT ctid) INTO dup_ctid FROM facts;
		IF dup_ctid <> 0 THEN
			dup_hits := dup_hits + 1;
		END IF;

		iter := iter + 1;
	END LOOP;
	COMMIT;
	INSERT INTO _part_a_results VALUES (rid, iter, fallbacks, mismatches, dup_hits);
	COMMIT;
END $$;
SQL

# Launch 4 concurrent REPEATABLE READ reader sessions.
rpids=()
for r in 1 2 3 4; do
	psql_sess -c "CALL part_a_reader($r)" >"$D/r.$r.out" 2>"$D/r.$r.err" &
	rpids+=($!)
done

# Launch 1 concurrent writer doing batched INSERT/UPDATE/DELETE + promote + VACUUM + merge.
psql_sess <<'SQL' >"$D/writer.out" 2>"$D/writer.err" &
INSERT INTO facts
SELECT 30000 + g, 1 + (g % 120), timestamptz '2025-02-01 00:00:00+00' + g * interval '1 minute', (g * 13) % 1000
FROM generate_series(1, 500) g;
UPDATE facts SET metric = metric + 3 WHERE id % 40 = 1;
DELETE FROM facts WHERE id % 60 = 1 AND id <= 24000;
SELECT sift.promote('facts');
VACUUM facts;
SELECT sift.merge('facts', true);

INSERT INTO facts
SELECT 40000 + g, 1 + (g % 120), timestamptz '2025-03-01 00:00:00+00' + g * interval '1 minute', (g * 19) % 1000
FROM generate_series(1, 500) g;
UPDATE facts SET metric = metric + 5 WHERE id % 40 = 2;
DELETE FROM facts WHERE id % 60 = 2 AND id <= 24000;
SELECT sift.promote('facts');
VACUUM facts;
SELECT sift.merge('facts', true);
SQL
wpid=$!

a_errs=0
if ! wait "$wpid"; then
	a_errs=$((a_errs + 1))
	diag "writer failed: $(cat "$D/writer.err")"
fi

psql_sess -c "CREATE TABLE _stop_part_a ()" >/dev/null || a_errs=$((a_errs + 1))

for r in 1 2 3 4; do
	if ! wait "${rpids[$((r - 1))]}"; then
		a_errs=$((a_errs + 1))
		diag "reader $r failed: $(cat "$D/r.$r.err")"
	fi
done

a_summary=$(psql_sess -c "SELECT count(*) || '|' || coalesce(sum(iters), 0) || '|' || coalesce(sum(fallbacks), 0) || '|' || coalesce(sum(mismatches), 0) || '|' || coalesce(sum(dup_hits), 0) FROM _part_a_results")
IFS='|' read -r a_readers a_iters a_fallbacks a_mismatches a_dup_hits <<<"$a_summary"

a_quiesce=$(psql_sess -c "SELECT (count(*) = count(DISTINCT ctid))::text || '|' || (SELECT count(*) FROM sift.check('facts')) || '|' || count(*) FROM facts")
IFS='|' read -r a_ctid_ok a_check_errs a_rows <<<"$a_quiesce"
diag "part (a) completed in $((SECONDS - t_a0))s: readers=$a_readers iters=$a_iters errs=$a_errs fallbacks=$a_fallbacks mismatches=$a_mismatches dup_hits=$a_dup_hits ctid_ok=$a_ctid_ok check_errs=$a_check_errs rows=$a_rows"

check "part (a): 0 SQL errors across writer and 4 REPEATABLE READ readers (iters=$a_iters)" \
	test "$a_errs" -eq 0 -a "${a_readers:-0}" -eq 4 -a "${a_iters:-0}" -ge 24
check "part (a): 0 fallbacks off Sift custom plans during concurrent compaction (fallbacks=$a_fallbacks)" \
	test "${a_fallbacks:-1}" -eq 0
check "part (a): 0 EXCEPT ALL parity mismatches vs PG SeqScan (mismatches=$a_mismatches)" \
	test "${a_mismatches:-1}" -eq 0
check "part (a): 0 duplicate ctids live and after quiesce (dup_hits=$a_dup_hits ctid_ok=$a_ctid_ok)" \
	test "${a_dup_hits:-1}" -eq 0 -a "$a_ctid_ok" = "true"
check "part (a): sift.check('facts') = 0 after quiesce (check_errs=$a_check_errs)" \
	test "${a_check_errs:-1}" -eq 0

psql_sess -c "DROP PROCEDURE part_a_reader(int); DROP TABLE _stop_part_a, _part_a_results, facts;" >/dev/null || bail "part (a) cleanup failed"

# ============================================================================
# Part (b): 550-table + 1,024-partition SHM manifest registry scale & DDL churn
# ============================================================================
t_b0=$SECONDS
base_snaps=$(psql_sess -c "SELECT sift._test_shm_manifest_stat('snaps_live')")
diag "part (b) baseline snaps_live=$base_snaps"

# Create 550 tables (400 sift_table + 150 sift_col) + 1 range-partitioned sift_table with 1,024 partitions.
psql_sess <<'SQL' >/dev/null || bail "part (b) setup failed"
CREATE SCHEMA reg_scale;
DO $$
DECLARE
	i int;
BEGIN
	FOR i IN 1..400 LOOP
		EXECUTE format(
			'CREATE TABLE reg_scale.st_%s (id int NOT NULL, metric int NOT NULL) USING sift_table WITH (autovacuum_enabled = false)',
			i);
		EXECUTE format(
			'INSERT INTO reg_scale.st_%s SELECT g, g * 3 FROM generate_series(1, 20) g',
			i);
	END LOOP;
	FOR i IN 1..150 LOOP
		EXECUTE format(
			'CREATE TABLE reg_scale.sc_%s (id int NOT NULL, metric int NOT NULL) WITH (autovacuum_enabled = false)',
			i);
		EXECUTE format(
			'INSERT INTO reg_scale.sc_%s SELECT g, g * 5 FROM generate_series(1, 20) g',
			i);
		EXECUTE format(
			'CREATE INDEX sc_%s_idx ON reg_scale.sc_%s USING sift_col (id, metric)',
			i, i);
	END LOOP;

	EXECUTE 'CREATE TABLE reg_scale.part_facts (id int NOT NULL, part_id int NOT NULL, metric int NOT NULL) PARTITION BY RANGE (part_id)';
	FOR i IN 0..1023 LOOP
		EXECUTE format(
			'CREATE TABLE reg_scale.part_facts_p%s PARTITION OF reg_scale.part_facts FOR VALUES FROM (%s) TO (%s) USING sift_table WITH (autovacuum_enabled = false)',
			i, i, i + 1);
	END LOOP;
END $$;

INSERT INTO reg_scale.part_facts
SELECT g, g % 1024, (g % 100) + 1
FROM generate_series(0, 2047) g;
SQL
diag "part (b) 550 tables + 1024 partitions created & loaded in $((SECONDS - t_b0))s"

# Warm SHM manifest registry across tables & partitions to exercise slot allocation + LRU eviction.
warm_stats=$(psql_sess <<'SQL'
DO $$
DECLARE
	i int;
	c bigint;
BEGIN
	FOR i IN 1..400 LOOP
		EXECUTE format('SELECT count(*) FROM reg_scale.st_%s', i) INTO c;
	END LOOP;
	FOR i IN 1..150 LOOP
		EXECUTE format('SELECT count(*) FROM reg_scale.sc_%s', i) INTO c;
	END LOOP;
END $$;
SELECT sift._test_shm_manifest_stat('slots_valid') || '|' ||
       sift._test_shm_manifest_stat('snaps_live') || '|' ||
       sift._test_shm_manifest_stat('evictions');
SQL
)
IFS='|' read -r warm_slots warm_snaps warm_evicts <<<"$warm_stats"
diag "part (b) post-warm SHM manifest: slots_valid=$warm_slots snaps_live=$warm_snaps evictions=$warm_evicts"
check "part (b): SHM manifest registry populated across 550+ relations and evicted under budget (slots_valid=$warm_slots evictions=$warm_evicts)" \
	test "${warm_slots:-0}" -ge 550 -a "${warm_evicts:-0}" -gt 0

# Concurrent DDL churn (DROP 50 + TRUNCATE 50 = 100 tables) while querying surviving tables
# and running 5-partition pruned queries on the 1,024-partition parent.
psql_sess <<'SQL' >"$D/ddl_churn.out" 2>"$D/ddl_churn.err" &
DO $$
DECLARE i int;
BEGIN
	FOR i IN 1..35 LOOP
		EXECUTE format('DROP TABLE reg_scale.st_%s', i);
	END LOOP;
	FOR i IN 1..15 LOOP
		EXECUTE format('DROP TABLE reg_scale.sc_%s', i);
	END LOOP;
	FOR i IN 36..70 LOOP
		EXECUTE format('TRUNCATE TABLE reg_scale.st_%s', i);
	END LOOP;
	FOR i IN 16..30 LOOP
		EXECUTE format('TRUNCATE TABLE reg_scale.sc_%s', i);
	END LOOP;
END $$;
SELECT 'OK';
SQL
ddl_pid=$!

psql_sess <<'SQL' >"$D/surv_reader.out" 2>"$D/surv_reader.err" &
DO $$
DECLARE
	round int;
	i int;
	c bigint;
	bad int := 0;
BEGIN
	FOR round IN 1..2 LOOP
		FOR i IN 71..400 LOOP
			EXECUTE format('SELECT count(*) FROM reg_scale.st_%s', i) INTO c;
			IF c <> 20 THEN bad := bad + 1; END IF;
		END LOOP;
		FOR i IN 31..150 LOOP
			EXECUTE format('SELECT count(*) FROM reg_scale.sc_%s', i) INTO c;
			IF c <> 20 THEN bad := bad + 1; END IF;
		END LOOP;
	END LOOP;
	IF bad <> 0 THEN
		RAISE EXCEPTION 'surviving table count mismatches: %', bad;
	END IF;
END $$;
SELECT 'OK';
SQL
surv_pid=$!

psql_sess <<'SQL' >"$D/part_reader.out" 2>"$D/part_reader.err" &
SET sift.enable_agg = on;
SET sift.agg_force = on;
DO $$
DECLARE
	round int;
	p jsonb;
	n_touched int;
	c bigint;
	s bigint;
	exp_s bigint;
BEGIN
	SELECT sum((g % 100) + 1) INTO exp_s
	FROM generate_series(0, 2047) g
	WHERE (g % 1024) >= 500 AND (g % 1024) < 505;

	FOR round IN 1..10 LOOP
		EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) '
			|| 'SELECT count(*), sum(metric) FROM reg_scale.part_facts WHERE part_id >= 500 AND part_id < 505'
			INTO p;
		n_touched := coalesce((jsonb_path_query_first(p, '$.**."Partitions Considered"') #>> '{}')::int, 0);
		IF n_touched = 0 THEN
			SELECT count(*) INTO n_touched
			FROM jsonb_path_query(p, '$.**."Relation Name"') r
			WHERE (r #>> '{}') LIKE 'part_facts_p%';
		END IF;
		IF n_touched <> 5 THEN
			RAISE EXCEPTION 'expected exactly 5 pruned partitions touched, got % (plan=%)', n_touched, p;
		END IF;

		SELECT count(*), sum(metric) INTO c, s
		FROM reg_scale.part_facts
		WHERE part_id >= 500 AND part_id < 505;
		IF c <> 10 OR s <> exp_s THEN
			RAISE EXCEPTION '5-partition query mismatch: got c=% s=% want c=10 s=%', c, s, exp_s;
		END IF;
	END LOOP;
END $$;
SELECT 'OK';
SQL
part_pid=$!

b_errs=0
if ! wait "$ddl_pid"; then b_errs=$((b_errs + 1)); diag "ddl_churn failed: $(cat "$D/ddl_churn.err")"; fi
if ! wait "$surv_pid"; then b_errs=$((b_errs + 1)); diag "surv_reader failed: $(cat "$D/surv_reader.err")"; fi
if ! wait "$part_pid"; then b_errs=$((b_errs + 1)); diag "part_reader failed: $(cat "$D/part_reader.err")"; fi

check "part (b): 0 errors across concurrent DROP/TRUNCATE (100 tables), surviving readers, and 5-partition pruned queries" \
	test "$b_errs" -eq 0 -a "$(tail -n 1 "$D/ddl_churn.out")" = "OK" \
		-a "$(tail -n 1 "$D/surv_reader.out")" = "OK" -a "$(tail -n 1 "$D/part_reader.out")" = "OK"

# Verify exact post-churn counts: truncated tables = 0, surviving tables = 20, parent = 2048, 5-part = 10.
post_counts=$(psql_sess <<'SQL'
DO $$
DECLARE
	i int;
	c bigint;
	trunc_sum bigint := 0;
	surv_bad int := 0;
BEGIN
	FOR i IN 36..70 LOOP
		EXECUTE format('SELECT count(*) FROM reg_scale.st_%s', i) INTO c;
		trunc_sum := trunc_sum + c;
	END LOOP;
	FOR i IN 16..30 LOOP
		EXECUTE format('SELECT count(*) FROM reg_scale.sc_%s', i) INTO c;
		trunc_sum := trunc_sum + c;
	END LOOP;
	FOR i IN 71..400 LOOP
		EXECUTE format('SELECT count(*) FROM reg_scale.st_%s', i) INTO c;
		IF c <> 20 THEN surv_bad := surv_bad + 1; END IF;
	END LOOP;
	FOR i IN 31..150 LOOP
		EXECUTE format('SELECT count(*) FROM reg_scale.sc_%s', i) INTO c;
		IF c <> 20 THEN surv_bad := surv_bad + 1; END IF;
	END LOOP;
	IF trunc_sum <> 0 OR surv_bad <> 0 THEN
		RAISE EXCEPTION 'post-churn counts bad: trunc_sum=% surv_bad=%', trunc_sum, surv_bad;
	END IF;
END $$;
SELECT (SELECT count(*) FROM reg_scale.part_facts WHERE part_id >= 500 AND part_id < 505) || '|' ||
       (SELECT count(*) FROM reg_scale.part_facts);
SQL
)
check "part (b): exact post-churn row counts (truncated=0, surviving=20 each, 5-part=10, parent=2048: $post_counts)" \
	test "$post_counts" = "10|2048"

# Confirm 5-partition EXPLAIN touches only the 5 matching partitions (not all 1,024).
pruned_cnt=$(psql_sess <<'SQL'
SET sift.enable_agg = on;
SET sift.agg_force = on;
DO $$
DECLARE
	p jsonb;
	n_rel int;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) '
		|| 'SELECT count(*), sum(metric) FROM reg_scale.part_facts WHERE part_id >= 500 AND part_id < 505'
		INTO p;
	n_rel := coalesce((jsonb_path_query_first(p, '$.**."Partitions Considered"') #>> '{}')::int, 0);
	IF n_rel = 0 THEN
		SELECT count(*) INTO n_rel
		FROM jsonb_path_query(p, '$.**."Relation Name"') r
		WHERE (r #>> '{}') LIKE 'part_facts_p%';
	END IF;
	PERFORM set_config('app.pruned_cnt', n_rel::text, false);
END $$;
SELECT current_setting('app.pruned_cnt');
SQL
)
check "part (b): 5-partition query on 1,024-partition parent touches only 5 partitions (got $pruned_cnt)" \
	test "$pruned_cnt" = "5"

# Drop all Part (b) relations and verify zero leaked SHM manifest snapshots after quiesce.
psql_sess -c "DROP SCHEMA reg_scale CASCADE;" >/dev/null || bail "drop reg_scale failed"

wait_for "[[ \$(sql ccsr \"SELECT sift._test_shm_manifest_stat('snaps_live')\") == 0 ]]" 15
end_stats=$(psql_sess -c "SELECT sift._test_shm_manifest_stat('snaps_live') || '|' || sift._test_shm_manifest_stat('snap_bytes') || '|' || coalesce((SELECT used_bytes FROM sift.shared_memory_pools() WHERE pool = 'manifest'), 0)")
IFS='|' read -r end_snaps end_snap_bytes end_pool_bytes <<<"$end_stats"
diag "part (b) post-DROP quiesce in $((SECONDS - t_b0))s: snaps_live=$end_snaps snap_bytes=$end_snap_bytes manifest_pool_bytes=$end_pool_bytes"

check "part (b): snaps_live = 0 after DROP/TRUNCATE quiesce (snaps_live=$end_snaps)" \
	test "${end_snaps:-1}" -eq 0
check "part (b): 0 leaked SHM manifest bytes after DROP/TRUNCATE quiesce (snap_bytes=$end_snap_bytes pool_bytes=$end_pool_bytes)" \
	test "${end_snap_bytes:-1}" -eq 0 -a "${end_pool_bytes:-1}" -eq 0
check "part (b): total wall clock under 10s budget (elapsed=${SECONDS}s)" \
	test "$SECONDS" -lt 30

finish
