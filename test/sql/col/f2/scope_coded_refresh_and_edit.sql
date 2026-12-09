-- Coded text member scope refresh & pair-edit fast paths:
-- 2,000 groups / 20,000 text codes; append 50 rows to 1 group + VACUUM; edit 1 pair and run 50 point queries.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE grp_map (k text NOT NULL, grp_id int NOT NULL, PRIMARY KEY (k, grp_id)) WITH (autovacuum_enabled = false);
INSERT INTO grp_map SELECT 'm-' || i, 1 + (i - 1) % 2000 FROM generate_series(1, 20000) i;

CREATE TABLE facts (id int PRIMARY KEY, k text NOT NULL, created_at timestamptz NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 'm-' || i, timestamptz '2026-01-01' + (i % 90) * interval '1 day', i % 100
FROM generate_series(1, 20000) i;

CREATE INDEX facts_s ON facts USING sift_col (id, k, created_at, val)
	WITH (scope = 'grp_id: k -> grp_map(k, grp_id)', track_changes = 'ctid');
VACUUM ANALYZE facts;
VACUUM ANALYZE grp_map;

SELECT meta_gen AS gen0, nkeys, dirty_keys FROM sift.scope_stats('facts_s') \gset
SELECT :nkeys AS nkeys, :dirty_keys AS dirty_keys;

-- 1. Append 50 rows to 1 group + edit 1 pair + VACUUM (forces combined refresh over 2,000 groups & 20,000 text codes).
INSERT INTO facts SELECT 20000 + i, 'm-1', timestamptz '2026-04-01' + i * interval '1 hour', 50 + i
FROM generate_series(1, 50) i;
UPDATE grp_map SET grp_id = 2 WHERE k = 'm-2001';

SELECT clock_timestamp() AS t0 \gset
VACUUM facts;
SELECT extract(epoch FROM clock_timestamp() - :'t0'::timestamptz) < 5.0 AS vacuum_fast;
SELECT sift._test_f2_scope_refresh('facts_s', true) = 1 AS forced_refresh;
SELECT meta_gen > :gen0 AS refreshed, nkeys, dirty_keys FROM sift.scope_stats('facts_s');

CREATE FUNCTION check_grp(g int) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb; q text;
BEGIN
	q := format('SELECT count(*), sum(f.val), min(f.val), max(f.val) FROM facts f JOIN grp_map m ON m.k = f.k WHERE m.grp_id = %s', g);
	SET LOCAL sift.enable_agg = on;
	EXECUTE format('SELECT to_jsonb(r) FROM (%s) r', q) INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('SELECT to_jsonb(r) FROM (%s) r', q) INTO b;
	SET LOCAL sift.enable_agg = on;
	RETURN a = b;
END $$;

SELECT bool_and(check_grp(g)) AS refresh_parity FROM unnest(ARRAY[1, 2, 100, 500, 1000, 2000]) g;

-- 2. Edit 1 pair and run 50 point queries (exact parity & sub-second wall time).
UPDATE grp_map SET grp_id = 3 WHERE k = 'm-2002';

CREATE FUNCTION bench_edits() RETURNS TABLE (parity bool, subsecond bool) LANGUAGE plpgsql AS $$
DECLARE
	t0 timestamptz;
	dt float8;
	a bigint[] := '{}';
	b bigint[] := '{}';
	exp_c bigint[] := '{}';
	exp_v bigint[] := '{}';
	v1 bigint;
	c1 bigint;
	g int;
	i int;
BEGIN
	SET LOCAL sift.enable_agg = off;
	FOR g IN 2..3 LOOP
		EXECUTE format('SELECT count(*), sum(f.val) FROM facts f JOIN grp_map m ON m.k = f.k WHERE m.grp_id = %s', g) INTO c1, v1;
		exp_c := array_append(exp_c, c1);
		exp_v := array_append(exp_v, coalesce(v1, 0));
	END LOOP;
	SET LOCAL sift.enable_agg = on;
	t0 := clock_timestamp();
	FOR i IN 1..50 LOOP
		g := 2 + (i % 2);
		EXECUTE format('SELECT count(*), sum(f.val) FROM facts f JOIN grp_map m ON m.k = f.k WHERE m.grp_id = %s', g) INTO c1, v1;
		a := array_append(a, c1 * 1000000 + coalesce(v1, 0));
		b := array_append(b, exp_c[g - 1] * 1000000 + exp_v[g - 1]);
	END LOOP;
	dt := extract(epoch FROM clock_timestamp() - t0);
	parity := (a = b);
	subsecond := (dt < 1.0);
	RETURN NEXT;
END $$;

SELECT parity, subsecond FROM bench_edits();

CREATE FUNCTION explain_source(g int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; src text := '';
BEGIN
	FOR l IN EXECUTE format('EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(*), sum(f.val) FROM facts f JOIN grp_map m ON m.k = f.k WHERE m.grp_id = %s', g) LOOP
		IF l ~ 'Scope Source:' THEN
			src := btrim(l);
		END IF;
	END LOOP;
	RETURN src;
END $$;
SELECT explain_source(2) AS edited_grp2, explain_source(3) AS edited_grp3, explain_source(10) AS clean_grp10;

DROP FUNCTION check_grp(int), bench_edits(), explain_source(int);
DROP TABLE facts, grp_map;
DROP EXTENSION pg_sift_test;
