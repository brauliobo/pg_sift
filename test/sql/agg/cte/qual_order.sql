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
	FOR result IN EXECUTE q LOOP
		results := array_append(results, result::text);
	END LOOP;
	RETURN array_to_string(results, '|');
EXCEPTION WHEN numeric_value_out_of_range THEN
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
