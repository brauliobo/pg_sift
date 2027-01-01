-- sift.check looks values of the rows of a part up in its point directory and in its skipping indexes: contents that a scan would miss a row by are a problem even under a right checksum.
SET client_min_messages = warning;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
CREATE FUNCTION damage(regclass, int, int) RETURNS text AS '$libdir/pg_sift', 'sift_test_check_rewrite' LANGUAGE C STRICT;
CREATE FUNCTION finds(index regclass, OUT problems bigint, OUT about text) LANGUAGE sql AS $$
	SELECT count(*), min(substring(detail FROM '(point directory|skipping index) of column [0-9]+ does not find row')) FROM sift.check(index) $$;

CREATE TABLE items (id int NOT NULL, code text, number bigint, long text) WITH (autovacuum_enabled = false);
INSERT INTO items SELECT i, CASE WHEN i % 11 > 0 THEN 'code-' || md5(i::text) END, i * 7919::bigint, CASE WHEN i % 5000 = 0 THEN repeat(md5(i::text), 400) ELSE md5(i::text) END
	FROM generate_series(1, 60000) i; -- 60000 rows: several granules, so the directory and the skipping indexes hold more than one entry.
VACUUM (FREEZE, ANALYZE) items;

CREATE INDEX items_point ON items USING sift_col (id) INCLUDE (code, number, long);
CREATE INDEX items_bloom ON items USING sift_col (id, code, number, long) WITH (skip_index = 'code: bloom, number: bloom, long: bloom');
CREATE INDEX items_trigram ON items USING sift_col (id, code, long) WITH (skip_index = 'code: trigram, long: trigram');
SELECT 'built' AS state, name, (finds(name::regclass)).* FROM unnest(ARRAY['items_point', 'items_bloom', 'items_trigram']) name;

SELECT damage('items_point', 9, 0);
SELECT damage('items_bloom', 10, 0);
SELECT damage('items_trigram', 10, 0);
SELECT 'damaged' AS state, name, (finds(name::regclass)).* FROM unnest(ARRAY['items_point', 'items_bloom', 'items_trigram']) name;

REINDEX TABLE items;
SELECT 'rebuilt' AS state, name, (finds(name::regclass)).* FROM unnest(ARRAY['items_point', 'items_bloom', 'items_trigram']) name;

DROP TABLE items;
DROP FUNCTION damage(regclass, int, int), finds(regclass);
