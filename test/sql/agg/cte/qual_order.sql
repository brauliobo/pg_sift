SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
\pset format unaligned

CREATE TABLE cte_qual_rows (id int, grp int, a int);
INSERT INTO cte_qual_rows
SELECT i, i % 5, CASE i WHEN 1 THEN 2147483647 WHEN 3 THEN '-2147483648'::int ELSE 1 END
FROM generate_series(1, 50000) i;
CREATE INDEX ON cte_qual_rows USING sift_col (id, grp, a);
VACUUM (FREEZE, ANALYZE) cte_qual_rows;

CREATE FUNCTION pg_temp.cte_qual_result(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE result record; results text[];
BEGIN
	PERFORM set_config('sift.enable_agg', enabled::text, true);
	PERFORM set_config('sift.enable_col_scan', enabled::text, true);
	FOR result IN EXECUTE q LOOP
		results := array_append(results, result::text);
	END LOOP;
	RETURN array_to_string(results, '|');
EXCEPTION WHEN numeric_value_out_of_range OR datetime_field_overflow OR feature_not_supported THEN
	RETURN SQLSTATE;
END $$;

SELECT label, pg_temp.cte_qual_result(q, false) AS postgres, pg_temp.cte_qual_result(q, true) AS sift
FROM (VALUES (1, 'addition', 'a + 1'), (2, 'subtraction', 'a - 1'), (3, 'multiplication', 'a * 2'),
             (4, 'negation', '-a'), (5, 'absolute value', 'abs(a)')) cases(n, label, expr)
CROSS JOIN LATERAL (SELECT format($q$
	WITH c AS (SELECT id, grp, %s AS b FROM cte_qual_rows WHERE a = ANY('{1,1,1,1,1}'::int[]))
	SELECT (SELECT count(*) FROM c WHERE b > 0), (SELECT count(*) FROM c WHERE grp = 2)
$q$, expr) AS q) stmt
ORDER BY n;

SELECT label, pg_temp.cte_qual_result(q, false) AS postgres, pg_temp.cte_qual_result(q, true) AS sift
FROM (VALUES
	(1, 'WHERE conjunct', 'a + 1 > 0 AND a = ANY(''{1,1,1,1,1}''::int[])'),
	(2, 'IN sublink', 'a + 1 IN (SELECT min(grp) FROM cte_qual_rows GROUP BY grp) AND a = ANY(''{1,1,1,1,1}''::int[])')
) cases(n, label, predicate)
CROSS JOIN LATERAL (SELECT format($q$
	WITH c AS (SELECT id, grp FROM cte_qual_rows WHERE %s)
	SELECT count(*) FROM c WHERE grp = 2 UNION ALL SELECT sum(id) FROM c
$q$, predicate) AS q) stmt
ORDER BY n;

SELECT label, pg_temp.cte_qual_result(q, false) AS postgres, pg_temp.cte_qual_result(q, true) AS sift,
       pg_temp.cte_qual_result(replace(q, 'WITH c AS (', 'WITH c AS NOT MATERIALIZED ('), false) AS forced_inline
FROM (VALUES
	(1, 'WHERE', 'WHERE b > 0 GROUP BY grp'),
	(2, 'JOIN', 'JOIN (VALUES (0)) bound(n) ON b > n GROUP BY grp'),
	(3, 'HAVING', 'GROUP BY grp, b HAVING b > 0'),
	(4, 'LATERAL', 'CROSS JOIN LATERAL (SELECT 1 WHERE b > 0) bound GROUP BY grp')
) cases(n, label, reader)
CROSS JOIN LATERAL (SELECT format($q$
	WITH c AS (
		SELECT r.id, r.grp, r.a + 1 AS b
		FROM cte_qual_rows r JOIN (VALUES (1), (2)) g(grp)
		ON r.grp = g.grp AND r.a = ANY('{1,1,1,1,1}'::int[])
		CROSS JOIN (VALUES (1)) extra(n)
	),
	projected AS (SELECT grp, b FROM c)
	SELECT count(*) FROM projected %s
	UNION ALL SELECT count(*) FROM c GROUP BY grp
	ORDER BY 1
$q$, reader) AS q) stmt
ORDER BY n;

DROP TABLE cte_qual_rows;

SET sift.agg_force = on;
CREATE TABLE cte_qual_facts (event_date date NOT NULL);
INSERT INTO cte_qual_facts
SELECT CASE i WHEN 1 THEN DATE 'infinity' WHEN 2 THEN DATE '5874897-12-31' ELSE DATE '2025-01-01' END
FROM generate_series(1, 50000) i;
CREATE INDEX ON cte_qual_facts USING sift_col (event_date);
VACUUM (FREEZE, ANALYZE) cte_qual_facts;

SELECT label, pg_temp.cte_qual_result(q, false) AS postgres, pg_temp.cte_qual_result(q, true) AS sift
FROM (VALUES
	(1, 'literal spine key', 'DATE ''2025-01-02''', 'f.event_date + 1'),
	(2, 'VALUES spine key', 'v.yr', 'extract(year FROM f.event_date)::int4'),
	(3, 'COALESCE spine key', 'COALESCE(v.const_dt, gs::date)', 'f.event_date + 1'),
	(4, 'CASE spine key', 'CASE WHEN v.yr = 2025 THEN 2025 ELSE extract(year FROM gs)::int4 END',
	 'extract(year FROM f.event_date)::int4')
) cases(n, label, spine_key, fact_key)
CROSS JOIN LATERAL (SELECT format($q$
	WITH periods(start_date, end_date) AS MATERIALIZED (
		VALUES (DATE '2025-01-01', DATE '2025-01-03'), (DATE '2024-01-01', DATE '2024-01-03')
	),
	spine_values(start_date, end_date, yr, const_dt) AS (
		VALUES (DATE '2025-01-01', DATE '2025-01-03', 2025, DATE '2025-01-02')
	),
	all_dates AS (
		SELECT gs::date AS dt, %s AS k
		FROM spine_values v
		CROSS JOIN LATERAL generate_series(date_trunc('day', v.start_date), date_trunc('day', v.end_date), '1 day') gs
	),
	base_facts AS MATERIALIZED (
		SELECT %s AS k
		FROM cte_qual_facts f JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
	),
	grouped AS (SELECT k, count(*) AS n FROM base_facts GROUP BY k)
	SELECT ad.dt, g.n
	FROM all_dates ad LEFT JOIN grouped g ON ad.k = g.k
	ORDER BY ad.dt
$q$, spine_key, fact_key) AS q) stmt
ORDER BY n;

DROP TABLE cte_qual_facts;
RESET sift.agg_force;

RESET max_parallel_workers_per_gather;

CREATE TABLE spine_fold_col (dt int, grp int, val int, event_date date) WITH (autovacuum_enabled = false);
CREATE TABLE spine_fold_table (LIKE spine_fold_col) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO spine_fold_col VALUES
	(2024, 1, 0, DATE 'infinity'),
	(2024, 1, 1, DATE '5874897-12-31');
INSERT INTO spine_fold_col
SELECT 2025, 2, 1, DATE '2025-01-01' FROM generate_series(1, 12000);
INSERT INTO spine_fold_table SELECT * FROM spine_fold_col;
CREATE INDEX ON spine_fold_col USING sift_col (dt, grp, val, event_date);
VACUUM (FREEZE, ANALYZE) spine_fold_col;
VACUUM (FREEZE, ANALYZE) spine_fold_table;

CREATE OPERATOR pg_temp.=== (LEFTARG = int, RIGHTARG = int, FUNCTION = pg_catalog.int4eq);

CREATE FUNCTION pg_temp.spine_result(q text, enabled bool, arg text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE row_result text; rows text[]; result text;
BEGIN
	PERFORM set_config('sift.enable_agg', enabled::text, true);
	IF arg IS NOT NULL THEN
		EXECUTE 'PREPARE spine_fold_stmt AS ' || q;
		q := format('EXECUTE spine_fold_stmt(%s)', arg);
	END IF;
	BEGIN
		FOR row_result IN EXECUTE q LOOP
			rows := array_append(rows, row_result);
		END LOOP;
		result := coalesce(array_to_string(rows, ','), 'empty');
	EXCEPTION WHEN feature_not_supported OR datetime_field_overflow OR division_by_zero OR invalid_parameter_value OR invalid_text_representation THEN
		result := SQLSTATE;
	END;
	IF arg IS NOT NULL THEN
		DEALLOCATE spine_fold_stmt;
	END IF;
	RETURN result;
END $$;

SELECT am, label, pg_temp.spine_result(q, false, arg) AS postgres, pg_temp.spine_result(q, true, arg) AS sift
FROM (VALUES ('col'), ('table')) access(am)
CROSS JOIN (VALUES
	(1, 'parameter COALESCE', '(2024, 2025, NULL), (2026, 2026, NULL)', 'COALESCE($1, gs)', 'extract(year FROM f.event_date)::int', '2025'),
	(2, 'parameter CASE', '(2024, 2025, NULL), (2026, 2026, NULL)', 'CASE WHEN $1 = 2025 THEN 2025 ELSE gs END',
	 'extract(year FROM f.event_date)::int', '2025'),
	(3, 'parameter OR', '(2024, 2025, NULL), (2026, 2026, NULL)', '($1 OR gs = 2024)', 'f.event_date + 1 = DATE ''2025-01-02''', 'true'),
	(4, 'parameter AND', '(2024, 2025, NULL), (2026, 2026, NULL)', '($1 AND gs = 2024)', 'f.event_date + 1 = DATE ''2025-01-02''', 'false'),
	(5, 'user operator', '(2024, 2026, 2025)', 'COALESCE(v.yr, CASE WHEN gs OPERATOR(pg_temp.===) 2024 THEN gs ELSE gs END)',
	 'extract(year FROM f.event_date)::int', NULL)
) cases(n, label, bounds, spine_key, fact_key, arg)
CROSS JOIN LATERAL (SELECT format($q$
	WITH periods(start_date, end_date) AS MATERIALIZED (
		VALUES (DATE '2025-01-01', DATE '2025-01-03'), (DATE '2024-01-01', DATE '2024-01-03')
	),
	spine_values AS (VALUES %s),
	all_dates AS (
		SELECT gs AS dt, %s AS k
		FROM spine_values v(lo, hi, yr) CROSS JOIN LATERAL generate_series(v.lo, v.hi) gs
	),
	base_facts AS MATERIALIZED (
		SELECT %s AS k
		FROM %I f JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
	),
	grouped AS (SELECT k, count(*) AS n FROM base_facts GROUP BY k)
	SELECT format('%%s:%%s', ad.dt, g.n)
	FROM all_dates ad LEFT JOIN grouped g ON ad.k = g.k
	ORDER BY ad.dt
$q$, bounds, spine_key, fact_key, 'spine_fold_' || am) AS q) stmt
ORDER BY am, n;

SELECT am, pg_temp.spine_result(q, false, NULL) AS postgres, pg_temp.spine_result(q, true, NULL) AS sift
FROM (VALUES ('col'), ('table')) access(am)
CROSS JOIN LATERAL (SELECT format($q$
	WITH spine_values(lo, hi, const_grp) AS (VALUES (2024, 2026, 2)),
	all_dates AS (
		SELECT gs AS dt, COALESCE(v.const_grp, gs) AS grp
		FROM spine_values v CROSS JOIN LATERAL generate_series(v.lo, v.hi) gs
	),
	base_facts AS MATERIALIZED (SELECT dt, grp, 1 / val AS x FROM %I),
	grouped AS (SELECT dt, grp, sum(x) AS s FROM base_facts GROUP BY dt, grp)
	SELECT format('%%s:%%s', ad.dt, g.s)
	FROM all_dates ad LEFT JOIN grouped g ON ad.dt = g.dt AND ad.grp = g.grp
	ORDER BY ad.dt
$q$, 'spine_fold_' || am) AS q) stmt
ORDER BY am;

SELECT am, label, pg_temp.spine_result(q, false, NULL) AS postgres, pg_temp.spine_result(q, true, NULL) AS sift
FROM (VALUES ('col'), ('table')) access(am)
CROSS JOIN (VALUES
	(1, 'lateral upper bound', $q$
		WITH base_facts AS MATERIALIZED (SELECT dt, grp FROM %I WHERE 1 / val > 0)
		SELECT ('a:' || count(*))::text FROM base_facts b
		CROSS JOIN LATERAL generate_series(1, %s) s
		UNION ALL SELECT ('b:' || count(*))::text FROM base_facts b WHERE b.dt = 2025
	$q$),
	(2, 'lateral zero step', $q$
		WITH base_facts AS MATERIALIZED (SELECT dt FROM %I WHERE dt = 9999)
		SELECT count(*) FROM base_facts b
		CROSS JOIN LATERAL generate_series(1, 10, %s) s
		UNION ALL SELECT count(*) FROM base_facts
	$q$)
) cases(n, label, template)
CROSS JOIN LATERAL (SELECT format(template, 'spine_fold_' || am,
	'CASE WHEN true THEN 0 ELSE CASE WHEN b.dt OPERATOR(pg_temp.===) 2024 THEN b.dt ELSE b.dt END END') AS q) stmt
ORDER BY am, n;

SET sift.agg_force = on;
SELECT am, label, pg_temp.spine_result(q, false, NULL) AS postgres, pg_temp.spine_result(q, true, NULL) AS sift
FROM (VALUES ('col'), ('table')) access(am)
CROSS JOIN (VALUES
	(1, 'T2a dead SELECT target', $q$
		WITH base_facts AS MATERIALIZED (SELECT grp, 1 / val AS x FROM %I)
		SELECT (CASE WHEN true THEN count(*) WHEN grp OPERATOR(pg_temp.===) 1 THEN sum(x) END)::text
		FROM base_facts GROUP BY grp
	$q$),
	(2, 'T2b dead HAVING', $q$
		WITH base_facts AS MATERIALIZED (SELECT grp, 1 / val AS x FROM %I)
		SELECT count(*)::text FROM base_facts GROUP BY grp
		HAVING CASE WHEN true THEN true WHEN grp OPERATOR(pg_temp.===) 1 THEN sum(x) > 0 END
	$q$),
	(3, 'T2c dead window wrapper branch', $q$
		WITH base_facts AS MATERIALIZED (SELECT grp, dt FROM %I WHERE 1 / val > 0),
		win AS (SELECT grp, dt, count(*) OVER (PARTITION BY grp) AS n FROM base_facts GROUP BY grp, dt),
		wrap AS (
			SELECT CASE WHEN true THEN grp WHEN dt OPERATOR(pg_temp.===) 2024 THEN dt END AS fake_grp, n
			FROM win
		)
		SELECT n::text FROM wrap WHERE fake_grp = 2
	$q$)
) cases(n, label, template)
CROSS JOIN LATERAL (SELECT format(template, 'spine_fold_' || am) AS q) stmt
ORDER BY am, n;
RESET sift.agg_force;

SELECT am, label, pg_temp.spine_result(q, false, arg) AS postgres, pg_temp.spine_result(q, true, arg) AS sift
FROM (VALUES ('col'), ('table')) access(am)
CROSS JOIN (VALUES
	(1, 'dead LEFT JOIN ON', 'mid.c', 'GROUP BY grp',
	 'LEFT JOIN (VALUES (1)) v(k) ON CASE WHEN true THEN true ELSE mid.sx > 0 END', NULL),
	(2, 'dead lateral unnest', 'mid.c', '',
	 'CROSS JOIN LATERAL unnest(ARRAY[CASE WHEN true THEN 1 ELSE mid.sx END]) u', NULL),
	(3, 'dead lateral VALUES', 'mid.c', '',
	 'CROSS JOIN LATERAL (VALUES (CASE WHEN true THEN 1 ELSE mid.sx END)) v(k)', NULL),
	(4, 'parameter WHERE', 'mid.c', '', 'WHERE CASE WHEN $1 THEN true ELSE mid.sx > 0 END', 'true'),
	(5, 'parameter SELECT', '(CASE WHEN $1 THEN mid.c ELSE mid.sx END)::text', 'GROUP BY grp', '', 'true')
) cases(n, label, output, grouping, reader, arg)
CROSS JOIN LATERAL (SELECT format($q$
	WITH base_facts AS MATERIALIZED (SELECT grp, 1 / val AS x FROM %I),
	mid AS (SELECT sum(x) AS sx, count(*) AS c FROM base_facts %s)
	SELECT %s FROM mid %s
$q$, 'spine_fold_' || am, grouping, output, reader) AS q) stmt
ORDER BY am, n;

SELECT am, label, pg_temp.spine_result(q, false, arg) IN ('22012', '22P02') AND
       pg_temp.spine_result(q, false, arg) = pg_temp.spine_result(q, true, arg) AS same_error
FROM (VALUES ('col'), ('table')) access(am)
CROSS JOIN (VALUES
	(1, 'correlated EXISTS', '1', 'WHERE EXISTS (SELECT 1 FROM (VALUES (1)) v(k) WHERE v.k = sub.ti)', NULL),
	(2, 'parameter CASE false', 'CASE WHEN $1 THEN sub.sx ELSE sub.ti END', '', 'false')
) cases(n, label, output, reader, arg)
CROSS JOIN LATERAL (SELECT format($q$
	WITH base_facts AS MATERIALIZED (SELECT grp, 1 / val AS x, event_date::text::int AS ti FROM %I),
	sub AS (SELECT sum(x) AS sx, min(ti) AS ti FROM base_facts GROUP BY grp)
	SELECT %s FROM sub %s
$q$, 'spine_fold_' || am, output, reader) AS q) stmt
ORDER BY am, n;

SELECT pg_temp.spine_result(q, false, NULL) AS postgres, pg_temp.spine_result(q, true, NULL) AS sift
FROM (VALUES ($q$
	WITH base AS MATERIALIZED (
		SELECT grp, val FROM spine_fold_col WHERE event_date::text::int > 0
	),
	barrier AS MATERIALIZED (SELECT grp, val FROM base),
	wrapped AS (SELECT grp AS k FROM barrier WHERE grp = 1)
	SELECT 1 / count(*) FROM wrapped WHERE k = 2
	UNION ALL SELECT count(*) FROM base WHERE false
$q$)) stmt(q);

CREATE TABLE cte_barrier_rows (id int, grp int, bad text, dt date);
INSERT INTO cte_barrier_rows
SELECT i, i % 5, CASE i WHEN 2 THEN 'bad' ELSE '1' END, DATE '2025-01-01' + (i % 3) FROM generate_series(1, 50000) i;
CREATE INDEX ON cte_barrier_rows USING sift_col (id, grp, bad, dt);
VACUUM (FREEZE, ANALYZE) cte_barrier_rows;

SELECT label, pg_temp.spine_result(q, false, NULL) AS postgres, pg_temp.spine_result(q, true, NULL) AS sift
FROM (VALUES
	(1, 'GROUP BY', 'SELECT grp AS k FROM barrier WHERE grp = 1 GROUP BY grp'),
	(2, 'DISTINCT', 'SELECT DISTINCT grp AS k FROM barrier WHERE grp = 1'),
	(3, 'WindowAgg', 'SELECT grp AS k, count(*) OVER (PARTITION BY grp) FROM barrier WHERE grp = 1'),
	(4, 'LEFT JOIN', 'SELECT b.grp AS k FROM barrier b LEFT JOIN barrier r ON b.id = r.id WHERE b.grp = 1'),
	(5, 'folded CASE', 'SELECT CASE WHEN true THEN grp ELSE 0 END AS k FROM barrier WHERE grp = 1'),
	(6, '2-hop GROUP BY', 'WITH w1 AS (SELECT grp AS k FROM barrier WHERE grp = 1 GROUP BY grp) SELECT k FROM w1')
) cases(n, label, wrapper)
CROSS JOIN LATERAL (SELECT format($q$
	WITH base AS MATERIALIZED (SELECT id, grp FROM cte_barrier_rows WHERE bad::int > 0),
	barrier AS MATERIALIZED (SELECT id, grp FROM base),
	wrapped AS (%s)
	SELECT count(*) FROM wrapped WHERE k = 2
	UNION ALL SELECT count(*) FROM base WHERE id = 1
$q$, wrapper) AS q) stmt
ORDER BY n;

SELECT label, pg_temp.spine_result(q, false, NULL) AS postgres, pg_temp.spine_result(q, true, NULL) AS sift
FROM (VALUES
	(1, 'LEFT JOIN ON rhs', $q$
		WITH base AS MATERIALIZED (SELECT id, grp FROM cte_barrier_rows WHERE bad::int > 0),
		barrier AS MATERIALIZED (SELECT id, grp FROM base),
		wrapped AS (SELECT r.grp AS k FROM barrier b LEFT JOIN barrier r ON b.id = r.id AND r.grp = 1)
		SELECT count(*) FROM wrapped WHERE k = 2
		UNION ALL SELECT count(*) FROM base WHERE id = 1
	$q$),
	(2, 'LEFT JOIN ON false', $q$
		WITH base AS MATERIALIZED (SELECT id, grp FROM cte_barrier_rows WHERE bad::int > 0),
		barrier AS MATERIALIZED (SELECT id, grp FROM base),
		wrapped AS (SELECT r.grp AS k FROM barrier b LEFT JOIN barrier r ON false)
		SELECT count(*) FROM wrapped WHERE k = 2
		UNION ALL SELECT count(*) FROM base WHERE id = 1
	$q$),
	(3, 'varchar relabel', $q$
		WITH base AS MATERIALIZED (SELECT id, grp, bad FROM cte_barrier_rows WHERE bad::int > 0),
		barrier AS MATERIALIZED (SELECT id, grp, bad FROM base),
		wrapped AS (SELECT bad AS k FROM barrier WHERE bad = '1'::varchar)
		SELECT count(*) FROM wrapped WHERE k = '2'
		UNION ALL SELECT count(*) FROM base WHERE id = 1
	$q$),
	(4, 'stable date=timestamptz', $q$
		WITH base AS MATERIALIZED (SELECT id, grp, dt FROM cte_barrier_rows WHERE bad::int > 0),
		barrier AS MATERIALIZED (SELECT id, grp, dt FROM base),
		wrapped AS (SELECT dt AS k FROM barrier WHERE dt = DATE '2025-01-02')
		SELECT count(*) FROM wrapped WHERE k = TIMESTAMPTZ '2025-01-03 00:00:00+00'
		UNION ALL SELECT count(*) FROM base WHERE id = 1
	$q$),
	(5, 'cross-type int4=int8', $q$
		WITH base AS MATERIALIZED (SELECT id, grp FROM cte_barrier_rows WHERE bad::int > 0),
		barrier AS MATERIALIZED (SELECT id, grp FROM base),
		wrapped AS (SELECT grp AS k FROM barrier WHERE grp = 1)
		SELECT count(*) FROM wrapped WHERE k = 2::int8
		UNION ALL SELECT count(*) FROM base WHERE id = 1
	$q$),
	(6, 'LEFT JOIN ON transitivity', $q$
		WITH base AS MATERIALIZED (SELECT id, grp FROM cte_barrier_rows WHERE bad::int > 0),
		barrier AS MATERIALIZED (SELECT id, grp FROM base),
		wrapped AS (SELECT r.id AS k1, r.grp AS k2 FROM barrier b LEFT JOIN barrier r ON b.id = r.id AND b.id = r.grp)
		SELECT count(*) FROM wrapped WHERE k1 = 1 AND k2 = 2
		UNION ALL SELECT count(*) FROM base WHERE id = 1
	$q$),
	(7, 'LEFT JOIN subquery ON transitivity', $q$
		WITH base AS MATERIALIZED (SELECT id, grp FROM cte_barrier_rows WHERE bad::int > 0),
		barrier AS MATERIALIZED (SELECT id, grp FROM base),
		wrapped AS (
			SELECT r.grp AS k2
			FROM barrier b LEFT JOIN (SELECT id, grp FROM barrier WHERE id = 1) r
			ON b.id = r.id AND b.id = r.grp
		)
		SELECT count(*) FROM wrapped WHERE k2 = 2
		UNION ALL SELECT count(*) FROM base WHERE id = 1
	$q$),
	(8, 'LEFT JOIN nested ON transitivity', $q$
		WITH base AS MATERIALIZED (SELECT id, grp FROM cte_barrier_rows WHERE bad::int > 0),
		barrier AS MATERIALIZED (SELECT id, grp FROM base),
		wrapped AS (
			SELECT s.k1, s.k2
			FROM barrier b LEFT JOIN (
				SELECT r2.id AS k1, r2.grp AS k2
				FROM barrier r1 LEFT JOIN barrier r2 ON r1.id = r2.id AND r1.id = r2.grp
			) s ON b.id = s.k1
		)
		SELECT count(*) FROM wrapped WHERE k1 = 1 AND k2 = 2
		UNION ALL SELECT count(*) FROM base WHERE id = 1
	$q$),
	(9, 'LEFT JOIN ON cross-type', $q$
		WITH base AS MATERIALIZED (SELECT id, grp FROM cte_barrier_rows WHERE bad::int > 0),
		barrier AS MATERIALIZED (SELECT id, grp FROM base),
		wrapped AS (
			SELECT r.id AS k1, r.grp8 AS k2
			FROM barrier b LEFT JOIN (SELECT id, grp::int8 AS grp8 FROM barrier) r
			ON b.id = r.id AND b.id = r.grp8
		)
		SELECT count(*) FROM wrapped WHERE k1 = 1 AND k2 = 2::int8
		UNION ALL SELECT count(*) FROM base WHERE id = 1
	$q$)
) cases(n, label, q)
ORDER BY n;

DROP TABLE cte_barrier_rows;

CREATE FUNCTION pg_temp.spine_pushes(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE line text;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF line ~ 'Custom Scan \(Sift (Streaming )?Aggregate\)' THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

SELECT am, pg_temp.spine_pushes(q) AS pushes,
       pg_temp.spine_result(q, false, NULL) = pg_temp.spine_result(q, true, NULL) AS parity
FROM (VALUES ('col'), ('table')) access(am)
CROSS JOIN LATERAL (SELECT format($q$
	WITH spine_values(lo, hi) AS (
		VALUES (TIMESTAMP '2025-01-01', TIMESTAMP '2025-01-03')
	),
	all_dates AS (
		SELECT gs::date AS dt
		FROM spine_values v CROSS JOIN LATERAL generate_series(v.lo, v.hi, INTERVAL '1 day') gs
	),
	base_facts AS (SELECT event_date AS dt FROM %I WHERE event_date < DATE '2025-01-04'),
	grouped AS (SELECT dt, count(*) AS n FROM base_facts GROUP BY dt)
	SELECT format('%%s:%%s', ad.dt, g.n)
	FROM all_dates ad LEFT JOIN grouped g ON ad.dt = g.dt
	ORDER BY ad.dt
$q$, 'spine_fold_' || am) AS q) stmt
ORDER BY am;

SELECT am, label, pg_temp.spine_pushes(q) AS pushes,
       pg_temp.spine_result(q, false, NULL) AS postgres,
       pg_temp.spine_result(q, true, NULL) AS sift
FROM (VALUES ('col'), ('table')) access(am)
CROSS JOIN (VALUES
	(1, 'nested spine', ''),
	(2, 'filtered spine date', 'WHERE dt = DATE ''2025-01-02''')
) cases(n, label, spine_filter)
CROSS JOIN LATERAL (SELECT format($q$
	WITH periods(period, rng) AS NOT MATERIALIZED (
		VALUES ('current', daterange('2025-01-01', '2025-03-01')),
		       ('previous', daterange('2024-01-01', '2024-03-01'))
	),
	all_dates AS (
		SELECT period, generate_series(lower(rng) + 1, upper(rng) - 1, INTERVAL '1 month')::date AS dt
		FROM periods
	),
	base_facts AS MATERIALIZED (
		SELECT p.period, date_trunc('month', f.event_date::timestamp)::date + 1 AS dt
		FROM %I f JOIN periods p ON f.event_date <@ p.rng
		WHERE f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2025-03-01'
	),
	mapped_agg AS (SELECT period, dt, count(*) AS n FROM base_facts GROUP BY 1, 2),
	grouped AS (
		SELECT period, dt, sum(n) AS n
		FROM (
			SELECT ad.period, ad.dt, m.n
			FROM all_dates ad LEFT JOIN mapped_agg m ON m.period = ad.period AND m.dt = ad.dt
		) s
		GROUP BY 1, 2
	),
	trended AS (SELECT * FROM grouped WHERE period = 'current')
	SELECT format('%%s:%%s', to_char(dt, 'YYYY-MM-DD'), n) FROM trended %s ORDER BY dt
$q$, 'spine_fold_' || am, spine_filter) AS q) stmt
ORDER BY am, n;

DROP TABLE spine_fold_col, spine_fold_table;
