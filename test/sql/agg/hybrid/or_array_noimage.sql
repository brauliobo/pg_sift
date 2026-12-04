-- Sift Hybrid Scan answers the rows of a union of a text match and a structured qual (Union of matches) from the stored columns where the index keeps them. An array column whose
-- index lists its elements (paths) keeps no image of an ordinary array (array_images left out, SIFT_COLD_NOIMAGE): the leaf of the array is NULL there, so the array comes from the heap,
-- never as NULL. Every row is compared with the plan the hybrid node refuses (a volatile qual).
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE ha (id int PRIMARY KEY, amount int NOT NULL, tags int4[], body text NOT NULL) WITH (autovacuum_enabled = off);
INSERT INTO ha SELECT i, i % 100, CASE WHEN i % 9 = 0 THEN '{}' ELSE ARRAY[i, i + 1] END, CASE WHEN i % 50 = 7 THEN 'rare ' ELSE '' END || 'common tok' || i % 11
FROM generate_series(1, 40000) i;
CREATE INDEX ha_text ON ha USING sift (body);
CREATE INDEX ha_col ON ha USING sift_col (id, amount, tags) WITH (paths = 'tags[] int4', array_lengths = on);
VACUUM (FREEZE, ANALYZE) ha;
RESET client_min_messages;
SET enable_nestloop = off;
SET enable_bitmapscan = off;
SET effective_cache_size = '8kB';
EXPLAIN (COSTS OFF) SELECT id, tags FROM ha WHERE body @@> 'rare' OR amount = 3;
SELECT count(*), count(tags), sum(cardinality(tags)), sum(tags[1]) FROM (SELECT id, tags FROM ha WHERE body @@> 'rare' OR amount = 3 OFFSET 0) s;
SELECT count(*), count(tags), sum(cardinality(tags)), sum(tags[1]) FROM (SELECT id, tags FROM ha WHERE (body @@> 'rare' OR amount = 3) AND random() >= 0 OFFSET 0) s;
DROP TABLE ha;
