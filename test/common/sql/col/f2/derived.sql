SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET timezone = 'UTC';
SELECT set_config('sift.test_derived_change_audit', 'on', false) WHERE current_setting('sift.test_derived_change_audit', true) IS NOT NULL \g /dev/null

CREATE FUNCTION pg_temp.derived_same(q text, ordered bool DEFAULT false)
RETURNS boolean LANGUAGE plpgsql SET sift.enable_agg = on SET sift.enable_scan = on AS $$
DECLARE
	statement text := format('SELECT ARRAY(SELECT r::text FROM (%s) r%s)', q, CASE WHEN ordered THEN '' ELSE ' ORDER BY r::text COLLATE "C"' END);
	actual text[];
	oracle text[];
BEGIN
	EXECUTE statement INTO actual;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	EXECUTE statement INTO oracle;
	RETURN cardinality(oracle) > 0 AND actual = oracle;
END $$;

CREATE FUNCTION pg_temp.derived_plan(q text, run bool DEFAULT true, sift_details bool DEFAULT false)
RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	EXECUTE format('EXPLAIN (%sCOSTS OFF, FORMAT JSON%s) %s',
		CASE WHEN run THEN 'ANALYZE, BUFFERS, TIMING OFF, ' ELSE '' END,
		CASE WHEN sift_details AND current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END, q)
		INTO plan;
	RETURN plan->0->'Plan';
END $$;

CREATE FUNCTION pg_temp.derived_nodes(plan jsonb)
RETURNS SETOF jsonb LANGUAGE sql IMMUTABLE AS $$
	WITH RECURSIVE nodes(node) AS (
		SELECT plan
		UNION ALL
		SELECT child FROM nodes CROSS JOIN LATERAL jsonb_array_elements(node->'Plans') AS children(child)
	)
	SELECT node FROM nodes
$$;

CREATE FUNCTION pg_temp.derived_clean(VARIADIC indexes regclass[])
RETURNS boolean LANGUAGE sql AS $$
	SELECT NOT EXISTS (SELECT FROM unnest(indexes) AS i(idx) CROSS JOIN LATERAL sift.check(idx) AS c)
$$;

CREATE FUNCTION pg_temp.derived_uses(plan jsonb, idx text)
RETURNS boolean LANGUAGE sql IMMUTABLE AS $$
	SELECT EXISTS (
		SELECT FROM pg_temp.derived_nodes(plan) AS n(node)
		CROSS JOIN LATERAL jsonb_each_text(node) AS a(key, value)
		WHERE value = idx OR starts_with(value, idx || ' (')
	)
$$;
