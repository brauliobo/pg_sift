-- sift.merge(index, true) of a Format 2.0 sift_col index: every part of a partition is compacted, of any level, though its policy picks none (two parts, under one in ten rows dead), the dead rows
-- are dropped and the part written keeps the cubes of the elements of the list; without force the policy decides, and a forced merge of one part with no dead row writes nothing.
CREATE EXTENSION pg_sift;
DO $$ BEGIN
	IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
		PERFORM set_config('sift.test_create_format1', 'off', false);
	END IF;
END $$;
SET client_min_messages = warning;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE mf (id int, grp int, items jsonb) WITH (autovacuum_enabled = off);
INSERT INTO mf SELECT g, g % 7, jsonb_build_array(jsonb_build_object('kind', 'k' || g % 5, 'qty', g % 9), jsonb_build_object('kind', 'k' || g % 3, 'qty', g % 4))
FROM generate_series(1, 6000) g;
CREATE INDEX mf_col ON mf USING sift_col (id, grp, items) WITH (paths = 'items[]{kind text, qty int4}');
INSERT INTO mf SELECT g, g % 7, jsonb_build_array(jsonb_build_object('kind', 'k1', 'qty', 1)) FROM generate_series(6001, 6300) g;
SELECT sift.promote('mf_col') >= 0 AS promoted;
DELETE FROM mf WHERE id % 50 = 0;
VACUUM (FREEZE, INDEX_CLEANUP ON, DISABLE_PAGE_SKIPPING) mf;
SELECT count(*) AS parts, sum(dead_rows) > 0 AS has_dead, count(*) FILTER (WHERE preagg_bytes = 0) AS without_cubes FROM sift.parts('mf_col');

-- the policy picks no part
SELECT sift.merge('mf_col') AS merged;
SELECT count(*) AS parts FROM sift.parts('mf_col');

-- forced: one part, no dead row, every row of the heap, with its cubes
SELECT sift.merge('mf_col', true) AS merged;
SELECT count(*) AS parts, sum(dead_rows) AS dead, sum(rows) = (SELECT count(*) FROM mf) AS rows_are_the_heaps, bool_and(preagg_bytes > 0) AS cubes FROM sift.parts('mf_col');
SELECT sift.merge('mf_col', true) AS merged_again;

-- the answers are the heap's
CREATE FUNCTION mf_rows(q text, agg bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', agg::text, true);
	EXECUTE format('SELECT string_agg(x::text, '','' ORDER BY x::text) FROM (%s) x', q) INTO r;
	RETURN r;
END $$;
SELECT mf_rows(q, true) = mf_rows(q, false) AS same
FROM (VALUES ('SELECT e.kind, count(*), sum(e.qty) FROM mf d CROSS JOIN LATERAL jsonb_to_recordset(d.items) e(kind text, qty int4) GROUP BY 1'),
             ('SELECT grp, count(*) FROM mf GROUP BY 1')) v(q);
SELECT * FROM sift.check('mf_col');

DROP TABLE mf;
DROP FUNCTION mf_rows(text, bool);
DROP EXTENSION pg_sift;
