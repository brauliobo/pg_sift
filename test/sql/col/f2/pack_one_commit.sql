-- The step that packs tiny parts swaps the descriptors of the parts of one partition in one commit of the manifest, not in one for each part: sixteen tiny parts of level 1 take at most two.
-- requires: build col
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;

CREATE TABLE pk (v int);
CREATE INDEX pk_idx ON pk USING sift_store_test (v);
SELECT sift._test_f2_init('pk_idx') IS NOT NULL AS init;
SELECT count(sift._test_f2_add_part('pk_idx', 1, NULL, 8, 1000 + 100 * g, g * 100, 0, 1)) AS parts FROM generate_series(1, 16) g;
SELECT count(*) AS pages, bool_and(inline) AS inline
FROM (SELECT DISTINCT i.header_blk, i.inline FROM sift._test_f2_partitions('pk_idx') p, LATERAL sift._test_f2_pack_info('pk_idx', p.part_id, p.key_lo) i) q;
SELECT manifest_version AS before FROM sift._test_f2_meta('pk_idx') \gset

SELECT sift._test_f2_pack_tails('pk_idx') AS packed;
SELECT manifest_version - :before <= 2 AS commits_at_most_two FROM sift._test_f2_meta('pk_idx');
SELECT count(DISTINCT i.header_blk) AS pages, bool_and(i.packed) AS packed
FROM sift._test_f2_partitions('pk_idx') p, LATERAL sift._test_f2_pack_info('pk_idx', p.part_id, p.key_lo) i;
SELECT sift._test_f2_check('pk_idx') ~ '^parts=16 ' AS consistent;
SELECT sift._test_f2_pack_tails('pk_idx') AS packed_again;

DROP TABLE pk;

\pset format unaligned
CREATE TABLE facts (id bigint, label text, value_num bigint, set_id bigint);
CREATE INDEX facts_idx ON facts USING sift_col (id, label, value_num, set_id) WITH (key_cut = 'id');
SELECT count(sift._test_f2_add_part('facts_idx', 1, NULL, 8, 100 * g, 100 * g + 1, 0, 1)) AS parts
FROM generate_series(0, 269) g;
SELECT sift._test_f2_delete('facts_idx', 1, NULL, 26901, 3, 64, 0);
DISCARD ALL;
SET client_min_messages = warning;
SELECT sift._test_f2_pin_scale('facts_idx', 26903) AS matching_rows;
SELECT count(*) = 270 AS pins_resident FROM pg_backend_memory_contexts WHERE name = 'sift cache f2 part pin';
SET sift.backend_cache_kb = 64;
SELECT count(*) < 256 AS budget_evicts_pins FROM pg_backend_memory_contexts WHERE name = 'sift cache f2 part pin';
RESET sift.backend_cache_kb;
DROP TABLE facts;

CREATE TABLE dim_a (id bigint, label text, label_b text);
INSERT INTO dim_a
SELECT g, (ARRAY['aa', 'bb', 'cc'])[1 + g % 3], (ARRAY['dd', 'ee'])[1 + g % 2] FROM generate_series(1, 128) g;
CREATE INDEX dim_a_idx ON dim_a USING sift_col (id, label, label_b) WITH (key_order = 'id');
SELECT sift._test_f2_pin_codec('dim_a_idx', 0) AS lazy_strings;
DROP TABLE dim_a;
RESET client_min_messages;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
