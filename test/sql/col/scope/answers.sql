-- The answers of a scope summary (Format 2.0) for every kind of measure it keeps: count, sum, avg, min and max of an int, a float8 with NULLs and NaN and the
-- values of a JSON map, and the counts of the buckets of the map, per key and per month, live rows only and all rows. Each is the answer of the plan
-- without sift (md5) and names how it was read. The summary is the same (its keys, sums and rings) whether one backend built it or the participants of a
-- parallel build did, and whether the build kept every key in memory or cut its keys into runs under a small budget. Counts and hashes only.
CREATE EXTENSION pg_sift_test;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';
SET client_min_messages = warning;

-- 12 keys; 300 members in one to four of them
CREATE TABLE answer_scope (member_id int, key_id int, PRIMARY KEY (member_id, key_id));
INSERT INTO answer_scope SELECT m, 1 + (m * 5 + j * 7) % 12 FROM generate_series(1, 300) m, generate_series(0, m % 4) j ON CONFLICT DO NOTHING;
CREATE INDEX answer_scope_journal ON answer_scope USING sift_col (member_id, key_id) WITH (track_changes = 'ctid');

-- 12 000 padded rows, 3 to a page: superblocks enough for the participants of a parallel build
CREATE TABLE answer_facts (id int, member_id int, at timestamptz, gone timestamptz, kind int2, iv int, fv float8, rare int, metrics jsonb, pad text)
	WITH (fillfactor = 10, autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO answer_facts SELECT i, 1 + (i * 7919) % 300, timestamptz '2025-01-01' + (i % 400) * interval '1 day' + (i % 86400) * interval '1 second',
	CASE WHEN i % 13 = 0 THEN timestamptz '2026-06-01' END, (i % 4)::int2,
	CASE WHEN i % 11 = 0 THEN NULL ELSE (i * 37) % 1000 - 500 END,
	CASE WHEN i % 17 = 0 THEN NULL WHEN i % 23 = 0 THEN 'NaN'::float8 ELSE ((i * 13) % 200) / 8.0 - 10 END,
	CASE WHEN i % 300 = 0 THEN i END,
	CASE WHEN i % 5 = 0 THEN jsonb_build_object('m0', (i % 16) * 0.5) ELSE jsonb_build_object('m0', (i % 16) * 0.5, 'm1', (i % 9) - 2.5) END,
	repeat('x', 100)
FROM generate_series(1, 12000) i;
VACUUM (FREEZE, ANALYZE) answer_facts;
VACUUM (ANALYZE) answer_scope;
SET min_parallel_table_scan_size = 0;

-- build NAME WORKERS MWM: the index under that many participants and that maintenance budget; whether workers took part, whether the budget made the backend evict or spill
CREATE FUNCTION answer_build(name text, workers int, mwm text, OUT launched boolean, OUT pressed boolean) LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('max_parallel_maintenance_workers', workers::text, true);
	PERFORM set_config('maintenance_work_mem', mwm, true);
	PERFORM set_config('sift.test_limits', 'scope_build_mem_min=65536', true);
	PERFORM sift._test_f2_scope_build_stats(true);
	EXECUTE format('CREATE INDEX %I ON answer_facts USING sift_col (id, member_id, at, gone, kind, iv, fv, rare, metrics) WITH (key_order = ''id'', '
		'paths = ''metrics.* float8'', buckets = ''metrics.*: [1.0, 4.0]'', scope = ''key_id: member_id -> answer_scope(member_id, key_id)'')', name);
	SELECT current_setting('sift.test_col_workers')::int > 0, s.runs + s.evictions + s.l2_spills > 0 INTO launched, pressed
		FROM sift._test_f2_scope_build_stats(false) s;
END $$;

-- what the summary of an index holds: its keys (rows, time bounds, sums) and the newest rows of three keys
CREATE FUNCTION answer_summary(idx regclass) RETURNS text LANGUAGE sql AS $$
	SELECT md5((SELECT string_agg(k::text, '|' ORDER BY k.scope_key) FROM sift._test_f2_scope_keys(idx, 0) k) || '#' ||
		(SELECT string_agg(sift._test_f2_scope_latest(idx, 0, key, 16)::text, '|' ORDER BY key) FROM unnest(ARRAY[1, 6, 12]) key))
$$;

CREATE TABLE answer_cases (n int, label text, stmt text);
INSERT INTO answer_cases VALUES
	(1, 'int: count, sum, avg, min, max by kind', 'SELECT f.kind, count(*), count(f.iv), sum(f.iv), avg(f.iv), min(f.iv), max(f.iv) FROM answer_facts f JOIN answer_scope s ON s.member_id = f.member_id WHERE s.key_id = 1 AND f.gone IS NULL GROUP BY 1'),
	(2, 'float8 with NULL and NaN by kind', 'SELECT f.kind, count(f.fv), sum(f.fv), avg(f.fv), min(f.fv), max(f.fv) FROM answer_facts f JOIN answer_scope s ON s.member_id = f.member_id WHERE s.key_id = 1 AND f.gone IS NULL GROUP BY 1'),
	(3, 'map values by kind, one missing', 'SELECT f.kind, sum((f.metrics->>''m0'')::float8), min((f.metrics->>''m0'')::float8), max((f.metrics->>''m1'')::float8), avg((f.metrics->>''m1'')::float8), count((f.metrics->>''m1'')::float8) FROM answer_facts f JOIN answer_scope s ON s.member_id = f.member_id WHERE s.key_id = 1 AND f.gone IS NULL GROUP BY 1'),
	(4, 'buckets of a map value', 'SELECT count(*) FILTER (WHERE (f.metrics->>''m0'')::float8 < 1.0), count(*) FILTER (WHERE (f.metrics->>''m0'')::float8 >= 1.0 AND (f.metrics->>''m0'')::float8 < 4.0), count(*) FILTER (WHERE (f.metrics->>''m0'')::float8 >= 4.0) FROM answer_facts f JOIN answer_scope s ON s.member_id = f.member_id WHERE s.key_id = 1 AND f.gone IS NULL'),
	(5, 'per month, all rows', 'SELECT date_trunc(''month'', f.at), count(*), sum(f.iv), sum(f.fv), sum((f.metrics->>''m1'')::float8) FROM answer_facts f JOIN answer_scope s ON s.member_id = f.member_id WHERE s.key_id = 6 GROUP BY 1'),
	(6, 'every key, live rows', 'SELECT s.key_id, count(*), sum(f.iv), min(f.fv), max(f.fv) FROM answer_facts f JOIN answer_scope s ON s.member_id = f.member_id WHERE f.gone IS NULL GROUP BY 1'),
	(7, 'every key, all rows', 'SELECT s.key_id, count(*), sum(f.iv), avg(f.fv), count(f.rare), sum(f.rare), min(f.rare), max(f.rare), sum((f.metrics->>''m0'')::float8) FROM answer_facts f JOIN answer_scope s ON s.member_id = f.member_id GROUP BY 1');

-- the answer with the sift plan on and off (md5), and the Scope Source of the plan
CREATE FUNCTION answer_probe(q text) RETURNS TABLE (same boolean, route text) LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
	on_h text;
	off_h text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	EXECUTE 'SELECT md5(coalesce(string_agg(t::text, ''|'' ORDER BY t::text), '''')) FROM (' || q || ') t' INTO on_h;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	EXECUTE 'SELECT md5(coalesce(string_agg(t::text, ''|'' ORDER BY t::text), '''')) FROM (' || q || ') t' INTO off_h;
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);
	RETURN QUERY SELECT on_h = off_h, jsonb_path_query_first(p, '$.**."Scope Source"') #>> '{}';
END $$;

-- the serial build of the default budget: the reference
SELECT launched, pressed FROM answer_build('answer_ser', 0, '256MB');
SELECT c.n, c.label, r.* FROM answer_cases c, LATERAL answer_probe(c.stmt) r ORDER BY c.n;
SELECT answer_summary('answer_ser') AS ref \gset
DROP INDEX answer_ser;

-- the participants of a parallel build (PostgreSQL launches none under 32MB a participant); then a serial build under a budget that evicts, spills and
-- cuts runs
SELECT launched, pressed FROM answer_build('answer_par', 2, '256MB');
SELECT answer_summary('answer_par') = :'ref' AS same_summary;
SELECT c.n, r.same, r.route FROM answer_cases c, LATERAL answer_probe(c.stmt) r ORDER BY c.n;
DROP INDEX answer_par;
SELECT launched, pressed FROM answer_build('answer_ser_cut', 0, '1MB');
SELECT answer_summary('answer_ser_cut') = :'ref' AS same_summary;
SELECT c.n, r.same, r.route FROM answer_cases c, LATERAL answer_probe(c.stmt) r ORDER BY c.n;
SELECT sift.col_verify('answer_ser_cut', true);

DROP FUNCTION answer_probe(text);
DROP FUNCTION answer_summary(regclass);
DROP FUNCTION answer_build(text, int, text);
DROP TABLE answer_cases, answer_facts, answer_scope;
DROP EXTENSION pg_sift_test;
