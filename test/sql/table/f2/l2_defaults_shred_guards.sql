-- Wave L-2 F2 table defaults / paths / JSONB shredder guards:
--   1. SEC_SCHEMA_DEFAULTS total byte cap (at_limit vs over_limit)
--   2. O(C log C) paths_distinct() and O(C) map_leaves() scaling on wide schemas
--   3. JSONB shredder overflow payload + recheck parity
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;

-- 1. SEC_SCHEMA_DEFAULTS total byte cap (at_limit vs over_limit)
CREATE TABLE l2_def (id int, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO l2_def VALUES (1, 1);
SELECT sift.promote('l2_def') >= 0 AS p1;

ALTER TABLE l2_def ADD COLUMN d1 text DEFAULT repeat('a', 1500);
ALTER TABLE l2_def ADD COLUMN d2 text DEFAULT repeat('b', 1500);

SET sift.test_limits = 'defaults_total_bytes=4096';
INSERT INTO l2_def (id, v) VALUES (2, 2);
SELECT sift.promote('l2_def') >= 0 AS at_limit_promoted;

\set VERBOSITY sqlstate
ALTER TABLE l2_def ADD COLUMN d3 text DEFAULT repeat('c', 1500);
\set VERBOSITY default
RESET sift.test_limits;
ALTER TABLE l2_def ADD COLUMN d3 text DEFAULT repeat('c', 1500);
INSERT INTO l2_def (id, v) VALUES (3, 3);
SELECT id, length(d1) AS l1, length(d2) AS l2, length(d3) AS l3 FROM l2_def ORDER BY id;
SELECT count(*) AS def_errors FROM sift.check('l2_def', true);
VACUUM l2_def;
DROP TABLE l2_def;

-- 2. O(C log C) paths_distinct() & O(C) map_leaves() scaling
CREATE FUNCTION l2_paths_spec(npaths int) RETURNS text LANGUAGE sql AS $$
	SELECT string_agg(format('doc.k%s int4', g), ', ') FROM generate_series(1, npaths) g
$$;

CREATE TABLE l2_wide (id int, doc jsonb) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO l2_wide VALUES (1, '{"k1": 10, "k64": 64}');
SELECT sift.promote('l2_wide') >= 0 AS p_init;

CREATE FUNCTION l2_paths_ms(npaths int, reps int) RETURNS double precision LANGUAGE plpgsql AS $$
DECLARE
	spec text := l2_paths_spec(npaths);
	t0 timestamptz;
	i int;
BEGIN
	t0 := clock_timestamp();
	FOR i IN 1..reps LOOP
		PERFORM sift.table_set_paths('l2_wide', 'doc', spec);
	END LOOP;
	RETURN EXTRACT(EPOCH FROM (clock_timestamp() - t0)) * 1000.0;
END $$;

SELECT (t4 / GREATEST(t1, 1.0)) <= 5.5 AS paths_distinct_linear
FROM (SELECT l2_paths_ms(64, 5) AS t1, l2_paths_ms(256, 5) AS t4) s;

-- Remap old part (written before paths) with 256 leaves via map_leaves()
ALTER TABLE l2_wide ADD COLUMN extra int DEFAULT 7;
SELECT id, (doc->>'k1')::int AS k1, extra FROM l2_wide ORDER BY id;
SELECT count(*) AS wide_errors FROM sift.check('l2_wide', true);
DROP FUNCTION l2_paths_ms(int, int), l2_paths_spec(int);
DROP TABLE l2_wide;

-- 3. JSONB shredder overflow payloads (>= 4KB standalone and < 4KB packed) + recheck
CREATE TABLE l2_shr (id int, doc jsonb) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_paths('l2_shr', 'doc', 'doc.a int4, doc.b[] int4') IS NOT NULL AS shr_paths;
INSERT INTO l2_shr VALUES
	(1, '{"a": 42, "b": [1, 2]}'),
	(2, jsonb_build_object('a', repeat('z', 10000), 'b', jsonb_build_array('bad', 9))),
	(3, jsonb_build_object('a', 'small_str', 'b', jsonb_build_array(repeat('y', 5000))));
SELECT id, length(doc->>'a') AS alen, jsonb_array_length(doc->'b') AS blen FROM l2_shr ORDER BY id;
SELECT sift.promote('l2_shr') >= 0 AS shr_promoted;
SELECT count(*) FROM l2_shr WHERE (doc->>'a') LIKE 'z%' OR (doc->>'a') = 'small_str';
SELECT count(*) AS shr_errors FROM sift.check('l2_shr', true);
DROP TABLE l2_shr;

DROP EXTENSION pg_sift_test, pg_sift;
