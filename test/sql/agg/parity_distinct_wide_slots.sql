\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET enable_seqscan = off;
SET sift.agg_force = on;

CREATE TABLE items (id int, k1 int, k2 int, v int);
INSERT INTO items
SELECT i, i % 250, i % 32, CASE WHEN i % 19 = 0 THEN NULL ELSE (i * 13) % 250 END
FROM generate_series(1, 6000) i;
CREATE INDEX items_ix ON items USING sift_col (id, k1, k2, v);
VACUUM (FREEZE, ANALYZE) items;

CREATE FUNCTION pg_temp.same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE want text; got text;
BEGIN
	SET LOCAL enable_seqscan = on;
	SET LOCAL sift.enable_agg = off;
	want := sift_helpers.sorted_rows(q);
	SET LOCAL enable_seqscan = off;
	SET LOCAL sift.enable_agg = on;
	got := sift_helpers.sorted_rows(q);
	RETURN got IS NOT DISTINCT FROM want;
END $$;

CREATE FUNCTION pg_temp.plan_of(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE doc jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO doc;
	RETURN doc;
END $$;

DO $$
DECLARE
	cols text;
	q_ungrouped text;
	q_grouped text;
	doc jsonb;
BEGIN
	SELECT string_agg(format('count(DISTINCT v) FILTER (WHERE k2 = %s) AS c%s', i, i), ', ')
	INTO cols
	FROM generate_series(0, 31) i;

	q_ungrouped := format('SELECT %s, sum(DISTINCT v) AS s, avg(DISTINCT v) AS a FROM items', cols);
	q_grouped := format('SELECT k1, %s, sum(DISTINCT v) AS s, avg(DISTINCT v) AS a FROM items GROUP BY k1', cols);

	-- ungrouped, in-memory
	SET LOCAL work_mem = '4MB';
	doc := pg_temp.plan_of(q_ungrouped);
	IF NOT pg_temp.same(q_ungrouped) THEN RAISE EXCEPTION 'ungrouped mismatch'; END IF;
	IF doc #>> '{0,Plan,Custom Plan Provider}' <> 'Sift Aggregate' THEN RAISE EXCEPTION 'ungrouped not pushed: %', doc; END IF;

	-- grouped, in-memory
	doc := pg_temp.plan_of(q_grouped);
	IF NOT pg_temp.same(q_grouped) THEN RAISE EXCEPTION 'grouped mismatch'; END IF;
	IF doc #>> '{0,Plan,Custom Plan Provider}' <> 'Sift Aggregate' THEN RAISE EXCEPTION 'grouped not pushed: %', doc; END IF;

	-- ungrouped, spilled
	SET LOCAL work_mem = '64kB';
	doc := pg_temp.plan_of(q_ungrouped);
	IF NOT pg_temp.same(q_ungrouped) THEN RAISE EXCEPTION 'ungrouped spilled mismatch'; END IF;
	IF doc #>> '{0,Plan,Custom Plan Provider}' <> 'Sift Aggregate' THEN RAISE EXCEPTION 'ungrouped spilled not pushed: %', doc; END IF;

	-- grouped, spilled
	doc := pg_temp.plan_of(q_grouped);
	IF NOT pg_temp.same(q_grouped) THEN RAISE EXCEPTION 'grouped spilled mismatch'; END IF;
	IF doc #>> '{0,Plan,Custom Plan Provider}' <> 'Sift Aggregate' THEN RAISE EXCEPTION 'grouped spilled not pushed: %', doc; END IF;
	IF coalesce((doc #>> '{0,Plan,Sift,I/O and Memory,Spill Count}')::bigint, 0) <= 0 THEN
		RAISE EXCEPTION 'grouped spilled did not spill: %', doc;
	END IF;

	-- 64 FILTERs + sum(DISTINCT v) + avg(DISTINCT v) crosses the 64-bit word boundary (slots 64, 65)
	SELECT string_agg(format('count(DISTINCT v) FILTER (WHERE (id %% 64) = %s) AS c%s', i, i), ', ')
	INTO cols
	FROM generate_series(0, 63) i;
	q_grouped := format('SELECT k1, %s, sum(DISTINCT v) AS s, avg(DISTINCT v) AS a FROM items GROUP BY k1', cols);
	doc := pg_temp.plan_of(q_grouped);
	IF NOT pg_temp.same(q_grouped) THEN RAISE EXCEPTION 'wide 66-slot spilled mismatch'; END IF;
	IF doc #>> '{0,Plan,Custom Plan Provider}' <> 'Sift Aggregate' THEN RAISE EXCEPTION 'wide 66-slot not pushed: %', doc; END IF;
END $$;

SELECT 'ok' AS parity_distinct_wide_slots;

DROP TABLE items;
DROP EXTENSION pg_sift_helpers, pg_sift;
