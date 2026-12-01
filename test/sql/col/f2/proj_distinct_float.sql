-- count(DISTINCT) on floating point columns is refused by SIFT_PROJ_AGG projections (just as float group keys are), and queries with count(DISTINCT float4/float8) match the heap scan.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
\set VERBOSITY terse
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE items (
	id bigint,
	grp int,
	val4 real,
	val8 float8
);
CREATE INDEX items_idx ON items USING sift_col (id, grp, val4, val8) WITH (key_order = 'id');

INSERT INTO items
SELECT
	i,
	i % 4,
	((i / 4) % 50 + 0.25)::real,
	((i / 4) % 50 + 0.125)::float8
FROM generate_series(1, 2000) i;

-- count(DISTINCT) on floating point columns must error cleanly
SELECT sift.create_projection('items_idx', 'bad_f8', 'GROUP BY grp MEASURES count(DISTINCT val8)');
SELECT sift.create_projection('items_idx', 'bad_f4', 'GROUP BY grp MEASURES count(DISTINCT val4)');
SELECT sift.create_projection('items_idx', 'bad_grp_f8', 'GROUP BY val8 MEASURES count(*)');
SELECT sift.create_projection('items_idx', 'bad_grp_f4', 'GROUP BY val4 MEASURES count(*)');

VACUUM items;

CREATE FUNCTION items_same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE via_index text; via_heap text;
BEGIN
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_bitmapscan = off;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY r::text), '''') FROM (%s) r', q) INTO via_index;
	SET LOCAL enable_seqscan = on;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY r::text), '''') FROM (%s) r', q) INTO via_heap;
	RETURN via_index = via_heap;
END $$;

SELECT items_same('SELECT grp, count(DISTINCT val8) FROM items GROUP BY grp') AS f8_matches_heap;
SELECT items_same('SELECT grp, count(DISTINCT val4) FROM items GROUP BY grp') AS f4_matches_heap;

SELECT grp, count(DISTINCT val8) AS cnt8, count(DISTINCT val4) AS cnt4
FROM items
GROUP BY grp
ORDER BY grp;

-- Native sift_table (Format 2.0) also refuses count(DISTINCT) on float columns and matches the base scan
CREATE TABLE facts (
	id bigint,
	grp int,
	val4 real,
	val8 float8
) USING sift_table;

INSERT INTO facts
SELECT
	i,
	i % 4,
	((i / 4) % 50 + 0.25)::real,
	((i / 4) % 50 + 0.125)::float8
FROM generate_series(1, 2000) i;

SELECT sift.create_projection('facts', 'bad_f8', 'GROUP BY grp MEASURES count(DISTINCT val8)');
SELECT sift.create_projection('facts', 'bad_f4', 'GROUP BY grp MEASURES count(DISTINCT val4)');
VACUUM facts;

CREATE FUNCTION facts_same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE via_agg text; via_base text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY r::text), '''') FROM (%s) r', q) INTO via_agg;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY r::text), '''') FROM (%s) r', q) INTO via_base;
	RETURN via_agg = via_base;
END $$;

SELECT facts_same('SELECT grp, count(DISTINCT val8) FROM facts GROUP BY grp') AS facts_f8_matches;
SELECT facts_same('SELECT grp, count(DISTINCT val4) FROM facts GROUP BY grp') AS facts_f4_matches;
SELECT count(*) AS proj_count FROM sift.secondary_projections;

DROP FUNCTION items_same(text), facts_same(text);
DROP TABLE items, facts;
DROP EXTENSION pg_sift;
