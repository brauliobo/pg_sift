SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
\pset format unaligned

CREATE TABLE scan_qual_heap (id int, a int, d date);
CREATE TABLE scan_qual_sift (LIKE scan_qual_heap) USING sift_table;
CREATE TABLE lookup_qual_sift (id int) USING sift_table;

INSERT INTO scan_qual_heap
SELECT i, CASE i WHEN 1 THEN 2147483647 WHEN 2 THEN 0 ELSE 1 END,
       CASE i WHEN 1 THEN date '5874897-12-31' ELSE date '2020-01-01' END
FROM generate_series(1, 20000) i;
INSERT INTO scan_qual_sift SELECT * FROM scan_qual_heap;
INSERT INTO lookup_qual_sift VALUES (1);
VACUUM (FREEZE, ANALYZE) scan_qual_heap, scan_qual_sift, lookup_qual_sift;

CREATE FUNCTION pg_temp.scan_qual_result(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE result text;
BEGIN
	PERFORM set_config('sift.enable_agg', enabled::text, true);
	EXECUTE q INTO result;
	RETURN result;
EXCEPTION WHEN numeric_value_out_of_range OR division_by_zero OR datetime_field_overflow THEN
	RETURN SQLSTATE;
END $$;

CREATE FUNCTION pg_temp.scan_qual_cases() RETURNS TABLE (label text, postgres text, agg_off text, agg_on text)
LANGUAGE sql AS $cases$
	SELECT label, pg_temp.scan_qual_result(format(q, 'scan_qual_heap'), false),
	              pg_temp.scan_qual_result(format(q, 'scan_qual_sift'), false),
	              pg_temp.scan_qual_result(format(q, 'scan_qual_sift'), true)
	FROM (VALUES
		(1, 'integer', $$SELECT cardinality(ARRAY(SELECT id FROM %I
		                 WHERE a + 1 > 0 AND a = ANY('{1,1,1,1,1}'::int[])))::text$$),
		(2, 'division', $$SELECT cardinality(ARRAY(SELECT id FROM %I
		                  WHERE 1 / a > 0 AND a = ANY('{1,1,1,1,1}'::int[])))::text$$),
		(3, 'date', $$SELECT cardinality(ARRAY(SELECT id FROM %I WHERE d + 1 > date '2020-01-01'
		              AND d = ANY('{2020-01-01,2020-01-01,2020-01-01,2020-01-01,2020-01-01}'::date[])))::text$$),
		(4, 'EXISTS join', $$SELECT EXISTS (SELECT FROM %I s JOIN lookup_qual_sift l USING (id)
		                     WHERE s.a + 1 > 0 AND s.a = ANY('{1,1,1,1,1}'::int[]))::text$$),
		(5, 'InitPlan', $$SELECT cardinality(ARRAY(SELECT id FROM %I
		                  WHERE a = (SELECT 1 / (min(id) - 1) FROM lookup_qual_sift)
		                    AND a = ANY('{2,2,2,2,2}'::int[])))::text$$)
	) cases(n, label, q)
	ORDER BY n
$cases$;

SELECT * FROM pg_temp.scan_qual_cases();

INSERT INTO scan_qual_heap VALUES (20001, 2147483647, '5874897-12-31'), (20002, 0, '2020-01-01');
INSERT INTO scan_qual_sift SELECT * FROM scan_qual_heap WHERE id > 20000;
INSERT INTO lookup_qual_sift VALUES (20001);
DELETE FROM scan_qual_heap WHERE id IN (1, 2);
DELETE FROM scan_qual_sift WHERE id IN (1, 2);
SELECT * FROM pg_temp.scan_qual_cases();

DROP TABLE scan_qual_heap, scan_qual_sift, lookup_qual_sift;
