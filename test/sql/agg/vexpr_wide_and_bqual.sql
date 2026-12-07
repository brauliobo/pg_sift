-- Wide vectorized expressions (20-arg COALESCE, 40-branch CASE WHEN) and > 8 text/calendar batch quals (agg/vexpr/compile.c, agg/qual/bqual.c):
-- verify vectorized execution (no refusal/fallback to PG due to op/arg/reg/bqual caps) and 100% parity vs sift.enable_agg = off.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;

CREATE TABLE vw_tbl (
	id int,
	grp int,
	val int,
	c1 int,
	c2 int,
	c3 int,
	c4 int,
	c5 int,
	c6 int,
	c7 int,
	c8 int,
	tag text,
	ts timestamp
) WITH (autovacuum_enabled = false);

INSERT INTO vw_tbl
SELECT
	i,
	i % 45,
	CASE WHEN i % 37 = 0 THEN NULL ELSE (i * 17) % 500 END,
	CASE WHEN i % 10 = 1 THEN i % 100 ELSE NULL END,
	CASE WHEN i % 10 = 2 THEN (i % 100) + 10 ELSE NULL END,
	CASE WHEN i % 10 = 3 THEN (i % 100) + 20 ELSE NULL END,
	CASE WHEN i % 10 = 4 THEN (i % 100) + 30 ELSE NULL END,
	CASE WHEN i % 10 = 5 THEN (i % 100) + 40 ELSE NULL END,
	CASE WHEN i % 10 = 6 THEN (i % 100) + 50 ELSE NULL END,
	CASE WHEN i % 10 = 7 THEN (i % 100) + 60 ELSE NULL END,
	CASE WHEN i % 10 = 8 THEN (i % 100) + 70 ELSE NULL END,
	CASE WHEN i % 29 = 0 THEN NULL ELSE 't' || lpad(((i % 24) + 1)::text, 2, '0') END,
	CASE WHEN i % 41 = 0 THEN NULL ELSE TIMESTAMP '2024-01-01 00:00:00' + ((i % 28) * interval '1 day') + ((i % 24) * interval '1 hour') END
FROM generate_series(1, 2500) i;

CREATE INDEX vw_tbl_col ON vw_tbl USING sift_col (id, grp, val, c1, c2, c3, c4, c5, c6, c7, c8, tag, ts);
VACUUM (FREEZE, ANALYZE) vw_tbl;

CREATE FUNCTION vw_plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	r text;
	p text := '';
BEGIN
	SET LOCAL sift.enable_agg = on;
	FOR r IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		p := p || r || E'\n';
	END LOOP;
	RETURN p;
END $$;

CREATE FUNCTION vw_rows(q text, agg_on bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	t text;
BEGIN
	PERFORM set_config('sift.enable_agg', CASE WHEN agg_on THEN 'on' ELSE 'off' END, true);
	EXECUTE format('SELECT coalesce(string_agg(x::text, E''\n'' ORDER BY x::text), '''') FROM (%s) x', q) INTO t;
	RETURN t;
END $$;

CREATE FUNCTION vw_check(name text, q text, want_node text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	p text := vw_plan(q);
	a text := vw_rows(q, true);
	b text := vw_rows(q, false);
BEGIN
	IF p !~ want_node OR p ~ 'Seq Scan' THEN
		RAISE EXCEPTION 'FAILED %: expected % without Seq Scan, got:\n%', name, want_node, p;
	END IF;
	IF a IS DISTINCT FROM b THEN
		RAISE EXCEPTION 'FAILED %: parity mismatch\non:\n%\noff:\n%', name, a, b;
	END IF;
	RETURN name || ': ok';
END $$;

-- 1. 20-argument COALESCE (iterative O(1) reg + mask, short-circuit safety, IS NULL)
-- Sift Window FILTER requires sift_agg_vexpr_quals compilation (refuses to PG WindowAgg if vexpr fails)
SELECT vw_check(
	'coalesce20_window',
	'SELECT id, count(*) FILTER (WHERE COALESCE(c1, c1 + 1, c2, c2 + 1, c3, c3 + 1, c4, c4 + 1, c5, c5 + 1, c6, c6 + 1, c7, c7 + 1, c8, c8 + 1, c1 + c2, c3 + c4, c5 + c6, val) >= 80) OVER (PARTITION BY grp ORDER BY id) FROM vw_tbl',
	'Custom Scan \(Sift Window\)'
);

SELECT vw_check(
	'coalesce20_shortcircuit_window',
	'SELECT id, count(*) FILTER (WHERE COALESCE(c1, c1 + 1, c2, c2 + 1, c3, c3 + 1, c4, c4 + 1, c5, c5 + 1, c6, c6 + 1, c7, c7 + 1, c8, c8 + 1, c1 + c2, c3 + c4, val, 1 / (CASE WHEN c1 IS NOT NULL THEN 0 ELSE 1 END)) > 0) OVER (PARTITION BY grp ORDER BY id) FROM vw_tbl',
	'Custom Scan \(Sift Window\)'
);

SELECT vw_check(
	'coalesce20_all_null_window',
	'SELECT id, count(*) FILTER (WHERE COALESCE(c1, c1 + 1, c2, c2 + 1, c3, c3 + 1, c4, c4 + 1, c5, c5 + 1, c6, c6 + 1, c7, c7 + 1, c8, c8 + 1, c1 + c2, c3 + c4, c5 + c6, val) IS NULL) OVER (PARTITION BY grp ORDER BY id) FROM vw_tbl',
	'Custom Scan \(Sift Window\)'
);

SELECT vw_check(
	'coalesce20_agg',
	'SELECT count(*), sum(val), min(id), max(id) FROM vw_tbl WHERE COALESCE(c1, c1 + 1, c2, c2 + 1, c3, c3 + 1, c4, c4 + 1, c5, c5 + 1, c6, c6 + 1, c7, c7 + 1, c8, c8 + 1, c1 + c2, c3 + c4, c5 + c6, val) >= 80',
	'Custom Scan \(Sift Aggregate\)'
);

-- 2. 40-branch CASE WHEN (exceeds old 65-arg and 256-op caps; simple, compound searched, and boolean)
SELECT vw_check(
	'case40_window',
	'SELECT id, count(*) FILTER (WHERE (CASE ' ||
		(SELECT string_agg(format('WHEN grp = %s THEN %s', k, k * 10), ' ') FROM generate_series(1, 40) k) ||
		' ELSE 5 END) >= 200) OVER (PARTITION BY grp ORDER BY id) FROM vw_tbl',
	'Custom Scan \(Sift Window\)'
);

SELECT vw_check(
	'case40_compound_window',
	'SELECT id, count(*) FILTER (WHERE (CASE ' ||
		(SELECT string_agg(format('WHEN grp = %s AND val > 10 THEN %s', k, 100 + k), ' ') FROM generate_series(1, 40) k) ||
		' ELSE 0 END) > 115) OVER (PARTITION BY grp ORDER BY id) FROM vw_tbl',
	'Custom Scan \(Sift Window\)'
);

SELECT vw_check(
	'case40_bool_window',
	'SELECT id, count(*) FILTER (WHERE CASE ' ||
		(SELECT string_agg(format('WHEN grp = %s THEN val > %s', k, k * 10), ' ') FROM generate_series(1, 40) k) ||
		' ELSE val > 450 END) OVER (PARTITION BY grp ORDER BY id) FROM vw_tbl',
	'Custom Scan \(Sift Window\)'
);

SELECT vw_check(
	'case40_agg',
	'SELECT count(*), sum(val), min(id), max(id) FROM vw_tbl WHERE (CASE ' ||
		(SELECT string_agg(format('WHEN grp = %s THEN %s', k, k * 10), ' ') FROM generate_series(1, 40) k) ||
		' ELSE 5 END) >= 200',
	'Custom Scan \(Sift Aggregate\)'
);

-- 3. 16-clause text, calendar step, and combined batch quals (bqual.c dynamic text/step + single machine compile)
SELECT vw_check(
	'text16_ne_agg',
	'SELECT count(*), sum(val) FROM vw_tbl WHERE ' ||
		(SELECT string_agg(format('tag <> ''t%s''', lpad(k::text, 2, '0')), ' AND ') FROM generate_series(1, 16) k),
	'Custom Scan \(Sift Aggregate\)'
);

SELECT vw_check(
	'text16_like_agg',
	'SELECT count(*), sum(val) FROM vw_tbl WHERE ' ||
		(SELECT string_agg(format('tag NOT LIKE ''%%%s''', lpad(k::text, 2, '0')), ' AND ') FROM generate_series(1, 16) k),
	'Custom Scan \(Sift Aggregate\)'
);

SELECT vw_check(
	'cal16_step_agg',
	'SELECT count(*), sum(val) FROM vw_tbl WHERE ' ||
		(SELECT string_agg(format('extract(day FROM ts) <> %s', k), ' AND ') FROM generate_series(1, 16) k),
	'Custom Scan \(Sift Aggregate\)'
);

SELECT vw_check(
	'cal16_window',
	'SELECT id, count(*) FILTER (WHERE ' ||
		(SELECT string_agg(format('extract(day FROM ts) <> %s', k), ' AND ') FROM generate_series(1, 16) k) ||
		') OVER (PARTITION BY grp ORDER BY id) FROM vw_tbl',
	'Custom Scan \(Sift Window\)'
);

SELECT vw_check(
	'cal32_window',
	'SELECT id, count(*) FILTER (WHERE ' ||
		(SELECT string_agg(format('extract(day FROM ts) <> %s', k), ' AND ') FROM generate_series(1, 16) k) ||
		' AND ' ||
		(SELECT string_agg(format('extract(hour FROM ts) <> %s', k), ' AND ') FROM generate_series(1, 16) k) ||
		') OVER (PARTITION BY grp ORDER BY id) FROM vw_tbl',
	'Custom Scan \(Sift Window\)'
);

SELECT vw_check(
	'combined_16text_16cal_16num',
	'SELECT count(*), sum(val), min(id), max(id) FROM vw_tbl WHERE ' ||
		(SELECT string_agg(format('tag <> ''t%s''', lpad(k::text, 2, '0')), ' AND ') FROM generate_series(1, 16) k) ||
		' AND ' ||
		(SELECT string_agg(format('extract(day FROM ts) <> %s', k), ' AND ') FROM generate_series(1, 16) k) ||
		' AND ' ||
		(SELECT string_agg(format('val <> %s', k), ' AND ') FROM generate_series(1, 16) k),
	'Custom Scan \(Sift Aggregate\)'
);

SELECT vw_check(
	'mixed_machine_and_pg',
	'SELECT count(*), sum(val) FROM vw_tbl WHERE ' ||
		(SELECT string_agg(format('tag <> ''t%s''', lpad(k::text, 2, '0')), ' AND ') FROM generate_series(1, 12) k) ||
		' AND ' ||
		(SELECT string_agg(format('extract(day FROM ts) <> %s', k), ' AND ') FROM generate_series(1, 12) k) ||
		' AND ' ||
		(SELECT string_agg(format('val <> %s', k), ' AND ') FROM generate_series(1, 16) k) ||
		' AND length(tag) > 1',
	'Custom Scan \(Sift Aggregate\)'
);

-- Verify all 16 calendar step clauses are recognized as calendar steps
SELECT count(*) AS cal_step_clauses
FROM regexp_matches(
	vw_plan('SELECT count(*) FROM vw_tbl WHERE ' ||
		(SELECT string_agg(format('extract(day FROM ts) <> %s', k), ' AND ') FROM generate_series(1, 16) k)),
	'\(per day\)',
	'g'
);

CREATE TABLE vw_qual_dim (k int, flag text);
INSERT INTO vw_qual_dim VALUES (1, 'ok'), (2, 'no');

CREATE TABLE vw_qual (id int, s text, a int, b int, c int, tag text, doc jsonb);
INSERT INTO vw_qual VALUES
	(1, 'bad', 1, 1, 1, 'keep', '{"score":"badnum"}'),
	(2, '100', 1, 0, 2, 'drop', '{"score":100}');
CREATE INDEX vw_qual_col ON vw_qual USING sift_col (id, s, a, b, c, tag, doc) WITH (paths = 'doc.score float8');
VACUUM (FREEZE, ANALYZE) vw_qual;

CREATE FUNCTION vw_qual_result(pred text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	q text := 'SELECT count(*) FROM vw_qual WHERE ' || pred;
	n bigint;
BEGIN
	IF vw_plan(q) !~ 'Custom Scan \(Sift Aggregate\)' THEN
		RAISE EXCEPTION 'expected Sift Aggregate for %', pred;
	END IF;
	SET LOCAL sift.enable_agg = on;
	BEGIN
		EXECUTE q INTO n;
		RETURN n::text;
	EXCEPTION WHEN invalid_text_representation OR division_by_zero THEN
		RETURN SQLSTATE;
	END;
END $$;

\pset format unaligned
SELECT k, vw_qual_result(pred) AS result
FROM (VALUES
	(1, 'json_distinct_initplan', $q$s IS DISTINCT FROM 'zzz' AND (c = (SELECT min(k) FROM vw_qual_dim WHERE flag = 'ok') OR c = 99) AND (doc->>'score')::float8 > c::float8$q$),
	(2, 'json_initplan', $q$(c = (SELECT min(k) FROM vw_qual_dim WHERE flag = 'ok') OR c = 99) AND (doc->>'score')::float8 > c::float8$q$),
	(3, 'text_initplan', $q$tag = 'keep' AND (c + 0) = (SELECT min(k) FROM vw_qual_dim WHERE flag = 'ok') AND (a + b + c) / b > 0$q$),
	(4, 'raising_stages', $q$a / b > 0 AND (s || '')::int > 0$q$)
) v(ord, k, pred)
ORDER BY ord;

UPDATE vw_qual SET b = 0 WHERE id = 1;
VACUUM (FREEZE, ANALYZE) vw_qual;
SELECT k, vw_qual_result(pred) AS result
FROM (VALUES
	(1, 'text_short_circuit', $q$tag = 'keep' AND octet_length(s) = 99 AND (a + b + c) / b > 0$q$),
	(2, 'text_raising_order', $q$tag = 'keep' AND s::int > 0 AND (a + b + c) / b > 0$q$)
) v(ord, k, pred)
ORDER BY ord;

DROP FUNCTION vw_qual_result(text);
DROP TABLE vw_qual, vw_qual_dim;

DROP FUNCTION vw_check(text, text, text), vw_rows(text, bool), vw_plan(text);
DROP TABLE vw_tbl;
