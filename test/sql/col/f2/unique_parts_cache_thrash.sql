-- UNIQUE parts filter keeps a compact tombstone when over budget and skips deep copies on slab bumps.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE items (k int, v int, pad text) WITH (fillfactor = 10);
CREATE UNIQUE INDEX items_k_idx ON items USING sift_col (k);

CREATE PROCEDURE pg_temp.load_parts() LANGUAGE plpgsql AS $$
BEGIN
	FOR p IN 0..5 LOOP
		INSERT INTO items
		SELECT p * 3000 + ((g * 1999) % 3000) + 1, g, repeat(md5(g::text), 4)
		FROM generate_series(1, 3000) g;
		COMMIT;
		PERFORM sift._test_f2_slab_flush('items_k_idx', 1, NULL);
	END LOOP;
END $$;
CALL pg_temp.load_parts();
SELECT count(*) = 6 AS six_parts FROM sift.parts('items_k_idx') WHERE kind = 'immutable';

DISCARD ALL;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
SET sift.backend_cache_kb = '256kB';

BEGIN;
SELECT coalesce(pg_stat_get_xact_blocks_fetched('items'::regclass), 0) AS xact_before \gset
DO $$
BEGIN
	FOR i IN 200001..200200 LOOP
		INSERT INTO items (k, v, pad) VALUES (i, i, 'a');
	END LOOP;
END $$;
SELECT pg_stat_get_xact_blocks_fetched('items'::regclass) - :xact_before < 50000 AS no_cache_thrash;
COMMIT;

CREATE FUNCTION pg_temp.raises_dup(val int) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
	INSERT INTO items (k, v, pad) VALUES (val, val, 'a');
	RETURN false;
EXCEPTION WHEN unique_violation THEN
	RETURN true;
END $$;

SELECT pg_temp.raises_dup(1000) AS dup_part, pg_temp.raises_dup(200100) AS dup_staged;
SELECT count(*) = 18200 AS exact_rows FROM items;

RESET sift.backend_cache_kb;
DROP TABLE items;
DROP EXTENSION pg_sift_test, pg_sift;
