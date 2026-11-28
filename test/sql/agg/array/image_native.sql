-- A test of the elements of an array column that the index holds as whole arrays only (paths = 'auto:') is run row by row: each row looks its image up in the
-- batch and resolves its entry, 170 instructions a row whatever the number of distinct arrays, where the GIN bitmap of the normal plan answers a containment
-- of a few rows in a fraction of that. The planner prices the row, so the containment keeps the normal plan, while the tests that read the whole table anyway
-- (= ANY with a range, unnest, whose elements the scan walks from each image) stay on the index; with the element lists beside the arrays (paths = '+tags[] int4')
-- the scan tests the elements of each row, priced by the comparisons of its elements with the values of the constant: one value is on the index, two keep the normal plan. The rows are
-- those of the normal plan in every case, also when the scan is forced on the images.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE ev (id int PRIMARY KEY, dim_a_id int, d date, tags int[], amount float8);
INSERT INTO ev
SELECT g, 1 + g % 300, date '2025-01-01' + g % 400, CASE WHEN g % 5 <> 0 THEN ARRAY[g % 21, (g * 7) % 21] END, g % 100
FROM generate_series(1, 100000) g;
CREATE INDEX ev_gin ON ev USING gin (tags);
CREATE INDEX ev_col ON ev USING sift_col (id, dim_a_id, d, tags, amount) WITH (paths = 'auto:');
VACUUM (FREEZE, ANALYZE) ev;

CREATE TABLE shapes (n int, q text);
INSERT INTO shapes VALUES
	(1, 'SELECT count(*) FROM ev WHERE tags @> ARRAY[5]'),
	(2, 'SELECT count(*) FROM ev WHERE tags @> ARRAY[3, 7]'),
	(3, 'SELECT count(*) FROM ev WHERE 7 = ANY (tags) AND d >= ''2025-06-01'''),
	(4, 'SELECT t, count(*) FROM ev, unnest(tags) t WHERE dim_a_id <= 100 GROUP BY 1 ORDER BY 1');

CREATE FUNCTION rows_md5(q text, agg boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', CASE WHEN agg THEN 'on' ELSE 'off' END, true);
	PERFORM set_config('sift.agg_force', CASE WHEN agg THEN 'on' ELSE 'off' END, true);
	EXECUTE format('SELECT md5(string_agg(x::text, '','' ORDER BY x::text)) FROM (%s) x', q) INTO r;
	RETURN r;
END $$;

-- the arrays only: the containments keep the normal plan (the slug is the cost), = ANY and unnest are on the index
SELECT n, w.used, w.slug, w.used = (n IN (3, 4)) AS as_priced, rows_md5(q, true) = rows_md5(q, false) AS same_rows
FROM shapes, LATERAL sift.explain_why(q) w ORDER BY n;

-- the lists beside the arrays: a containment of two values keeps the normal plan, one value, = ANY and unnest are on the index
ALTER INDEX ev_col SET (paths = '+tags[] int4');
DROP INDEX ev_col;
CREATE INDEX ev_col ON ev USING sift_col (id, dim_a_id, d, tags, amount) WITH (paths = '+tags[] int4');
SELECT n, w.used, w.slug, rows_md5(q, true) = rows_md5(q, false) AS same_rows
FROM shapes, LATERAL sift.explain_why(q) w ORDER BY n;

-- unnest takes the elements from each image as PostgreSQL's unnest gives them: NULL elements, NULL and empty arrays, several dimensions, int8 and text elements,
-- and the images an UPDATE wrote since, with no row read again from the heap
CREATE TABLE im (id int PRIMARY KEY, k int, i4 int4[], i8 int8[], tx text[]);
INSERT INTO im
SELECT g, g % 7,
       CASE WHEN g % 11 = 0 THEN NULL WHEN g % 13 = 0 THEN '{}' WHEN g % 17 = 0 THEN ARRAY[g % 5, NULL] WHEN g % 19 = 0 THEN ARRAY[[1, 2], [3, g % 4]]
            ELSE ARRAY[g % 21, (g * 7) % 21] END,
       CASE WHEN g % 11 = 0 THEN NULL WHEN g % 13 = 0 THEN '{}' ELSE ARRAY[5000000000 + g % 9, NULL, -g % 3]::int8[] END,
       CASE WHEN g % 11 = 0 THEN NULL WHEN g % 23 = 0 THEN ARRAY[NULL::text] ELSE ARRAY['tag-' || g % 6, repeat('long-element-', 1 + g % 3) || g % 4] END
FROM generate_series(1, 20000) g;
CREATE INDEX im_col ON im USING sift_col (id, k, i4, i8, tx) WITH (paths = 'auto:');
VACUUM (FREEZE, ANALYZE) im;
UPDATE im SET i4 = ARRAY[77, 78, NULL], tx = ARRAY['updated'] WHERE id % 101 = 0;
DELETE FROM im WHERE id % 97 = 0;
CREATE FUNCTION heap_rows(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE l text; n bigint;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.agg_force', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		n := coalesce(substring(l FROM 'Rows Read Again From The Heap: (\d+)')::bigint, n);
	END LOOP;
	RETURN n;
END $$;
SELECT n, w.used, heap_rows(q) AS heap_rows, rows_md5(q, true) = rows_md5(q, false) AS same_rows
FROM (VALUES (1, 'SELECT t, count(*) FROM im, unnest(i4) t GROUP BY 1'),
             (2, 'SELECT t, count(*) FROM im, unnest(i8) t GROUP BY 1'),
             (3, 'SELECT k, t, count(*) FROM im, unnest(tx) t GROUP BY 1, 2'),
             (4, 'SELECT k, t, count(*) FROM im LEFT JOIN LATERAL unnest(i4) t ON true GROUP BY 1, 2'),
             (5, 'SELECT k, count(*), sum(t) FROM im, unnest(i4) t WHERE t > 5 GROUP BY 1'),
             (6, 'SELECT k, count(DISTINCT t) FROM im, unnest(tx) t WHERE t LIKE ''tag-%'' GROUP BY 1')) s (n, q), LATERAL sift.explain_why(q) w ORDER BY n;

DROP FUNCTION heap_rows(text);
DROP FUNCTION rows_md5(text, boolean);
DROP TABLE shapes, ev, im;
DROP EXTENSION pg_sift;
