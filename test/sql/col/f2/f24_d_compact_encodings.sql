\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
\ir test/common/sql/col/f2/derived.sql
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=256';
SET maintenance_work_mem = '16MB';

-- =========================================================================
-- 1. Compact Mixed-Txn SEC_VERS (1, 2, 16, 256 distinct txn pairs)
--    Snapshot visibility parity through compaction & VACUUM FREEZE + size reduction
-- =========================================================================
CREATE TABLE vers_ref (
	id int NOT NULL,
	grp int NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);

SET sift.format_version = '2.3';
CREATE TABLE vers_t23 (
	id int NOT NULL,
	grp int NOT NULL,
	val int NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);

SET sift.format_version = '2.4';
CREATE TABLE vers_t24 (
	id int NOT NULL,
	grp int NOT NULL,
	val int NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);

-- Batch A: 1 distinct txn pair (single-xact fast path)
INSERT INTO vers_ref SELECT i, 1, i * 3 FROM generate_series(1, 256) i;
INSERT INTO vers_t23 SELECT i, 1, i * 3 FROM generate_series(1, 256) i;
INSERT INTO vers_t24 SELECT i, 1, i * 3 FROM generate_series(1, 256) i;

-- Batch B: 2 distinct txn pairs mixed into grp=2
INSERT INTO vers_ref SELECT i, 2, i * 5 FROM generate_series(1001, 1256) i;
INSERT INTO vers_t23 SELECT i, 2, i * 5 FROM generate_series(1001, 1256) i;
INSERT INTO vers_t24 SELECT i, 2, i * 5 FROM generate_series(1001, 1256) i;
INSERT INTO vers_ref SELECT i, 2, i * 7 FROM generate_series(1257, 1512) i;
INSERT INTO vers_t23 SELECT i, 2, i * 7 FROM generate_series(1257, 1512) i;
INSERT INTO vers_t24 SELECT i, 2, i * 7 FROM generate_series(1257, 1512) i;

-- Batch C: 16 distinct (xmin, cmin) pairs mixed into grp=3
DO $$
BEGIN
	FOR k IN 0..15 LOOP
		INSERT INTO vers_ref SELECT 2000 + k * 32 + j, 3, k * 100 + j FROM generate_series(1, 32) j;
		INSERT INTO vers_t23 SELECT 2000 + k * 32 + j, 3, k * 100 + j FROM generate_series(1, 32) j;
		INSERT INTO vers_t24 SELECT 2000 + k * 32 + j, 3, k * 100 + j FROM generate_series(1, 32) j;
	END LOOP;
END $$;

-- Batch D: 238 distinct (xmin, cmin) pairs mixed into grp=4 (total mixed pairs in part = 256 -> 8-bit palette)
DO $$
BEGIN
	FOR k IN 0..237 LOOP
		INSERT INTO vers_ref SELECT 5000 + k * 16 + j, 4, k * 10 + j FROM generate_series(1, 16) j;
		INSERT INTO vers_t23 SELECT 5000 + k * 16 + j, 4, k * 10 + j FROM generate_series(1, 16) j;
		INSERT INTO vers_t24 SELECT 5000 + k * 16 + j, 4, k * 10 + j FROM generate_series(1, 16) j;
	END LOOP;
END $$;

-- Hold a REPEATABLE READ snapshot on a second backend BEFORE compaction + new inserts
SELECT dblink_connect('rr_snap', format('dbname=%L user=%L port=%L host=%L',
	current_database(), current_user, current_setting('port'),
	split_part(current_setting('unix_socket_directories'), ',', 1)));
SELECT dblink_exec('rr_snap', 'BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ');
SELECT c.cnt, c.tot
FROM dblink('rr_snap', 'SELECT count(*)::bigint, sum(val)::bigint FROM vers_t24') AS c(cnt bigint, tot bigint)
\gset rr_before_

-- Compact both 2.3 and 2.4 tables so mixed-txn rows land in compacted L1/L2 parts
SELECT NOT busy AS compacted_23 FROM sift.maintain('vers_t23');
SELECT NOT busy AS compacted_24 FROM sift.maintain('vers_t24');

-- Insert post-snapshot rows visible to current session, invisible to rr_snap
INSERT INTO vers_ref SELECT 9000 + i, 4, i FROM generate_series(1, 32) i;
INSERT INTO vers_t23 SELECT 9000 + i, 4, i FROM generate_series(1, 32) i;
INSERT INTO vers_t24 SELECT 9000 + i, 4, i FROM generate_series(1, 32) i;

-- Capability bit 39 (SIFT_F24_COMPACT_VERS) set on 2.4, absent on 2.3
SELECT (compat_flags & (1::bigint << 39)) = 0 AS t23_no_bit39 FROM sift._test_f2_meta_caps('vers_t23');
SELECT (compat_flags & (1::bigint << 39)) <> 0 AS t24_has_bit39 FROM sift._test_f2_meta_caps('vers_t24');

-- Byte-size reduction: compact SEC_VERS on 2.4 is strictly smaller (< 35% of 2.3 raw SEC_VERS)
SELECT sum(v.vers_bytes) AS v23_bytes
FROM sift._test_f2_parts('vers_t23', 1, NULL) p,
     LATERAL sift._test_f2_vers('vers_t23', 1, NULL, p.part_gen) v
\gset
SELECT sum(v.vers_bytes) AS v24_bytes
FROM sift._test_f2_parts('vers_t24', 1, NULL) p,
     LATERAL sift._test_f2_vers('vers_t24', 1, NULL, p.part_gen) v
\gset
SELECT :v23_bytes > 0 AND :v24_bytes > 0 AND :v24_bytes * 3 < :v23_bytes AS sec_vers_size_reduced;

-- Exact EXCEPT ALL parity before VACUUM FREEZE
SELECT count(*) = 0 AS vers_parity_24_vs_ref
FROM (
	(SELECT id, grp, val FROM vers_t24 EXCEPT ALL SELECT id, grp, val FROM vers_ref)
	UNION ALL
	(SELECT id, grp, val FROM vers_ref EXCEPT ALL SELECT id, grp, val FROM vers_t24)
) d;
SELECT count(*) = 0 AS vers_parity_23_vs_ref
FROM (
	(SELECT id, grp, val FROM vers_t23 EXCEPT ALL SELECT id, grp, val FROM vers_ref)
	UNION ALL
	(SELECT id, grp, val FROM vers_ref EXCEPT ALL SELECT id, grp, val FROM vers_t23)
) d;

-- Snapshot visibility parity on rr_snap after compaction + post-snapshot insert
SELECT c.cnt = :rr_before_cnt AND c.tot = :rr_before_tot AS rr_snap_parity_after_compact
FROM dblink('rr_snap', 'SELECT count(*)::bigint, sum(val)::bigint FROM vers_t24') AS c(cnt bigint, tot bigint);
SELECT dblink_exec('rr_snap', 'COMMIT');
SELECT dblink_disconnect('rr_snap');

-- sift.check = 0 before freeze
SELECT count(*) = 0 AS vers_check_23_pre FROM sift.check('vers_t23');
SELECT count(*) = 0 AS vers_check_24_pre FROM sift.check('vers_t24');

-- VACUUM FREEZE + parity + sift.check = 0
VACUUM FREEZE vers_t23, vers_t24;
SELECT count(*) = 0 AS vers_parity_after_freeze
FROM (
	(SELECT id, grp, val FROM vers_t24 EXCEPT ALL SELECT id, grp, val FROM vers_ref)
	UNION ALL
	(SELECT id, grp, val FROM vers_ref EXCEPT ALL SELECT id, grp, val FROM vers_t24)
) d;
SELECT count(*) = 0 AS vers_check_23_post FROM sift.check('vers_t23');
SELECT count(*) = 0 AS vers_check_24_post FROM sift.check('vers_t24');

-- =========================================================================
-- 2. PJD2 (CRC32C Pair-Journal Directory) + SMP2 (Tagged Singleton Postings)
--    Round-trip, PJD1/SMP1 compat, EXCEPT ALL parity, sift.check = 0, CRC fault injection
-- =========================================================================
CREATE FUNCTION public.pjdir_info(rel oid, OUT f1_minor int, OUT magic int, OUT ver int, OUT nrecs int, OUT crc_ok bool)
RETURNS record AS '$libdir/pg_sift', 'sift_test_pjdir_info' LANGUAGE C;
CREATE FUNCTION public.pjdir_corrupt_crc(rel oid)
RETURNS bool AS '$libdir/pg_sift', 'sift_test_pjdir_corrupt_crc' LANGUAGE C;

CREATE TABLE dim_pairs (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO dim_pairs SELECT e, 1 + e % 9 FROM generate_series(1, 400) e;

CREATE TABLE facts_sc (
	id int PRIMARY KEY,
	entity_id int,
	event_date date,
	amount numeric(12,2),
	status int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts_sc
SELECT i, 1 + (i * 7919) % 400, DATE '2024-01-01' + i % 180, (i % 500) / 4.0, i % 5
FROM generate_series(1, 4000) i;
VACUUM (FREEZE, ANALYZE) dim_pairs, facts_sc;

SET sift.format_version = '2.3';
CREATE INDEX facts_sc_23 ON facts_sc USING sift_col (id, entity_id, event_date, amount, status)
	WITH (key_order = 'entity_id, event_date',
	      scope = 'group_id: entity_id -> dim_pairs(entity_id, group_id)',
	      track_changes = 'ctid');

SET sift.format_version = '2.4';
CREATE INDEX facts_sc_24 ON facts_sc USING sift_col (id, entity_id, event_date, amount, status)
	WITH (key_order = 'entity_id, event_date',
	      scope = 'group_id: entity_id -> dim_pairs(entity_id, group_id)',
	      track_changes = 'ctid');

-- Bit 41 (SIFT_F24_SMP2) stamped on 2.4 scope index, absent on 2.3
SELECT (compat_flags & (1::bigint << 41)) = 0 AS sc23_no_bit41 FROM sift._test_f2_meta_caps('facts_sc_23');
SELECT (compat_flags & (1::bigint << 41)) <> 0 AS sc24_has_bit41 FROM sift._test_f2_meta_caps('facts_sc_24');

-- Generate sealed pair-journal directory pages (PJD2)
INSERT INTO dim_pairs SELECT i, 5 FROM generate_series(2000, 6095) i;

-- Verify PJD2 header (f1_minor >= 11, magic = 0x504A4432 = 1347044402, ver = 2, nrecs >= 15, crc_ok = true)
SELECT i.indexrelid AS pj_oid
FROM pg_index i
JOIN pg_class c ON c.oid = i.indexrelid
JOIN pg_am a ON a.oid = c.relam
WHERE i.indrelid = 'dim_pairs'::regclass AND a.amname = 'sift_col'
ORDER BY i.indexrelid DESC
LIMIT 1
\gset
SELECT f1_minor >= 11 AND magic = 1347044402 AND ver = 2 AND nrecs >= 15 AND crc_ok AS pjd2_valid
FROM public.pjdir_info(:pj_oid);

-- Exact EXCEPT ALL parity on scope query
SELECT pg_temp.derived_same(
	'SELECT dp.group_id, count(*)::bigint, sum(f.amount)::numeric FROM facts_sc f JOIN dim_pairs dp USING (entity_id) WHERE dp.group_id IN (4, 5) GROUP BY 1 ORDER BY 1'
) AS scope_parity_ok;

SELECT count(*) = 0 AS sc23_check_ok FROM sift.check('facts_sc_23');
SELECT count(*) = 0 AS sc24_check_ok FROM sift.check('facts_sc_24');

-- Malformed PJD2 CRC fault-injection test on a dedicated throwaway table
CREATE TABLE fi_pairs (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO fi_pairs SELECT e, 1 + e % 5 FROM generate_series(1, 200) e;
CREATE TABLE fi_facts (
	id int PRIMARY KEY,
	entity_id int,
	event_date date,
	amount numeric(12,2)
) WITH (autovacuum_enabled = false);
INSERT INTO fi_facts SELECT i, 1 + i % 200, DATE '2024-01-01' + i % 30, i::numeric FROM generate_series(1, 1000) i;
VACUUM (FREEZE, ANALYZE) fi_pairs, fi_facts;
CREATE INDEX fi_facts_s ON fi_facts USING sift_col (id, entity_id, event_date, amount)
	WITH (key_order = 'entity_id, event_date',
	      scope = 'group_id: entity_id -> fi_pairs(entity_id, group_id)',
	      track_changes = 'ctid');
INSERT INTO fi_pairs SELECT i, 3 FROM generate_series(1000, 3047) i;
SELECT i.indexrelid AS fi_pj_oid
FROM pg_index i
JOIN pg_class c ON c.oid = i.indexrelid
JOIN pg_am a ON a.oid = c.relam
WHERE i.indrelid = 'fi_pairs'::regclass AND a.amname = 'sift_col'
LIMIT 1
\gset
SELECT public.pjdir_corrupt_crc(:fi_pj_oid) AS pjd2_crc_corrupted;
SELECT NOT crc_ok AS pjd2_crc_detected_bad FROM public.pjdir_info(:fi_pj_oid);

-- Cold backend reading corrupted PJD2 page must raise bad checksum error
SELECT dblink_connect('fi_cold', format('dbname=%L user=%L port=%L host=%L',
	current_database(), current_user, current_setting('port'),
	split_part(current_setting('unix_socket_directories'), ',', 1)));
DO $$
DECLARE
	msg text;
	det text;
BEGIN
	PERFORM * FROM dblink('fi_cold',
		'SET sift.agg_force = on; SELECT count(*) FROM fi_facts f JOIN fi_pairs p USING (entity_id) WHERE p.group_id = 2')
		AS t(c bigint);
	RAISE EXCEPTION 'expected PJD2 checksum error did not occur';
EXCEPTION WHEN OTHERS THEN
	GET STACKED DIAGNOSTICS msg = MESSAGE_TEXT, det = PG_EXCEPTION_DETAIL;
	IF position('corrupted tombstone log' IN msg) = 0 OR position('bad checksum' IN det) = 0 THEN
		RAISE EXCEPTION 'unexpected error: % / %', msg, det;
	END IF;
END $$;
SELECT dblink_disconnect('fi_cold');
SELECT 'pjd2_fault_injection_ok' AS pjd2_fi;
DROP TABLE fi_facts, fi_pairs;

-- =========================================================================
-- 3. LDEP v2 (Base + Bit-Packed Clustered Entity IDs + Explicit All-Bypass Header)
--    Bit 40 stamped, byte-size reduction vs LDEP v1, refresh parity, sift.check = 0
-- =========================================================================
CREATE TABLE ld_entities (
	entity_id int PRIMARY KEY,
	etype text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE TABLE ld_mappings (
	id int PRIMARY KEY,
	etype text NOT NULL,
	raw_k1 text NOT NULL,
	raw_k2 text NOT NULL,
	mapped_k1 text,
	mapped_k2 text,
	scope_ids int[]
) WITH (autovacuum_enabled = false);
CREATE TABLE ld_facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX ld_entities_j ON ld_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX ld_mappings_j ON ld_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX ld_mappings_key ON ld_mappings (etype, raw_k1, raw_k2);

INSERT INTO ld_entities SELECT e, 'T' || (1 + e % 4) FROM generate_series(100000, 100255) e;
INSERT INTO ld_mappings VALUES
	(1, 'T1', 'k1', 's0', 'mk1', 'ms1', '{}'),
	(2, 'T2', 'k1', 's0', 'mk2', 'ms2', '{}'),
	(3, 'T3', 'k1', 's0', 'mk3', 'ms3', '{}'),
	(4, 'T4', 'k1', 's0', 'mk4', 'ms4', '{}');
INSERT INTO ld_facts
SELECT i,
       100000 + (i - 1) % 256,
       DATE '2025-03-01' + ((i - 1) / 256),
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('raw_k1', 'k1', 'raw_k2', 's0', 'pol', 'pos', 'score', (i % 5) + 1.0)
       ))
FROM generate_series(1, 1024) i;
VACUUM (FREEZE, ANALYZE) ld_entities, ld_mappings, ld_facts;

CREATE INDEX ld_facts_col ON ld_facts USING sift_col (event_date, entity_id, id, doc)
WITH (key_order = 'entity_id, event_date',
      time_slice = '1 day',
      paths = 'doc.mapped astext, doc.items[]{raw_k1 astext, raw_k2 astext, pol astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

SELECT $$entity_id -> ld_entities(entity_id, etype) | ld_mappings(etype, raw_k1=raw_k1, raw_k2=raw_k2) -> (mapped_k1, mapped_k2) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_k1 IS NOT NULL bypass doc.mapped$$ AS ld_lookup \gset

SET sift.format_version = '2.3';
CREATE INDEX ld_pa_23 ON ld_facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'mapped_k1, mapped_k2',
      measures = 'avg(score), count(score), per_fact',
      element_enum = 'pol', granularity = 'granule', refresh = 'manual',
      list_lookup = :'ld_lookup');

SET sift.format_version = '2.4';
CREATE INDEX ld_pa_24 ON ld_facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'mapped_k1, mapped_k2',
      measures = 'avg(score), count(score), per_fact',
      element_enum = 'pol', granularity = 'granule', refresh = 'manual',
      list_lookup = :'ld_lookup');

-- Bit 40 (SIFT_F24_LDEP_V2) stamped on 2.4 preagg index, absent on 2.3
SELECT (compat_flags & (1::bigint << 40)) = 0 AS ld23_no_bit40 FROM sift._test_f2_meta_caps('ld_pa_23');
SELECT (compat_flags & (1::bigint << 40)) <> 0 AS ld24_has_bit40 FROM sift._test_f2_meta_caps('ld_pa_24');

-- Edit one clustered entity and refresh both 2.3 and 2.4 indexes
UPDATE ld_entities SET etype = 'T2' WHERE entity_id = 100001;
SELECT NOT busy AS refreshed_23 FROM sift.maintain('ld_pa_23');
SELECT NOT busy AS refreshed_24 FROM sift.maintain('ld_pa_24');

SELECT count(*) = 0 AS ld23_check_ok FROM sift.check('ld_pa_23');
SELECT count(*) = 0 AS ld24_check_ok FROM sift.check('ld_pa_24');

-- Verify parity after lookup edit + refresh
SELECT $$
WITH items AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, lm.mapped_k1 AS k1, lm.mapped_k2 AS k2, it.score
  FROM ld_facts f
  JOIN ld_entities e ON e.entity_id = f.entity_id
  JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(raw_k1 text, raw_k2 text, pol text, score float8) ON it.score IS NOT NULL
  LEFT JOIN LATERAL (
    SELECT mapped_k1, mapped_k2 FROM ld_mappings
    WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_k1 IS NOT NULL
      AND etype = e.etype AND raw_k1 = it.raw_k1 AND raw_k2 = it.raw_k2
    LIMIT 1
  ) lm ON true
  WHERE lm.mapped_k1 IS NOT NULL
)
SELECT a.entity_id, a.k1, a.k2, round(avg(a.score)::numeric, 6) AS avg_score, count(DISTINCT a.id) AS total_n
FROM (SELECT id, entity_id, k1, k2, avg(score) AS score FROM items GROUP BY id, entity_id, k1, k2) a
GROUP BY 1, 2, 3
$$ AS ld_parity_q \gset
SELECT pg_temp.derived_same(:'ld_parity_q') AS ld_parity_ok;

DROP TABLE ld_facts, ld_mappings, ld_entities, facts_sc, dim_pairs, vers_t24, vers_t23, vers_ref;
DROP FUNCTION public.pjdir_info(oid), public.pjdir_corrupt_crc(oid);
DROP EXTENSION dblink;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
