-- CoW tree tier directory & dynamic SIFT_TIER_BATCH scaling (Format 2.0):
-- 24 eligible cold parts across 24 partitions drain faster than the old fixed
-- batch of 8 in one VACUUM pass, roundtrip identically through object storage,
-- pass sift.check, and expire cleanly under TTL.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

SELECT current_setting('data_directory') || '/sift_tier_cow_scale' AS tierdir \gset
\set mk 'cat >/dev/null && rm -rf ' :tierdir ' && mkdir -p ' :tierdir
COPY (SELECT 1) TO PROGRAM :'mk';

CREATE TABLE evs (id int8, ts timestamp NOT NULL, v int, pad text) USING sift_table;
SELECT sift.table_set_option('evs', 'key_order', 'id');
SELECT sift._test_f2_split_many('evs', 1, NULL, 23, 2000) = 23 AS split_24;

-- Insert 600 rows into each of the 24 partitions, delete 20% and VACUUM (FREEZE)
-- so compaction promotes all 24 partitions into eligible non-inline L2 parts.
INSERT INTO evs
SELECT (p * 2000) + g,
       timestamp '2020-01-01' + ((p * 1000 + g) * interval '1 hour'),
       (p + g) % 97,
       repeat(md5((p * 2000 + g)::text), 2)
FROM generate_series(0, 23) p,
     generate_series(1, 600) g;
VACUUM (FREEZE) evs;
DELETE FROM evs WHERE id % 5 = 0;
VACUUM (FREEZE) evs;
SELECT count(*) AS parts_total, min(level) AS min_lvl, max(level) AS max_lvl FROM sift.parts('evs');
SELECT md5(string_agg(id || ':' || ts || ':' || v || ':' || pad, ',' ORDER BY id)) AS truth FROM evs \gset

SELECT sift.set_tier_policy('evs', 'file://' || :'tierdir', '30 days') AS policy_set;

-- Pass 1: dynamic SIFT_TIER_BATCH scales past the legacy fixed cap of 8
VACUUM evs;
SELECT count(*) > 8 AS scaled_past_8, count(*) AS pass1_tiered FROM sift.tier_status;

-- Remaining passes drain all 24 parts into the CoW tier directory
VACUUM evs;
VACUUM evs;
SELECT count(*) AS all_tiered,
       bool_and(location LIKE 'file:///%.siftpart') AS all_located,
       bool_and(expires_at IS NULL) AS all_staying
FROM sift.tier_status;

-- Exact data roundtrip and integrity check
SELECT md5(string_agg(id || ':' || ts || ':' || v || ':' || pad, ',' ORDER BY id)) = :'truth' AS data_unchanged FROM evs;
SELECT count(*) AS problems_after_tier FROM sift.check('evs');

-- Drop a subset via TTL (updates a few entries in the CoW tree) and verify remaining data + check
SELECT sift.set_ttl('evs', 'ts', interval '30 days') AS ttl_set;
VACUUM evs;
SELECT count(*) AS remaining_rows FROM evs;
SELECT count(*) AS delete_pending, bool_and(expires_at > now()) AS all_graced FROM sift.tier_status;
SELECT count(*) AS problems_after_ttl FROM sift.check('evs');

DROP TABLE evs;
\set rm 'cat >/dev/null && rm -rf ' :tierdir
COPY (SELECT 1) TO PROGRAM :'rm';
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
