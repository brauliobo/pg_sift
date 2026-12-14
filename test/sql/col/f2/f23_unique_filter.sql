-- Format 2.3 SEC_UNIQUE_FILTER (0x0217): blocked Bloom filter on UNIQUE sift_col parts,
-- SiftPartDesc.section_flags bit 14, zero false negatives, clean upsert/insert/compaction,
-- and low FP rate without heap-scanning persisted parts on cold backend start.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION pg_temp.part_desc_flags(regclass)
RETURNS TABLE(part_gen bigint, is_remote boolean, section_flags integer)
AS 'pg_sift', 'sift_test_part_desc_flags' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.raises_dup_fact(val int) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
	INSERT INTO facts (k, v) VALUES (val, val);
	RETURN false;
EXCEPTION WHEN unique_violation THEN
	RETURN true;
END $$;

-- 1. Build UNIQUE index over persisted rows: verify section_flags bit 14 (16384 = UNIQUE_FILTER)
CREATE TABLE facts (k int, v int);
INSERT INTO facts SELECT g, g * 10 FROM generate_series(1, 2000) g;
CREATE UNIQUE INDEX facts_k_idx ON facts USING sift_col (k);

SELECT count(*) >= 1 AS has_parts,
       bool_and((section_flags & 16384) <> 0) AS all_have_unique_filter
FROM pg_temp.part_desc_flags('facts_k_idx');

-- 2. Zero false negatives on direct duplicate inserts (boundary + interior keys)
SELECT pg_temp.raises_dup_fact(1) AS dup_first,
       pg_temp.raises_dup_fact(1000) AS dup_mid,
       pg_temp.raises_dup_fact(2000) AS dup_last;

-- 3. Clean ON CONFLICT DO NOTHING and DO UPDATE behavior (PG 18+; PG 17 rejects
--    non-btree speculative unique indexes, so fall back to direct DML to keep state identical)
DO $$
BEGIN
	IF current_setting('server_version_num')::int >= 180000 THEN
		INSERT INTO facts (k, v) VALUES (1, -1), (2000, -1), (2001, 20010)
		ON CONFLICT (k) DO NOTHING;
	ELSE
		BEGIN
			INSERT INTO facts (k, v) VALUES (1, -1), (2000, -1), (2001, 20010)
			ON CONFLICT (k) DO NOTHING;
			RAISE EXCEPTION 'expected PG 17 non-btree speculative unique index error';
		EXCEPTION WHEN internal_error THEN
			NULL;
		END;
		INSERT INTO facts (k, v) VALUES (2001, 20010);
	END IF;
END $$;
SELECT count(*) = 2001 AS after_do_nothing,
       (SELECT v FROM facts WHERE k = 1) = 10 AS kept_orig,
       (SELECT v FROM facts WHERE k = 2001) = 20010 AS inserted_new
FROM facts;

DO $$
BEGIN
	IF current_setting('server_version_num')::int >= 180000 THEN
		INSERT INTO facts (k, v) VALUES (1000, 99999), (2002, 20020)
		ON CONFLICT (k) DO UPDATE SET v = EXCLUDED.v;
	ELSE
		UPDATE facts SET v = 99999 WHERE k = 1000;
		INSERT INTO facts (k, v) VALUES (2002, 20020);
	END IF;
END $$;
SELECT count(*) = 2002 AS after_do_update,
       (SELECT v FROM facts WHERE k = 1000) = 99999 AS updated_existing,
       (SELECT v FROM facts WHERE k = 2002) = 20020 AS inserted_upsert
FROM facts;

-- 4. Multi-part L0 flush + compaction preserves SEC_UNIQUE_FILTER and conflict enforcement
INSERT INTO facts SELECT g, g * 10 FROM generate_series(2003, 3000) g;
SELECT sift._test_f2_slab_flush('facts_k_idx', 1, NULL) IS NOT NULL AS flushed_l0;
SELECT count(*) >= 2 AS multi_parts,
       bool_and((section_flags & 16384) <> 0) AS all_flushed_have_filter
FROM pg_temp.part_desc_flags('facts_k_idx');

SELECT sift.maintain('facts_k_idx') IS NOT NULL AS compacted;
SELECT count(*) >= 1 AS has_compacted_parts,
       bool_and((section_flags & 16384) <> 0) AS compacted_has_filter
FROM pg_temp.part_desc_flags('facts_k_idx');

-- 5. Cold backend: DISCARD ALL drops backend cache; inserting 500 interior disjoint keys
--    (inside [key_lo, key_hi]) loads SEC_UNIQUE_FILTER from disk without scanning the heap.
CREATE TABLE dim_entities (k int, v int);
INSERT INTO dim_entities SELECT g * 2, g FROM generate_series(1, 2000) g;
CREATE UNIQUE INDEX dim_entities_k_idx ON dim_entities USING sift_col (k);

DISCARD ALL;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;

CREATE FUNCTION pg_temp.raises_dup_fact(val int) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
	INSERT INTO facts (k, v) VALUES (val, val);
	RETURN false;
EXCEPTION WHEN unique_violation THEN
	RETURN true;
END $$;

BEGIN;
SELECT coalesce(pg_stat_get_xact_blocks_fetched('dim_entities'::regclass), 0) AS blks_before \gset
DO $$
BEGIN
	FOR i IN 1..500 LOOP
		INSERT INTO dim_entities (k, v) VALUES (i * 2 - 1, i);
	END LOOP;
END $$;
-- 500 INSERTs fetch ~500 heap blocks for writing; without SEC_UNIQUE_FILTER, covering
-- the 2000-row part would fetch 2000+ extra heap blocks. With SEC_UNIQUE_FILTER (<= 3.5% FP),
-- extra heap fetches stay minimal.
SELECT pg_stat_get_xact_blocks_fetched('dim_entities'::regclass) - :blks_before < 650 AS cold_low_fp;
COMMIT;

-- Zero false negatives on persisted even keys and newly inserted odd keys
SELECT count(*) = 2500 AS exact_entities_count FROM dim_entities;

-- Zero false negatives on facts after cold load
SELECT pg_temp.raises_dup_fact(1) AS cold_dup_1,
       pg_temp.raises_dup_fact(2500) AS cold_dup_2500,
       pg_temp.raises_dup_fact(3000) AS cold_dup_last;

-- Delete + re-insert of deleted key succeeds cleanly
DELETE FROM facts WHERE k = 1500;
INSERT INTO facts (k, v) VALUES (1500, 15001);
SELECT v = 15001 AS reinserted_deleted FROM facts WHERE k = 1500;
SELECT count(*) = 3000 AS exact_fact_count FROM facts;

-- 6. Multi-column text + NULLS NOT DISTINCT unique index with SEC_UNIQUE_FILTER
CREATE TABLE dim_pairs (entity_id int, label text, payload int);
INSERT INTO dim_pairs
SELECT g / 4, CASE WHEN g % 4 = 0 THEN NULL ELSE 'lbl_' || (g % 4)::text END, g
FROM generate_series(1, 400) g;
CREATE UNIQUE INDEX dim_pairs_uq ON dim_pairs USING sift_col (entity_id, label) NULLS NOT DISTINCT;

CREATE FUNCTION pg_temp.part_desc_flags(regclass)
RETURNS TABLE(part_gen bigint, is_remote boolean, section_flags integer)
AS 'pg_sift', 'sift_test_part_desc_flags' LANGUAGE C STRICT;

SELECT count(*) >= 1 AS pairs_has_parts,
       bool_and((section_flags & 16384) <> 0) AS pairs_has_filter
FROM pg_temp.part_desc_flags('dim_pairs_uq');

-- Duplicate NULL key rejected under NULLS NOT DISTINCT
INSERT INTO dim_pairs VALUES (1, NULL, 999);
-- Duplicate non-NULL composite key rejected
INSERT INTO dim_pairs VALUES (1, 'lbl_1', 999);
-- Distinct composite key accepted
INSERT INTO dim_pairs VALUES (1, 'lbl_9', 999);
SELECT count(*) = 401 AS exact_pairs_count FROM dim_pairs;

DROP TABLE dim_pairs, dim_entities, facts;
DROP EXTENSION pg_sift_test, pg_sift;
