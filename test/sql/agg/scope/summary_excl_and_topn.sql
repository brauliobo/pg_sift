\set ON_ERROR_STOP on
\pset format unaligned
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '1MB';
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE grp (item_id int NOT NULL, grp_id int NOT NULL, deleted_at timestamp);
INSERT INTO grp SELECT i, 1, NULL FROM generate_series(1, 24000) i;
CREATE UNIQUE INDEX grp_live ON grp (grp_id, item_id) WHERE deleted_at IS NULL;
INSERT INTO grp SELECT item_id, 2, NULL FROM grp;
CREATE INDEX grp_journal ON grp USING sift_col (item_id, grp_id) WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;

CREATE TABLE fact (item_id int NOT NULL, ts timestamp, deleted_at timestamp, flag_at timestamp);
INSERT INTO fact
SELECT 1 + i % 120, TIMESTAMP '2025-01-01' + ((i - 1) / 10000) * interval '1 month' + i % 10000 * interval '1 second',
       CASE WHEN i BETWEEN 1 AND 597 OR i > 59997 THEN TIMESTAMP '2025-01-01' END,
       CASE WHEN i <= 24000 THEN TIMESTAMP '2025-01-01' END
-- Nine parts leave room for all-null parts and for the dense column to cross the overlay cap.
FROM generate_series(1, 60000) i;
CREATE INDEX fact_ts ON fact (ts DESC);
CREATE INDEX fact_scope ON fact USING sift_col (item_id, ts, deleted_at, flag_at) WITH
	(key_order = 'off', scope = 'grp_id: item_id -> grp(item_id, grp_id)');
ANALYZE grp;
ANALYZE fact;
DELETE FROM grp WHERE grp_id = 2 AND item_id = 1;
INSERT INTO grp VALUES (24001, 2, NULL);

CREATE FUNCTION pg_temp.plan_of(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE result jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO result;
	RETURN result->0->'Plan';
END $$;

CREATE FUNCTION pg_temp.buffers(plan jsonb) RETURNS int LANGUAGE sql AS $$
	SELECT (plan->>'Shared Hit Blocks')::int + (plan->>'Shared Read Blocks')::int
$$;

CREATE FUNCTION pg_temp.same(q text, btree boolean DEFAULT false) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE actual jsonb; expected jsonb; indexscan text := current_setting('enable_indexscan');
	indexonlyscan text := current_setting('enable_indexonlyscan');
BEGIN
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO actual;
	SET LOCAL sift.enable_agg = off;
	IF btree THEN
		SET LOCAL enable_indexscan = on;
		SET LOCAL enable_indexonlyscan = on;
	END IF;
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO expected;
	SET LOCAL sift.enable_agg = on;
	PERFORM set_config('enable_indexscan', indexscan, true);
	PERFORM set_config('enable_indexonlyscan', indexonlyscan, true);
	RETURN actual IS NOT DISTINCT FROM expected;
END $$;

\set join_sql ' FROM fact f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 AND g.deleted_at IS NULL'
\set count_sql 'SELECT count(*)' :join_sql
\set excl_sql :count_sql ' AND f.deleted_at IS NULL'
\set top_sql 'SELECT f.ts' :join_sql ' AND f.deleted_at IS NULL ORDER BY f.ts DESC LIMIT 10'
\set month_sql 'SELECT date_trunc(''month'', f.ts), count(*)' :join_sql ' AND f.deleted_at IS NULL AND f.ts >= TIMESTAMP ''2025-03-01'' AND f.ts < TIMESTAMP ''2025-04-01'' GROUP BY 1'
\set cap_sql :count_sql ' AND f.flag_at IS NULL'

SELECT count(*) >= 8 AS many_parts FROM sift.parts('fact_scope');
SELECT pg_temp.plan_of(:'count_sql') AS plain \gset
SELECT pg_temp.plan_of(:'excl_sql') AS warm \gset
SELECT pg_temp.plan_of(:'excl_sql') AS excluded \gset
SELECT :'excluded'::jsonb->>'Custom Plan Provider' = 'Sift Scope Summary'
	AND :'excluded'::jsonb->>'Scope Source' = 'Stored summary'
	AND pg_temp.buffers(:'excluded') <= 2 * pg_temp.buffers(:'plain')
	AND pg_temp.same(:'excl_sql') AS exclusion_summary;

SELECT pg_temp.plan_of(:'month_sql') AS warm \gset
SELECT pg_temp.plan_of(:'month_sql') AS monthly \gset
SELECT :'monthly'::jsonb->>'Scope Source' = 'Stored summary'
	AND (:'monthly'::jsonb->>'Stored Summaries Read')::int >= 1
	AND pg_temp.buffers(:'monthly') <= 30
	AND pg_temp.same(:'month_sql') AS monthly_summary;

SELECT pg_temp.plan_of(:'top_sql') AS btree \gset
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SELECT pg_temp.plan_of(:'top_sql')->'Plans'->0 AS topn \gset
SELECT jsonb_path_exists(:'btree', '$.**."Index Name" ? (@ == "fact_ts")')
	AND :'topn'::jsonb->>'Scope Source' = 'Stored Top-N'
	AND pg_temp.buffers(:'topn') <= 30 AND pg_temp.same(:'top_sql', true) AS stored_topn;
RESET enable_indexscan;
RESET enable_indexonlyscan;

SELECT replace(:'excl_sql', 'grp_id = 1', 'grp_id = 2') AS edited_sql \gset
SELECT pg_temp.plan_of(:'edited_sql') AS edited_first \gset
SELECT pg_temp.plan_of(:'edited_sql') AS edited_second \gset
SELECT :'edited_first'::jsonb->>'Scope Source' = 'Stored summary'
	AND :'edited_second'::jsonb->>'Scope Source' = 'Stored summary'
	AND :'edited_second'::jsonb->>'Summary Coverage' = 'Corrected with changes'
	AND pg_temp.buffers(:'edited_second') * 2 < pg_temp.buffers(:'edited_first')
	AND pg_temp.same(:'edited_sql') AS edited_pairs_cached;

BEGIN;
DELETE FROM grp WHERE grp_id = 2 AND item_id = 2;
SELECT pg_temp.same(:'edited_sql') AS edited_pairs_repatched;
ROLLBACK;
SELECT pg_temp.same(:'edited_sql') AS edited_pairs_after_rollback;

SELECT pg_temp.plan_of(:'cap_sql') AS capped \gset
SELECT :'capped'::jsonb->>'Custom Plan Provider' = 'Sift Scope Summary'
	AND :'capped'::jsonb->>'Scope Source' = 'Join'
	AND :'capped'::jsonb->>'Scope Fallback' = 'the exclusion overlay exceeds its row limit'
	AND pg_temp.same(:'cap_sql') AS exclusion_cap;

REINDEX INDEX fact_scope;
\set unbound_sql 'SELECT g.grp_id, count(*) FROM fact f JOIN grp g ON g.item_id = f.item_id WHERE g.deleted_at IS NULL AND f.deleted_at IS NULL AND f.ts >= TIMESTAMP ''2025-01-01'' AND f.ts < TIMESTAMP ''2025-02-01'' GROUP BY g.grp_id ORDER BY g.grp_id'
SELECT pg_temp.plan_of(:'unbound_sql') AS unbound \gset
SELECT jsonb_path_exists(:'unbound', '$.**."Scope Source" ? (@ == "Stored summary")')
	AND pg_temp.same(:'unbound_sql') AS unbound_monthly_exclusion;

DROP TABLE fact, grp;
DROP EXTENSION pg_sift;
