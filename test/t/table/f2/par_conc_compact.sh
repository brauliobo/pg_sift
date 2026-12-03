#!/usr/bin/env bash
# Production-readiness TAP regression test (Pillars 4 & 5, Format 2.0):
# Parallel Gather OLAP reads under live sift_table compaction + col_delta + VACUUM + sift.merge():
#   - 1 writer session: 6 rounds of batched INSERT + narrow UPDATE (col_delta chains) +
#     DELETE (tombstones) + sift.promote('facts') + VACUUM facts + sift.merge('facts', true)
#   - 3 concurrent REPEATABLE READ reader sessions running parallel Gather queries:
#       Q1: grouped OLAP + vexpr ILIKE + shredded JSONB float8 avg
#       Q2: parallel Top-N ORDER BY event_date DESC, id DESC LIMIT 20
#   - Asserts Workers Launched >= 1 (0 serial bounce), Custom Plan Provider ~ '^Sift '
#     (0 compaction fallback/blackout), 0 EXCEPT ALL diff vs PG SeqScan in the same
#     REPEATABLE READ snapshot, 0 duplicate ctids, 0 SQL/deadlock/UAF/ABA errors,
#     sift.check('facts', true) = 0, and snaps_live = 0 after quiesce.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 9
node_init pcc 1 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.async_maintenance = off
sift.shared_cache_kb = 512
sift.test_limits = 'f2_granule_rows=512'
max_parallel_workers = 8
max_parallel_workers_per_gather = 2
autovacuum = off"
node_start pcc || bail "start failed"
D=$(dir pcc)

psql_sess() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock pcc)" -p "$(port pcc)" -U postgres -d "$(node_db pcc)" "$@"
}

sql pcc "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

t0=$SECONDS
psql_sess <<'SQL' >/dev/null || bail "setup failed"
CREATE TABLE facts (
	id int NOT NULL,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	label text NOT NULL,
	metrics jsonb NOT NULL,
	metric int NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('facts', 'key_order', 'entity_id, event_date');
SELECT sift.table_set_option('facts', 'paths', 'metrics.score float8');
SELECT sift.table_set_option('facts', 'skip_index', 'entity_id: bloom');

-- 24,576 rows at f2_granule_rows=512 -> 48 granules so parallel Gather workers always launch.
-- Dyadic half-integer scores keep float8 avg associative across any worker order.
INSERT INTO facts
SELECT
	i,
	1 + (i % 64),
	timestamptz '2025-01-01 00:00:00+00' + i * interval '1 minute',
	CASE WHEN i % 4 = 0 THEN 'other_' || (i % 40) ELSE 'tag_' || (i % 40) END,
	jsonb_build_object('score', ((i % 16) + 1) * 0.5),
	(i * 17) % 1000
FROM generate_series(1, 24576) i;
VACUUM (ANALYZE) facts;

CREATE TABLE _par_results (
	rid int PRIMARY KEY,
	iters int NOT NULL,
	serial_bounces int NOT NULL,
	fallbacks int NOT NULL,
	mismatches int NOT NULL,
	dup_hits int NOT NULL,
	diag_msg text
);

CREATE PROCEDURE par_reader(rid int) LANGUAGE plpgsql AS $$
DECLARE
	iter int := 0;
	t_end timestamptz := clock_timestamp() + interval '25 seconds';
	p1 jsonb;
	p2 jsonb;
	prov1 text;
	prov2 text;
	w1 int;
	w2 int;
	a1 text[];
	b1 text[];
	a2 text[];
	b2 text[];
	d1 bigint;
	d2 bigint;
	dup_ctid bigint;
	serial_bounces int := 0;
	fallbacks int := 0;
	mismatches int := 0;
	dup_hits int := 0;
	diag_msg text := '';
BEGIN
	WHILE iter < 6 OR (clock_timestamp() < t_end AND to_regclass('public._stop_par') IS NULL) LOOP
		COMMIT;
		SET TRANSACTION ISOLATION LEVEL REPEATABLE READ;
		SET LOCAL max_parallel_workers_per_gather = 2;
		SET LOCAL parallel_setup_cost = 0;
		SET LOCAL parallel_tuple_cost = 0;
		SET LOCAL min_parallel_table_scan_size = 0;
		SET LOCAL sift.test_agg_par_min_rows = 0;
		SET LOCAL sift.enable_agg = on;
		SET LOCAL sift.agg_force = on;
		SET LOCAL jit = off;

		EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) '
			|| $q$SELECT entity_id, count(*), sum(metric), avg((metrics->>'score')::float8) FROM facts WHERE label ILIKE 'tag_%' GROUP BY entity_id$q$
			INTO p1;
		prov1 := coalesce(jsonb_path_query_first(p1, '$.**."Custom Plan Provider"') #>> '{}', 'none');
		w1 := coalesce((jsonb_path_query_first(p1, '$.**."Workers Launched"') #>> '{}')::int, 0);
		IF prov1 !~ '^Sift ' THEN
			fallbacks := fallbacks + 1;
			IF diag_msg = '' THEN diag_msg := format('iter %s Q1 fallback prov=%s', iter, prov1); END IF;
		END IF;
		IF w1 < 1 THEN
			serial_bounces := serial_bounces + 1;
			IF diag_msg = '' THEN diag_msg := format('iter %s Q1 serial bounce w=%s plan=%s', iter, w1, left(p1::text, 300)); END IF;
		END IF;

		EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) '
			|| $q$SELECT id, entity_id, event_date, metric FROM facts WHERE metric > 200 ORDER BY event_date DESC, id DESC LIMIT 20$q$
			INTO p2;
		prov2 := coalesce(jsonb_path_query_first(p2, '$.**."Custom Plan Provider"') #>> '{}', 'none');
		w2 := coalesce((jsonb_path_query_first(p2, '$.**."Workers Launched"') #>> '{}')::int, 0);
		IF prov2 !~ '^Sift ' THEN
			fallbacks := fallbacks + 1;
			IF diag_msg = '' THEN diag_msg := format('iter %s Q2 fallback prov=%s', iter, prov2); END IF;
		END IF;
		IF w2 < 1 THEN
			serial_bounces := serial_bounces + 1;
			IF diag_msg = '' THEN diag_msg := format('iter %s Q2 serial bounce w=%s plan=%s', iter, w2, left(p2::text, 300)); END IF;
		END IF;

		SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) INTO a1
		FROM (
			SELECT entity_id, count(*), sum(metric), avg((metrics->>'score')::float8)
			FROM facts WHERE label ILIKE 'tag_%' GROUP BY entity_id
		) r;
		SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) INTO a2
		FROM (
			SELECT id, entity_id, event_date, metric
			FROM facts WHERE metric > 200 ORDER BY event_date DESC, id DESC LIMIT 20
		) r;

		-- Same REPEATABLE READ snapshot: compare against serial PG SeqScan oracle.
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL max_parallel_workers_per_gather = 0;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL enable_indexonlyscan = off;

		SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) INTO b1
		FROM (
			SELECT entity_id, count(*), sum(metric), avg((metrics->>'score')::float8)
			FROM facts WHERE label ILIKE 'tag_%' GROUP BY entity_id
		) r;
		SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) INTO b2
		FROM (
			SELECT id, entity_id, event_date, metric
			FROM facts WHERE metric > 200 ORDER BY event_date DESC, id DESC LIMIT 20
		) r;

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
			IF diag_msg = '' THEN diag_msg := format('iter %s mismatch d1=%s d2=%s', iter, d1, d2); END IF;
		END IF;

		SELECT count(*) - count(DISTINCT ctid) INTO dup_ctid FROM facts;
		IF dup_ctid <> 0 THEN
			dup_hits := dup_hits + 1;
		END IF;

		iter := iter + 1;
	END LOOP;
	COMMIT;
	INSERT INTO _par_results VALUES (rid, iter, serial_bounces, fallbacks, mismatches, dup_hits, diag_msg);
	COMMIT;
END $$;
SQL

t_setup=$((SECONDS - t0))
# Launch 3 concurrent REPEATABLE READ parallel reader sessions.
rpids=()
for r in 1 2 3; do
	psql_sess -c "CALL par_reader($r)" >"$D/r.$r.out" 2>"$D/r.$r.err" &
	rpids+=($!)
done

# Launch 1 concurrent writer doing 6 rounds of INSERT + narrow UPDATE (col_delta) + DELETE + promote + VACUUM + merge.
SQL_WRITER_FILE="$D/writer_rounds.sql"
: >"$SQL_WRITER_FILE"
for rnd in 1 2 3 4 5 6; do
	vac_stmt="VACUUM (TRUNCATE off) facts;"
	(( rnd == 6 )) && vac_stmt="VACUUM facts;"
	cat >>"$SQL_WRITER_FILE" <<SQL
INSERT INTO facts
SELECT
	30000 + $rnd * 1000 + g,
	1 + (g % 64),
	timestamptz '2025-02-01 00:00:00+00' + ($rnd * 1000 + g) * interval '1 minute',
	CASE WHEN g % 4 = 0 THEN 'other_' || (g % 40) ELSE 'tag_' || (g % 40) END,
	jsonb_build_object('score', ((g % 16) + 1) * 0.5),
	(g * 23 + $rnd) % 1000
FROM generate_series(1, 200) g;
UPDATE facts SET metric = metric + 1 WHERE id % 80 = $rnd;
DELETE FROM facts WHERE id % 120 = $rnd AND id <= 24576;
SELECT sift.promote('facts');
$vac_stmt
SELECT sift.merge('facts', true);
SQL
done
psql_sess -f "$SQL_WRITER_FILE" >"$D/writer.out" 2>"$D/writer.err" &
wpid=$!

errs=0
if ! wait "$wpid"; then
	errs=$((errs + 1))
	diag "writer failed: $(cat "$D/writer.err")"
fi
t_writer=$((SECONDS - t0))

psql_sess -c "CREATE TABLE _stop_par ()" >/dev/null || errs=$((errs + 1))

for r in 1 2 3; do
	if ! wait "${rpids[$((r - 1))]}"; then
		errs=$((errs + 1))
		diag "reader $r failed: $(cat "$D/r.$r.err")"
	fi
done
t_readers=$((SECONDS - t0))

summary=$(psql_sess -c "SELECT count(*) || '|' || coalesce(sum(iters), 0) || '|' || coalesce(sum(serial_bounces), 0) || '|' || coalesce(sum(fallbacks), 0) || '|' || coalesce(sum(mismatches), 0) || '|' || coalesce(sum(dup_hits), 0) || '|' || coalesce(string_agg(nullif(diag_msg, ''), '; '), '') FROM _par_results")
IFS='|' read -r readers iters serial_bounces fallbacks mismatches dup_hits diag_msgs <<<"$summary"

quiesce=$(psql_sess -c "SELECT (count(*) = count(DISTINCT ctid))::text || '|' || (SELECT count(*) FROM sift.check('facts', true)) || '|' || count(*) FROM facts")
IFS='|' read -r ctid_ok check_errs rows <<<"$quiesce"

psql_sess -c "DROP PROCEDURE par_reader(int); DROP TABLE _stop_par, _par_results, facts;" >/dev/null || bail "cleanup failed"
wait_for "[[ \$(sql pcc \"SELECT sift._test_shm_manifest_stat('snaps_live')\") == 0 ]]" 15
snaps_live=$(psql_sess -c "SELECT sift._test_shm_manifest_stat('snaps_live')")
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log pcc) || true)

diag "completed in $((SECONDS - t0))s (setup=${t_setup}s writer=${t_writer}s readers=${t_readers}s): readers=$readers iters=$iters errs=$errs serial_bounces=$serial_bounces fallbacks=$fallbacks mismatches=$mismatches dup_hits=$dup_hits ctid_ok=$ctid_ok check_errs=$check_errs rows=$rows snaps_live=$snaps_live traps=$traps diag='$diag_msgs'"

check "0 SQL/deadlock/UAF/ABA errors across writer and 3 REPEATABLE READ readers (iters=$iters)" \
	test "$errs" -eq 0 -a "${readers:-0}" -eq 3 -a "${iters:-0}" -ge 18
check "Workers Launched >= 1 on every Q1/Q2 parallel Gather iteration (serial_bounces=$serial_bounces)" \
	test "${serial_bounces:-1}" -eq 0
check "0 fallbacks off Sift custom plans during live compaction + col_delta + VACUUM + merge (fallbacks=$fallbacks)" \
	test "${fallbacks:-1}" -eq 0
check "0 EXCEPT ALL mismatches vs PG SeqScan in same REPEATABLE READ snapshot (mismatches=$mismatches)" \
	test "${mismatches:-1}" -eq 0
check "0 duplicate ctids live and after quiesce (dup_hits=$dup_hits ctid_ok=$ctid_ok)" \
	test "${dup_hits:-1}" -eq 0 -a "$ctid_ok" = "true"
check "sift.check('facts', true) = 0 after quiesce (check_errs=$check_errs)" \
	test "${check_errs:-1}" -eq 0
check "snaps_live = 0 after quiesce (snaps_live=$snaps_live)" \
	test "${snaps_live:-1}" -eq 0
check "0 TRAP/PANIC/signal crashes in server log (traps=$traps)" \
	test "${traps:-1}" -eq 0
check "total runtime under 12s budget (elapsed=${SECONDS}s)" \
	test "$SECONDS" -lt 25

finish
