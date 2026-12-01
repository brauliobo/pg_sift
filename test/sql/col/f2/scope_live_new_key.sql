-- Live scope overlay for keys present in grp_map at build time that had zero facts when the scope index was built.
-- Asserts parity across point key, date_trunc('month'), GROUP BY grp_id, and ungrouped totals (both in-slab and post-L0-flush).
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE grp_map (k int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (k, grp_id)) WITH (autovacuum_enabled = false);
INSERT INTO grp_map VALUES (1, 1), (2, 2), (3, 2);

CREATE TABLE facts (id int PRIMARY KEY, k int, created_at timestamptz NOT NULL, val int NOT NULL, v float8 NOT NULL) WITH (autovacuum_enabled = false);
-- Initial facts only for grp_id = 1 (200 rows across 2026-01 and 2026-02); zero facts for grp_id = 2.
INSERT INTO facts SELECT i, 1, timestamptz '2026-01-01' + ((i % 2) * 35) * interval '1 day' + i * interval '1 minute', 10 + (i % 50), (i % 20) * 0.5
FROM generate_series(1, 200) i;

CREATE INDEX facts_s ON facts USING sift_col (id, k, created_at, val, v)
	WITH (scope = 'grp_id: k -> grp_map(k, grp_id)', track_changes = 'ctid');
VACUUM ANALYZE facts;
VACUUM ANALYZE grp_map;

-- Summary has only 1 key (grp_id = 1); grp_id = 2 had no facts at build time.
SELECT nkeys, dirty_keys FROM sift.scope_stats('facts_s');

CREATE FUNCTION check_parity(label text, q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb; plan text := ''; l text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		plan := plan || l || E'\n';
	END LOOP;
	EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]'') FROM (%s) r', q) INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]'') FROM (%s) r', q) INTO b;
	SET LOCAL sift.enable_agg = on;
	RETURN label || ': ' ||
		CASE WHEN a = b THEN 'same' ELSE 'DIFF(' || a::text || ' vs ' || b::text || ')' END || ' ' ||
		CASE WHEN plan ~ 'Scope Source: Stored summary' THEN 'summary'
			 WHEN plan ~ 'Custom Scan \(Sift Scope (Scan|Summary)\)' THEN 'join'
			 ELSE 'other' END;
END $$;

CREATE FUNCTION run_checks(phase text) RETURNS TABLE (res text) LANGUAGE plpgsql AS $$
BEGIN
	res := check_parity(phase || ' point',
		'SELECT count(*), sum(f.val), min(f.val), max(f.val), sum(f.v) FROM facts f JOIN grp_map m ON m.k = f.k WHERE m.grp_id = 2');
	RETURN NEXT;
	res := check_parity(phase || ' point_range',
		'SELECT count(*), sum(f.val) FROM facts f JOIN grp_map m ON m.k = f.k WHERE m.grp_id = 2 AND f.created_at >= ''2026-01-15'' AND f.created_at < ''2026-03-15''');
	RETURN NEXT;
	res := check_parity(phase || ' point_month',
		'SELECT date_trunc(''month'', f.created_at) AS mo, count(*), sum(f.val), min(f.val), max(f.val) FROM facts f JOIN grp_map m ON m.k = f.k WHERE m.grp_id = 2 GROUP BY 1');
	RETURN NEXT;
	res := check_parity(phase || ' group_by_grp',
		'SELECT m.grp_id, count(*), sum(f.val), min(f.val), max(f.val) FROM facts f JOIN grp_map m ON m.k = f.k GROUP BY m.grp_id');
	RETURN NEXT;
	res := check_parity(phase || ' group_by_grp_month',
		'SELECT m.grp_id, date_trunc(''month'', f.created_at) AS mo, count(*), sum(f.val) FROM facts f JOIN grp_map m ON m.k = f.k GROUP BY m.grp_id, 2');
	RETURN NEXT;
	res := check_parity(phase || ' ungrouped',
		'SELECT count(*), sum(f.val), min(f.val), max(f.val), sum(f.v) FROM facts f JOIN grp_map m ON m.k = f.k');
	RETURN NEXT;
	res := check_parity(phase || ' in_list',
		'SELECT count(*), sum(f.val) FROM facts f JOIN grp_map m ON m.k = f.k WHERE m.grp_id IN (1, 2)');
	RETURN NEXT;
	res := check_parity(phase || ' empty_arr',
		'SELECT count(*), sum(f.val) FROM facts f JOIN grp_map m ON m.k = f.k WHERE m.grp_id = ANY(''{}''::int[])');
	RETURN NEXT;
	res := check_parity(phase || ' null_subplan',
		'SELECT count(*), sum(f.val) FROM facts f JOIN grp_map m ON m.k = f.k WHERE m.grp_id = (SELECT x FROM (VALUES (NULL::int)) t(x) LIMIT 1)');
	RETURN NEXT;
END $$;

-- Phase 1: Insert facts for grp_id = 2 without touching grp_map (rows live in L0 slab).
INSERT INTO facts SELECT 200 + i, CASE WHEN i % 2 = 0 THEN 2 ELSE 3 END,
	timestamptz '2026-01-20' + ((i % 3) * 28) * interval '1 day' + i * interval '1 minute', 500 + i, (i % 7) * 1.5
FROM generate_series(1, 10) i;

SELECT res FROM run_checks('slab');

-- Phase 2: Flush L0 slab to an entity part via VACUUM (overlay_serves keeps summary at nkeys = 1).
VACUUM facts;
SELECT nkeys FROM sift.scope_stats('facts_s');
SELECT res FROM run_checks('part');

DROP FUNCTION run_checks(text), check_parity(text, text);
DROP TABLE facts, grp_map;
DROP EXTENSION pg_sift;
