-- UNIQUE L0 slab filter stays incremental across 676-row page rotations and scales past 8,192 keys.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE items (k int, v int);
CREATE UNIQUE INDEX items_k_idx ON items USING sift_col (k);

CREATE PROCEDURE pg_temp.insert_individual(lo int, hi int) LANGUAGE plpgsql AS $$
BEGIN
	FOR i IN lo..hi LOOP
		INSERT INTO items VALUES (i, i);
		COMMIT;
	END LOOP;
END $$;

SELECT pg_stat_force_next_flush();
SELECT coalesce(heap_blks_hit + heap_blks_read, 0) AS blks_before
FROM pg_statio_user_tables WHERE relname = 'items' \gset

-- 9,000 individual committed inserts: crosses 676-row rotations, slab turnovers, and > 8,192 rows
CALL pg_temp.insert_individual(1, 9000);

SELECT pg_stat_force_next_flush();
SELECT (heap_blks_hit + heap_blks_read) - :blks_before < 8 * 9000 AS slab_filter_kept
FROM pg_statio_user_tables WHERE relname = 'items';

CREATE FUNCTION pg_temp.raises_dup(val int) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
	INSERT INTO items VALUES (val, val);
	RETURN false;
EXCEPTION WHEN unique_violation THEN
	RETURN true;
END $$;

SELECT pg_temp.raises_dup(1) AS dup_head,
	pg_temp.raises_dup(677) AS dup_rotated,
	pg_temp.raises_dup(8500) AS dup_past_8k;

SELECT count(*) = 9000 AS exact_rows FROM items;
SELECT count(*) = 0 AS verified FROM sift.check('items_k_idx', heapallindexed => true);

DROP TABLE items;
DROP EXTENSION pg_sift_test, pg_sift;
