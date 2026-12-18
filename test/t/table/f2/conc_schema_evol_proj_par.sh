#!/usr/bin/env bash
# Production-readiness TAP regression gate (Pillars 5, 6 & 7, Format 2.0, <10s):
# Concurrent parallel readers under live sift_table schema evolution (ADD COLUMN,
# DROP COLUMN, metadata-only and rewriting ALTER COLUMN TYPE) + col_delta narrow
# UPDATEs + INSERT/DELETE + VACUUM / sift.maintain + sift_preagg (by_ent) and
# sift_proj (by_date).
#
# Verifies across every post-DDL phase and final quiesce:
#   - 0 crashes, deadlocks (40P01), stale-layout (XX000), or SQL errors in readers,
#     writer, and postgres.log
#   - Projections rebuild and re-engage cleanly once settled:
#       Q1 GROUP BY entity_id  -> Projection: by_ent with Base Parts Read = 0
#       Q2 ORDER BY event_date DESC LIMIT 20 -> Sift Projection Scan on by_date
#       Q3 ad-hoc GROUP BY dim_code -> Sift Aggregate with Workers Launched >= 1
#   - sift.check('facts', true) = 0
#   - Exact 0-row EXCEPT ALL parity vs PG SeqScan oracle across every phase.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 15
node_init csepp 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
max_parallel_workers = 8
max_parallel_workers_per_gather = 2
max_connections = 48"
node_start csepp || bail "start failed"
D=$(dir csepp)

node_psql csepp -c "CREATE EXTENSION pg_sift;" >/dev/null || bail "CREATE EXTENSION pg_sift failed"
HAS_F1=$(node_psql csepp -c "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_create_format1';")
if [[ $HAS_F1 == 1 ]]; then
	node_psql csepp -c "ALTER DATABASE postgres SET sift.test_create_format1 = off;" >/dev/null || bail "set format2 failed"
fi
HAS_LIMITS=$(node_psql csepp -c "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_limits';")
if [[ $HAS_LIMITS == 1 ]]; then
	node_psql csepp -c "ALTER DATABASE postgres SET sift.test_limits = 'f2_granule_rows=512';" >/dev/null || bail "set test_limits failed"
fi

t0=$SECONDS
node_psql csepp <<'SQL' >/dev/null || bail "schema setup failed"
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE FUNCTION _except_diff(a text[], b text[]) RETURNS bigint LANGUAGE sql AS $$
	SELECT (SELECT count(*) FROM (SELECT unnest(a) EXCEPT ALL SELECT unnest(b)) x)
	     + (SELECT count(*) FROM (SELECT unnest(b) EXCEPT ALL SELECT unnest(a)) y);
$$;

-- Neutral Format 2.0 sift_table: drop_tag sits in the middle so DROP COLUMN shifts layout;
-- dim_code starts as varchar(32) so ALTER COLUMN TYPE text exercises metadata-only type widening.
CREATE TABLE facts (
	id int NOT NULL,
	entity_id int NOT NULL,
	drop_tag text NOT NULL,
	event_date timestamptz NOT NULL,
	metric_i int NOT NULL,
	dim_code varchar(32) NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);

SELECT sift.table_set_option('facts', 'key_order', 'entity_id, id');
SELECT sift.table_set_option('facts', 'preagg', 'off');

INSERT INTO facts
SELECT
	i,
	1 + (i % 64),
	'd_' || (i % 16),
	timestamptz '2025-01-01 00:00:00+00' + i * interval '1 minute',
	(i * 17) % 1000,
	'dim_' || (i % 12)
FROM generate_series(1, 16384) i;

CREATE INDEX by_ent ON facts USING sift_preagg (entity_id) INCLUDE (metric_i) WITH (granularity = 'granule');
CREATE INDEX by_date ON facts USING sift_proj (event_date DESC);

VACUUM (FREEZE, ANALYZE) facts;
SELECT sift.maintain('facts');
SELECT sift.maintain('by_ent');
SELECT sift.maintain('by_date');

-- Phase verification helper: EXPLAIN (ANALYZE, VERBOSE) telemetry + EXCEPT ALL parity + sift.check
CREATE FUNCTION verify_phase(tag text, check_extra bool DEFAULT false)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	q1 text := 'SELECT entity_id, count(*) AS n, sum(metric_i) AS s FROM facts GROUP BY entity_id';
	q2 text := 'SELECT id, entity_id, event_date, metric_i, dim_code FROM facts ORDER BY event_date DESC LIMIT 20';
	q2_oracle text := $q$SELECT id, entity_id, event_date, metric_i, dim_code FROM facts ORDER BY event_date + interval '0 seconds' DESC LIMIT 20$q$;
	q3 text := 'SELECT dim_code, count(*) AS n, sum(metric_i) AS s, min(metric_i) AS lo, max(metric_i) AS hi FROM facts WHERE metric_i >= 100 GROUP BY dim_code';
	q4 text := 'SELECT entity_id, count(*) AS n, sum(extra_v) AS sv, min(extra_tag) AS mt FROM facts GROUP BY entity_id';
	p2 text := '';
	by_ent_ok bool := false;
	by_ent_base bigint := -1;
	by_ent_parts bigint := 0;
	by_date_scan bool := false;
	by_date_ok bool := false;
	by_date_base bigint := -1;
	by_date_parts bigint := 0;
	adhoc_sift bool := false;
	adhoc_workers int := 0;
	a1 text[]; b1 text[];
	a2 text[]; b2 text[];
	a3 text[]; b3 text[];
	a4 text[]; b4 text[];
	d1 bigint; d2 bigint; d3 bigint; d4 bigint := 0;
	chk bigint;
	line text;
BEGIN
	SET LOCAL max_parallel_workers_per_gather = 2;
	SET LOCAL parallel_setup_cost = 0;
	SET LOCAL parallel_tuple_cost = 0;
	SET LOCAL min_parallel_table_scan_size = 0;
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_col_scan = on;
	SET LOCAL jit = off;

	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q1 LOOP
		IF line ~ 'Derived Index: by_ent' THEN by_ent_ok := true; END IF;
		IF line ~ '[0-9]+ answered from stored aggregates' THEN
			by_ent_parts := substring(line from '([0-9]+) answered from stored aggregates')::bigint;
		END IF;
		IF line ~ 'Unmerged Delta Parts: ' THEN
			by_ent_base := substring(line from 'Unmerged Delta Parts: ([0-9]+)')::bigint;
		END IF;
	END LOOP;
	IF by_ent_ok AND by_ent_base < 0 THEN by_ent_base := 0; END IF;

	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q2 LOOP
		p2 := p2 || line || E'\n';
		IF line LIKE '%Sift Projection Scan%' THEN by_date_scan := true; END IF;
		IF line ~ 'Projection Parts Used: ' THEN
			by_date_parts := substring(line from 'Projection Parts Used: ([0-9]+)')::bigint;
		END IF;
		IF line ~ 'Base Parts Read: ' THEN
			by_date_base := substring(line from 'Base Parts Read: ([0-9]+)')::bigint;
		END IF;
	END LOOP;
	by_date_ok := by_date_scan AND (p2 ~ 'Derived Index: by_date|Projection: by_date');

	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q3 LOOP
		IF line LIKE '%Sift Aggregate%' THEN adhoc_sift := true; END IF;
		IF line ~ 'Workers Launched: ' THEN
			adhoc_workers := greatest(adhoc_workers, substring(line from 'Workers Launched: ([0-9]+)')::int);
		END IF;
	END LOOP;

	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q1 || ') r' INTO a1;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q2 || ') r' INTO a2;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q3 || ') r' INTO a3;
	IF check_extra THEN
		EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q4 || ') r' INTO a4;
	END IF;

	-- Same transaction snapshot: PG SeqScan oracle
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL max_parallel_workers_per_gather = 0;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;

	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q1 || ') r' INTO b1;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q2_oracle || ') r' INTO b2;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q3 || ') r' INTO b3;
	IF check_extra THEN
		EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q4 || ') r' INTO b4;
	END IF;

	d1 := _except_diff(a1, b1);
	d2 := _except_diff(a2, b2);
	d3 := _except_diff(a3, b3);
	IF check_extra THEN
		d4 := _except_diff(a4, b4);
	END IF;

	SELECT count(*) INTO chk FROM sift.check('facts', true);

	RETURN format('%s|%s|%s|%s|%s|%s|%s|%s|%s|%s|%s|%s|%s|%s',
		tag, by_ent_ok, by_ent_parts, by_ent_base,
		by_date_ok, by_date_parts, by_date_base,
		adhoc_sift, adhoc_workers,
		d1, d2, d3, d4, chk);
END $$;

CREATE TABLE _reader_stats (
	rid int PRIMARY KEY,
	iters int NOT NULL,
	parity_errs int NOT NULL,
	diag_msg text
);

CREATE PROCEDURE par_reader(rid int) LANGUAGE plpgsql AS $$
DECLARE
	iter int := 0;
	t_end timestamptz := clock_timestamp() + interval '20 seconds';
	parity_errs int := 0;
	diag_msg text := '';
	q1 text := 'SELECT entity_id, count(*) AS n, sum(metric_i) AS s FROM facts GROUP BY entity_id';
	q2 text := 'SELECT id, entity_id, event_date, metric_i, dim_code FROM facts ORDER BY event_date DESC LIMIT 20';
	q2_oracle text := $q$SELECT id, entity_id, event_date, metric_i, dim_code FROM facts ORDER BY event_date + interval '0 seconds' DESC LIMIT 20$q$;
	q3 text := 'SELECT dim_code, count(*) AS n, sum(metric_i) AS s, min(metric_i) AS lo, max(metric_i) AS hi FROM facts WHERE metric_i >= 100 GROUP BY dim_code';
	a1 text[]; b1 text[];
	a2 text[]; b2 text[];
	a3 text[]; b3 text[];
	d1 bigint; d2 bigint; d3 bigint;
BEGIN
	WHILE iter < 6 OR (clock_timestamp() < t_end AND to_regclass('public._stop_gate') IS NULL) LOOP
		COMMIT;
		SET TRANSACTION ISOLATION LEVEL REPEATABLE READ;
		SET LOCAL max_parallel_workers_per_gather = 2;
		SET LOCAL parallel_setup_cost = 0;
		SET LOCAL parallel_tuple_cost = 0;
		SET LOCAL min_parallel_table_scan_size = 0;
		SET LOCAL sift.enable_agg = on;
		SET LOCAL sift.enable_col_scan = on;
		SET LOCAL jit = off;

		EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q1 || ') r' INTO a1;
		EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q2 || ') r' INTO a2;
		EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q3 || ') r' INTO a3;

		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL max_parallel_workers_per_gather = 0;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL enable_indexonlyscan = off;

		EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q1 || ') r' INTO b1;
		EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q2_oracle || ') r' INTO b2;
		EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q3 || ') r' INTO b3;

		d1 := _except_diff(a1, b1);
		d2 := _except_diff(a2, b2);
		d3 := _except_diff(a3, b3);
		IF d1 <> 0 OR d2 <> 0 OR d3 <> 0 THEN
			parity_errs := parity_errs + 1;
			IF diag_msg = '' THEN
				diag_msg := format('iter=%s d1=%s d2=%s d3=%s', iter, d1, d2, d3);
			END IF;
		END IF;

		iter := iter + 1;
	END LOOP;
	COMMIT;
	INSERT INTO _reader_stats VALUES (rid, iter, parity_errs, diag_msg);
	COMMIT;
END $$;
SQL

# Settle facts once concurrent readers rotate past the writer's committed XID:
# read committed cutoff xid in its own tx first so this session does not pin xmin.
settle_facts() {
	local cutoff
	cutoff=$(node_psql csepp -c "SELECT pg_snapshot_xmax(pg_current_snapshot())::text;")
	node_psql csepp <<SQL >/dev/null
DO \$\$
DECLARE
	deadline timestamptz := clock_timestamp() + interval '1 second';
BEGIN
	WHILE clock_timestamp() < deadline LOOP
		EXIT WHEN NOT EXISTS (
			SELECT 1 FROM pg_stat_activity
			WHERE pid <> pg_backend_pid()
			  AND backend_xmin IS NOT NULL
			  AND age(backend_xmin) > age('$cutoff'::xid)
		);
		PERFORM pg_sleep(0.01);
	END LOOP;
END \$\$;
VACUUM (FREEZE, ANALYZE) facts;
SELECT sift.maintain('facts');
SELECT sift.maintain('by_ent');
SELECT sift.maintain('by_date');
SQL
}

check_phase() {
	local label=$1 check_extra=$2 res
	res=$(node_psql csepp -c "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT verify_phase('$label', $check_extra); COMMIT;" | tail -n 1)
	IFS='|' read -r tag ent_ok ent_parts ent_base date_ok date_parts date_base adhoc_ok adhoc_w d1 d2 d3 d4 chk <<<"$res"
	diag "phase=$tag (${SECONDS}s): by_ent=($ent_ok parts=$ent_parts base=$ent_base) by_date=($date_ok parts=$date_parts base=$date_base) adhoc=($adhoc_ok w=$adhoc_w) diff=($d1,$d2,$d3,$d4) check=$chk"
	check "$label: by_ent (Unmerged Delta Parts=0), by_date (Sift Projection Scan), adhoc Sift Aggregate (w>=1)" \
		test "$ent_ok" = "t" -a "${ent_parts:-0}" -gt 0 -a "${ent_base:-9}" = "0" \
		  -a "$date_ok" = "t" -a "${date_parts:-0}" -gt 0 -a "${date_base:-9}" = "0" \
		  -a "$adhoc_ok" = "t" -a "${adhoc_w:-0}" -ge 1
	check "$label: sift.check=0 and 0 EXCEPT ALL diff vs PG SeqScan (diff=$d1,$d2,$d3,$d4 check=$chk)" \
		test "${d1:-9}" = "0" -a "${d2:-9}" = "0" -a "${d3:-9}" = "0" -a "${d4:-9}" = "0" -a "${chk:-9}" = "0"
}

# Baseline check before launching concurrent readers
check_phase "baseline" "false"

# Launch 2 concurrent parallel readers running continuously across all DDL/DML phases
rpids=()
for rid in 1 2; do
	node_psql csepp -c "CALL par_reader($rid);" >"$D/r${rid}.out" 2>"$D/r${rid}.err" &
	rpids+=($!)
done

# Phase 1: col_delta narrow UPDATEs + INSERT/DELETE + metadata-only ADD COLUMN + settle
node_before_p1=$(node_psql csepp -c "SELECT relfilenode FROM pg_class WHERE oid = 'facts'::regclass;")
node_psql csepp <<'SQL' >/dev/null 2>"$D/w_p1.err" || bail "Phase 1 DDL/DML failed: $(cat "$D/w_p1.err")"
UPDATE facts SET metric_i = metric_i + 11 WHERE id % 10 = 1;
UPDATE facts SET dim_code = CASE WHEN id % 20 = 0 THEN 'dim_hot' ELSE 'dim_upd' END WHERE id <= 2000 AND id % 5 = 0;
INSERT INTO facts
SELECT 20000 + g, 1 + (g % 64), 'd_p1',
       timestamptz '2025-02-01 00:00:00+00' + g * interval '1 minute',
       (g * 19) % 1000, 'dim_' || (g % 12)
FROM generate_series(1, 300) g;
DELETE FROM facts WHERE id BETWEEN 500 AND 700;
ALTER TABLE facts ADD COLUMN extra_v int DEFAULT 42;
ALTER TABLE facts ADD COLUMN extra_tag text DEFAULT 'init_tag';
UPDATE facts SET extra_v = extra_v + 5, metric_i = metric_i + 3 WHERE id BETWEEN 1 AND 600;
INSERT INTO facts (id, entity_id, drop_tag, event_date, metric_i, dim_code, extra_v, extra_tag)
SELECT 21000 + g, 1 + (g % 64), 'd_p1b',
       timestamptz '2025-02-02 00:00:00+00' + g * interval '1 minute',
       (g * 23) % 1000, 'dim_' || (g % 12), 100 + g, 'new_' || g
FROM generate_series(1, 200) g;
SQL
node_after_p1=$(node_psql csepp -c "SELECT relfilenode FROM pg_class WHERE oid = 'facts'::regclass;")
settle_facts
check "Phase 1: ADD COLUMN was metadata-only (relfilenode $node_before_p1 -> $node_after_p1)" \
	test "$node_before_p1" = "$node_after_p1"
check_phase "post_add_col" "true"

# Phase 2: col_delta narrow UPDATE + metadata-only DROP COLUMN (middle of layout) + DML + settle
node_before_p2=$(node_psql csepp -c "SELECT relfilenode FROM pg_class WHERE oid = 'facts'::regclass;")
node_psql csepp <<'SQL' >/dev/null 2>"$D/w_p2.err" || bail "Phase 2 DDL/DML failed: $(cat "$D/w_p2.err")"
UPDATE facts SET metric_i = metric_i + 7 WHERE id % 13 = 2;
ALTER TABLE facts DROP COLUMN drop_tag;
INSERT INTO facts (id, entity_id, event_date, metric_i, dim_code, extra_v, extra_tag)
SELECT 22000 + g, 1 + (g % 64),
       timestamptz '2025-02-03 00:00:00+00' + g * interval '1 minute',
       (g * 29) % 1000, 'dim_' || (g % 12), 200 + g, 'p2_' || g
FROM generate_series(1, 250) g;
DELETE FROM facts WHERE id BETWEEN 1200 AND 1400;
UPDATE facts SET extra_v = extra_v + 1 WHERE id % 17 = 0;
SQL
node_after_p2=$(node_psql csepp -c "SELECT relfilenode FROM pg_class WHERE oid = 'facts'::regclass;")
settle_facts
check "Phase 2: DROP COLUMN was metadata-only (relfilenode $node_before_p2 -> $node_after_p2)" \
	test "$node_before_p2" = "$node_after_p2"
check_phase "post_drop_col" "true"

# Phase 3: col_delta narrow UPDATE + metadata-only ALTER COLUMN TYPE (varchar -> text)
#          + rewriting ALTER COLUMN TYPE (int -> bigint) + 64-bit DML + settle
node_before_p3a=$(node_psql csepp -c "SELECT relfilenode FROM pg_class WHERE oid = 'facts'::regclass;")
node_psql csepp <<'SQL' >/dev/null 2>"$D/w_p3.err" || bail "Phase 3a DDL/DML failed: $(cat "$D/w_p3.err")"
UPDATE facts SET metric_i = metric_i + 9 WHERE id % 11 = 3;
ALTER TABLE facts ALTER COLUMN dim_code TYPE text;
SQL
node_after_p3a=$(node_psql csepp -c "SELECT relfilenode FROM pg_class WHERE oid = 'facts'::regclass;")
node_psql csepp <<'SQL' >/dev/null 2>>"$D/w_p3.err" || bail "Phase 3b DDL/DML failed: $(cat "$D/w_p3.err")"
ALTER TABLE facts ALTER COLUMN extra_v TYPE bigint;
UPDATE facts SET extra_v = extra_v + 5000000000::bigint WHERE id % 19 = 0;
INSERT INTO facts (id, entity_id, event_date, metric_i, dim_code, extra_v, extra_tag)
SELECT 23000 + g, 1 + (g % 64),
       timestamptz '2025-02-04 00:00:00+00' + g * interval '1 minute',
       (g * 31) % 1000, 'dim_' || (g % 12), 5000000000::bigint + g, 'p3_' || g
FROM generate_series(1, 250) g;
DELETE FROM facts WHERE id BETWEEN 2000 AND 2200;
SQL
settle_facts
check "Phase 3: varchar->text ALTER COLUMN TYPE was metadata-only (relfilenode $node_before_p3a -> $node_after_p3a)" \
	test "$node_before_p3a" = "$node_after_p3a"
check_phase "post_alter_type" "true"

# Stop concurrent readers and verify clean completion
node_psql csepp -c "CREATE TABLE _stop_gate (x int);" >/dev/null || bail "stop signal failed"
rerrs=0
for rid in 1 2; do
	if ! wait "${rpids[$((rid - 1))]}"; then
		rerrs=$((rerrs + 1))
		diag "reader $rid failed: $(cat "$D/r${rid}.err")"
	fi
done

rsum=$(node_psql csepp -c "SELECT count(*) || '|' || coalesce(sum(iters), 0) || '|' || coalesce(sum(parity_errs), 0) || '|' || coalesce(string_agg(nullif(diag_msg, ''), '; '), '') FROM _reader_stats;")
IFS='|' read -r r_done r_iters r_perrs r_diag <<<"$rsum"
diag "readers (${SECONDS}s): done=$r_done iters=$r_iters rerrs=$rerrs parity_errs=$r_perrs diag='$r_diag'"

check "concurrent parallel readers completed with 0 errors and 0 parity mismatches ($rsum)" \
	test "$rerrs" -eq 0 -a "${r_done:-0}" -eq 2 -a "${r_iters:-0}" -ge 12 -a "${r_perrs:-9}" -eq 0

# Final quiesced settle + full telemetry & parity check
node_psql csepp -c "VACUUM (FREEZE, ANALYZE) facts;" -c "SELECT sift.maintain('facts');" -c "SELECT sift.maintain('by_ent');" -c "SELECT sift.maintain('by_date');" >/dev/null || bail "final settle failed"
check_phase "final_settled" "true"

# Scan server log and all client stderr for any error/deadlock/stale-layout/crash
log_bad=$(grep -cE 'ERROR:|FATAL:|PANIC:|TRAP:|XX000|XX002|40P01|deadlock|terminated by signal' <(node_log csepp) || true)
client_bad=$(cat "$D/r1.err" "$D/r2.err" "$D/w_p1.err" "$D/w_p2.err" "$D/w_p3.err" 2>/dev/null | grep -cE 'ERROR:|FATAL:|PANIC:|XX000|XX002|40P01|deadlock' || true)
if (( log_bad > 0 )); then
	diag "log errors: $(grep -E 'ERROR:|FATAL:|PANIC:|TRAP:|XX000|XX002|40P01|deadlock|terminated by signal' <(node_log csepp) | head -n 10)"
fi
check "0 errors, deadlocks, stale-layout XX000, or crashes in server log and clients (log=$log_bad clients=$client_bad)" \
	test "$log_bad" -eq 0 -a "$client_bad" -eq 0

elapsed=$((SECONDS - t0))
diag "total elapsed: ${elapsed}s (script wall=${SECONDS}s)"
finish
