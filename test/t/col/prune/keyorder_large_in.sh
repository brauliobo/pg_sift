#!/usr/bin/env bash
# tap: pooled
. "${SIFT_REPO:?}/test/t/lib/common.bash"
done_testing
[[ -n ${SIFT_TESTING:-} ]] || { skip 1 "needs the Format 2 scan counters"; finish; }
node_init events 0 "sift.test_create_format1 = off"
node_start events || bail "start failed"

out=$(sql events 2>&1 <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.agg_force = on;
SET client_min_messages = notice;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '256MB';
CREATE TABLE events (id int, entity_id bigint, event_date date, cat int, metric int);
CREATE INDEX events_idx ON events USING sift_col (id, entity_id, event_date, cat, metric) WITH (key_order = 'entity_id, event_date');
DO $$
BEGIN
	FOR b IN 0..19 LOOP
		INSERT INTO events
		SELECT b * 16000 + e * 16 + d, b * 10000 + 2 * e - 100000, date '2025-01-01' + d, d % 3, e % 37
		FROM generate_series(0,999) e CROSS JOIN generate_series(0,15) d;
		PERFORM sift.col_promote('events_idx');
	END LOOP;
END $$;
INSERT INTO events VALUES (-1, NULL, '2025-01-01', 1, 3), (-2, NULL, '2025-01-03', 2, 5);
VACUUM (ANALYZE) events;
SELECT sift._test_f2_check_keys('events_idx') ~ '^parts=([2-9]|[1-9][0-9]+) granules=' AS multipart \gset
\echo multipart :multipart
CREATE TEMP TABLE predicates (n int, vals bigint[]);
INSERT INTO predicates
SELECT n, ARRAY[NULL, '-9223372036854775808', 90000, -100000, 99999, '9223372036854775807']::bigint[] ||
	ARRAY(SELECT -100000 + 2 * i FROM generate_series(n - 7, 0, -1) i)
FROM (VALUES (75), (500)) s(n);
INSERT INTO predicates SELECT 100001, vals || ARRAY(SELECT i::bigint FROM generate_series(100000,199500) i) FROM predicates WHERE n = 500;

CREATE FUNCTION pg_temp.measure(q text, native_q text, label text, kind text, full_blocks bigint)
RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	data jsonb; node jsonb; a record; b record; stats bigint[]; parts bigint; scanned bigint; checked bigint; blocks bigint;
BEGIN
	PERFORM set_config('sift.enable_agg', CASE WHEN kind = 'Seq Scan' THEN 'off' ELSE 'on' END, true);
	EXECUTE q INTO a;
	PERFORM sift._test_f2_scan_counters(true);
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, FORMAT JSON) ' || q INTO data;
	stats := sift._test_f2_scan_counters(false);
	parts := (sift._test_f2_prune_counters(false))[1];
	node := data->0->'Plan';
	IF kind = 'Seq Scan' THEN node := node->'Plans'->0; END IF;
	scanned := coalesce((node#>>'{Sift,Granules,Scanned}')::bigint, stats[4]);
	checked := scanned + coalesce((node#>>'{Sift,Granules,Pruned By Zone Map}')::bigint, stats[3]);
	blocks := (node->>'Shared Hit Blocks')::bigint + (node->>'Shared Read Blocks')::bigint;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE native_q INTO b;
	RAISE NOTICE '%|%|%|%|%|%', label, parts, scanned, checked, blocks, data->0->>'Execution Time';
	IF a::text IS DISTINCT FROM b::text OR coalesce(node->>'Custom Plan Provider', node->>'Node Type') IS DISTINCT FROM kind THEN
		RAISE EXCEPTION '%: plan or results differ (% versus %)', label, a, b;
	END IF;
	IF kind = 'Sift Scope Scan' AND (node->>'Scope Source' IS DISTINCT FROM 'Member scan' OR node ? 'Scope Granules Total'
		OR (node->>'Scope Members')::int <= 16) THEN
		RAISE EXCEPTION '%: expected a member scan without a scope router', label;
	END IF;
	IF (full_blocks IS NOT NULL AND (scanned > 5 OR checked > 6 OR blocks * 5 >= full_blocks * 2 OR (label LIKE 'asc %' AND parts > 3)))
		OR (kind = 'Sift Scope Scan' AND checked > 6) THEN
		RAISE WARNING '%: pruning budget exceeded', label;
	END IF;
	RETURN blocks;
END $$;

DO $$
DECLARE
	q text; full_blocks bigint; direction text; date_filter text; data record;
BEGIN
	FOREACH direction IN ARRAY ARRAY['asc', 'desc'] LOOP
		IF direction = 'desc' THEN
			DROP INDEX events_idx;
			CREATE INDEX events_idx ON events USING sift_col (id, entity_id, event_date, cat, metric)
				WITH (key_order = 'entity_id DESC NULLS FIRST, event_date DESC');
		END IF;
		q := 'SELECT count(*), sum(metric) FROM events WHERE (cat + 0) = 2';
		full_blocks := pg_temp.measure(q, q, direction || ' full', 'Sift Aggregate', NULL);
		FOR data IN SELECT * FROM predicates ORDER BY n LOOP
			FOREACH date_filter IN ARRAY ARRAY['', ' AND event_date >= DATE ''2025-01-03'' AND event_date < DATE ''2025-01-04''',
				format(' AND event_date = ANY (%L::date[])',
					ARRAY[date '2025-01-03'] || ARRAY(SELECT date '2026-01-01' + i FROM generate_series(1, 24) i))] LOOP
				q := format('SELECT count(*), sum(metric) FROM events WHERE entity_id %s%s',
					CASE WHEN data.n = 75 THEN 'IN (' || (SELECT string_agg(quote_nullable(v), ',') FROM unnest(data.vals) v) || ')'
					     ELSE format('= ANY (%L::bigint[])', data.vals) END, date_filter);
				PERFORM pg_temp.measure(q, q, concat_ws(' ', direction, data.n, CASE WHEN date_filter LIKE '%ANY%' THEN 'date list' WHEN date_filter <> '' THEN 'date' END),
					'Sift Aggregate', full_blocks);
			END LOOP;
		END LOOP;
	END LOOP;
END $$;

DO $$
DECLARE
	q text; vals bigint[];
BEGIN
	SELECT array_agg(entity_id) INTO vals
	FROM (SELECT entity_id, row_number() OVER (ORDER BY entity_id DESC NULLS FIRST, event_date DESC) AS r FROM events) s
	WHERE r % 16384 = 8192;
	q := format('SELECT count(*), sum(metric) FROM events WHERE entity_id = ANY (%L::bigint[]) AND event_date = DATE ''2025-01-01''', vals);
	PERFORM pg_temp.measure(q, q, 'desc disjoint', 'Sift Aggregate', NULL);
END $$;

CREATE TABLE events_table (LIKE events) USING sift_table;
SELECT sift.table_set_option('events_table', 'key_order', 'entity_id DESC NULLS FIRST, event_date DESC') \gset
INSERT INTO events_table SELECT * FROM events;
VACUUM (FULL, ANALYZE) events_table;
DO $$
DECLARE
	q text; full_blocks bigint; vals bigint[]; kind text;
BEGIN
	SELECT p.vals INTO vals FROM predicates p WHERE n = 500;
	FOREACH kind IN ARRAY ARRAY['Sift Aggregate', 'Seq Scan'] LOOP
		q := 'SELECT count(*), sum(metric) FROM events_table WHERE (cat + 0) = 2';
		full_blocks := pg_temp.measure(q, replace(q, 'events_table', 'events'), 'table ' || kind || ' full', kind, NULL);
		q := format('SELECT count(*), sum(metric) FROM events_table WHERE entity_id = ANY (%L::bigint[]) AND event_date = DATE ''2025-01-03''', vals);
		PERFORM pg_temp.measure(q, replace(q, 'events_table', 'events'), 'table ' || kind || ' 500 date', kind, full_blocks);
	END LOOP;
END $$;

CREATE TABLE pairs (entity_id bigint NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id));
INSERT INTO pairs SELECT DISTINCT entity_id, 1 FROM events WHERE entity_id IS NOT NULL;
DROP INDEX events_idx;
CREATE INDEX events_idx ON events USING sift_col (id, entity_id, event_date, cat, metric)
	WITH (key_order = 'entity_id, event_date', scope = 'group_id: entity_id -> pairs(entity_id, group_id)');
DELETE FROM pairs WHERE entity_id <> ALL ((SELECT array_remove(vals, NULL) FROM predicates WHERE n = 75)::bigint[]);
ANALYZE pairs;
SET sift.agg_force = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SET plan_cache_mode = force_generic_plan;
SET sift.enable_agg = on;
PREPARE scoped(int) AS
	SELECT count(*), sum(metric) FROM events JOIN pairs USING (entity_id) WHERE group_id = $1 AND id > 0 AND cat = 2;
DO $$ BEGIN PERFORM pg_temp.measure('EXECUTE scoped(1)',
	'SELECT count(*), sum(metric) FROM events JOIN pairs USING (entity_id) WHERE group_id = 1 AND id > 0 AND cat = 2',
	'member scan', 'Sift Scope Scan', NULL); END $$;
SQL
) || bail "fixture or query failed: $out"
diag "$out"
check "the ASC index has multiple Format 2 parts" test "$(grep '^multipart ' <<<"$out")" = "multipart t"
check "one part keeps more than sixteen disjoint granules" awk -F'|' '/^NOTICE:  desc disjoint/ { ok = $2 == 1 && $3 >= 17 && $4 <= 22 } END { exit !ok }' <<<"$out"
check "all large IN queries meet the granule and buffer budgets" test "$(grep -c 'pruning budget exceeded' <<<"$out")" -eq 0
finish
