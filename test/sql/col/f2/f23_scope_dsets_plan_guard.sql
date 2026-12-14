\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE SCHEMA f23_scope_dsets_plan_guard;
SET search_path = f23_scope_dsets_plan_guard, public;
SET sift.test_limits = 'f2_granule_rows=256';

CREATE TABLE dim_groups (
	entity_id bigint NOT NULL,
	group_id bigint NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

INSERT INTO dim_groups (entity_id, group_id)
SELECT e, 1 + ((e - 1) % 4)
FROM generate_series(1, 64) e;
INSERT INTO dim_groups (entity_id, group_id)
SELECT e, 1 + (e % 4)
FROM generate_series(1, 16) e
ON CONFLICT DO NOTHING;

CREATE TABLE facts (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	event_date date NOT NULL,
	score float8,
	deleted_at timestamp
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	g,
	1 + ((g - 1) % 64),
	DATE '2025-01-01' + ((g * 7) % 365),
	CASE WHEN g % 19 = 0 THEN NULL ELSE ((g % 50) * 0.2)::float8 END,
	CASE WHEN g % 41 = 0 THEN TIMESTAMP '2025-06-01 00:00:00' ELSE NULL END
FROM generate_series(1, 4096) g;

CREATE INDEX facts_entity_date_bt ON facts (entity_id, event_date);

VACUUM (FREEZE, ANALYZE) dim_groups, facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, score, deleted_at)
WITH (key_order = 'entity_id, event_date', track_changes = 'ctid');

CREATE FUNCTION pg_temp.check_guard(
	label text,
	q text,
	expect_provider text,
	expect_stored boolean
) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
	has_provider boolean;
	has_summary boolean;
	has_stored boolean;
	has_fallback boolean;
	has_bt boolean;
	diff_count bigint;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
	has_provider := jsonb_path_exists(p, format('$.**."Custom Plan Provider" ? (@ == "%s")', expect_provider)::jsonpath);
	has_summary := jsonb_path_exists(p, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")');
	has_stored := jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary")');
	has_fallback := jsonb_path_exists(p, '$.**."Scope Fallback"');
	has_bt := jsonb_path_exists(p, '$.** ? ((@."Node Type" == "Index Scan" || @."Node Type" == "Index Only Scan" || @."Node Type" == "Bitmap Index Scan") && (@."Relation Name" == "facts" || @."Index Name" == "facts_entity_date_bt"))');

	EXECUTE 'CREATE TEMP TABLE _sift_res ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE _pg_res ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = on;
	SELECT count(*) INTO diff_count FROM (
		(SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _pg_res)
		UNION ALL
		(SELECT * FROM _pg_res EXCEPT ALL SELECT * FROM _sift_res)
	) d;
	DROP TABLE _sift_res, _pg_res;

	IF NOT has_provider THEN
		RAISE EXCEPTION '% expected %, got plan: %', label, expect_provider, p;
	END IF;
	IF expect_stored AND NOT has_stored THEN
		RAISE EXCEPTION '% expected Stored summary, got plan: %', label, p;
	END IF;
	IF NOT expect_stored AND has_summary THEN
		RAISE EXCEPTION '% unexpectedly chose Sift Scope Summary: %', label, p;
	END IF;
	IF has_fallback THEN
		RAISE EXCEPTION '% hit runtime Scope Fallback: %', label, p;
	END IF;
	IF has_bt THEN
		RAISE EXCEPTION '% fell back to B-tree scan on facts: %', label, p;
	END IF;
	IF diff_count <> 0 THEN
		RAISE EXCEPTION '% EXCEPT ALL parity mismatch (% rows)', label, diff_count;
	END IF;
	RETURN label || '|ok';
END $$;

SELECT $$SELECT g.group_id, date_trunc('month', f.event_date) AS mo,
		count(DISTINCT f.entity_id) AS n_ent, count(*) AS n_rows, round(avg(f.score)::numeric, 6) AS avg_score
	FROM facts f
	JOIN dim_groups g ON g.entity_id = f.entity_id
	WHERE f.deleted_at IS NULL AND g.group_id IN (1, 2, 3, 4)
	GROUP BY g.group_id, date_trunc('month', f.event_date)
	ORDER BY 1, 2$$ AS q_distinct,
	$$SELECT g.group_id, date_trunc('month', f.event_date) AS mo,
		count(*) AS n_rows, round(avg(f.score)::numeric, 6) AS avg_score
	FROM facts f
	JOIN dim_groups g ON g.entity_id = f.entity_id
	WHERE f.deleted_at IS NULL AND g.group_id IN (1, 2, 3, 4)
	GROUP BY g.group_id, date_trunc('month', f.event_date)
	ORDER BY 1, 2$$ AS q_plain \gset

-- 1. Normal Format 2.3 sift_scope persists SIFT_SMETA_DSETS (SEC_SCOPE_DSET_STREAMS)
SELECT * FROM sift._test_f2_scope_stream_stats(true) \g /dev/null
CREATE INDEX facts_scope_dsets ON facts USING sift_scope (entity_id, event_date)
WITH (base = 'facts_col', pairs = 'dim_groups(entity_id, group_id) using dim_groups_pkey', measures = 'score')
WHERE deleted_at IS NULL;

SELECT 'create_persists_dsets|' || (dset_packed_bytes > 0)::text
FROM sift._test_f2_scope_stream_stats(true);

SELECT pg_temp.check_guard('with_dsets_distinct', :'q_distinct', 'Sift Scope Summary', true);

-- REINDEX preserves SIFT_SMETA_DSETS cleanly
SELECT * FROM sift._test_f2_scope_stream_stats(true) \g /dev/null
REINDEX INDEX facts_scope_dsets;
SELECT 'reindex_persists_dsets|' || (dset_packed_bytes > 0)::text
FROM sift._test_f2_scope_stream_stats(true);
SELECT pg_temp.check_guard('reindex_with_dsets_distinct', :'q_distinct', 'Sift Scope Summary', true);

DROP INDEX facts_scope_dsets;

-- 2. Legacy sift_scope without SIFT_SMETA_DSETS: planner rejects doomed Sift Scope Summary
--    for count(DISTINCT entity_id) and picks Sift Aggregate on sift_col with 0 fallbacks / 0 B-tree scans.
SET sift.test_scope_no_dsets = on;
SELECT * FROM sift._test_f2_scope_stream_stats(true) \g /dev/null
CREATE INDEX facts_scope_nodsets ON facts USING sift_scope (entity_id, event_date)
WITH (base = 'facts_col', pairs = 'dim_groups(entity_id, group_id) using dim_groups_pkey', measures = 'score')
WHERE deleted_at IS NULL;
RESET sift.test_scope_no_dsets;

SELECT 'nodsets_packed_zero|' || (dset_packed_bytes = 0)::text
FROM sift._test_f2_scope_stream_stats(true);

SELECT pg_temp.check_guard('without_dsets_distinct_uses_agg', :'q_distinct', 'Sift Aggregate', false);
-- Plain aggregates without DISTINCT still use Sift Scope Summary on the same scope
SELECT pg_temp.check_guard('without_dsets_plain_uses_scope', :'q_plain', 'Sift Scope Summary', true);

DROP SCHEMA f23_scope_dsets_plan_guard CASCADE;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
