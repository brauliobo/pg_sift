-- Format 2.4 Lane F24-B: deterministic rejection of malformed LDEP (codec 2, spec mismatch,
-- bypass abuse) during sift.check() and incremental refresh (sift.maintain).
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pageinspect;
\ir test/common/sql/col/f2/derived.sql
SET sift.async_maintenance = off;
SET sift.on_corruption = error;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;

-- Helper: locate the first occurrence of a 4-byte magic inside a relation's pages.
CREATE FUNCTION pg_temp.find_magic(rel regclass, magic bytea, OUT blk int8, OUT off int4)
LANGUAGE plpgsql AS $$
DECLARE
	npages int8 := pg_relation_size(rel) / current_setting('block_size')::int8;
	p bytea;
	pos int4;
BEGIN
	FOR b IN 0 .. npages - 1 LOOP
		p := get_raw_page(rel::text, b);
		pos := position(magic IN p);
		IF pos > 0 THEN
			blk := b;
			off := pos - 1;
			RETURN;
		END IF;
	END LOOP;
	RAISE EXCEPTION 'magic % not found in %', magic, rel;
END $$;

CREATE TABLE dim_entities (entity_id int PRIMARY KEY, etype text NOT NULL);
CREATE TABLE dim_mappings (
	id int PRIMARY KEY,
	etype text NOT NULL,
	raw_k1 text NOT NULL,
	raw_k2 text NOT NULL,
	mapped_k1 text,
	mapped_k2 text
);
CREATE TABLE facts_ldep (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	doc jsonb NOT NULL
);

CREATE INDEX dim_entities_j ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_j ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_k ON dim_mappings (etype, raw_k1, raw_k2);

INSERT INTO dim_entities VALUES (1, 'A'), (2, 'B');
INSERT INTO dim_mappings VALUES (1, 'A', 'k1', 's0', 'out1', 'o1'), (2, 'B', 'k2', 's0', 'out2', 'o2');
INSERT INTO facts_ldep
SELECT i, 1 + (i % 2), DATE '2025-02-01',
	jsonb_build_object('items', jsonb_build_array(
		jsonb_build_object('raw_k1', CASE WHEN i % 2 = 0 THEN 'k1' ELSE 'k2' END,
			'raw_k2', 's0', 'pol', 'pos', 'score', 1.0)))
FROM generate_series(1, 128) i;
VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings, facts_ldep;

CREATE INDEX facts_ldep_col ON facts_ldep USING sift_col (event_date, entity_id, id, doc)
WITH (key_order = 'entity_id, event_date', time_slice = '1 day',
	paths = 'doc.mapped astext, doc.items[]{raw_k1 astext, raw_k2 astext, pol astext, score float8}',
	preagg = 'off', track_changes = 'ctid');

SELECT $$entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, raw_k1=raw_k1, raw_k2=raw_k2) -> (mapped_k1, mapped_k2)$$ AS lookup \gset

SET sift.format_version = '2.3';
CREATE INDEX facts_ldep_pa ON facts_ldep USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'mapped_k1, mapped_k2',
	measures = 'avg(score), count(score), per_fact',
	element_enum = 'pol', granularity = 'granule', refresh = 'manual',
	list_lookup = :'lookup');
RESET sift.format_version;

SELECT count(*) AS ldep_clean_errors FROM sift.check('facts_ldep_pa', false);

-- Trigger an entity-table change so sift.maintain must open and validate LDEP.
UPDATE dim_entities SET etype = 'B' WHERE entity_id = 1;

SELECT blk AS ldep_blk, off AS ldep_off FROM pg_temp.find_magic('facts_ldep_pa', '\x4c444550'::bytea) \gset
-- SiftLookupDepsHdr (32B): spec at +16 (key0 at +18).
-- SiftLookupDepsSlot[0] (at +32): fk_codec at +56 (+88), flags at +60 (+92).
SELECT
	get_byte(p, :ldep_off + 88) + (get_byte(p, :ldep_off + 89) << 8) AS orig_fk_codec,
	get_byte(p, :ldep_off + 18) + (get_byte(p, :ldep_off + 19) << 8) AS orig_spec_key0,
	get_byte(p, :ldep_off + 92) + (get_byte(p, :ldep_off + 93) << 8) AS orig_slot_flags
FROM (SELECT get_raw_page('facts_ldep_pa', :ldep_blk) AS p) s \gset
SELECT :orig_fk_codec AS orig_fk_codec, :orig_slot_flags AS orig_slot_flags;

-- 1a. Reject LDEP codec 2 in both sift.check and incremental refresh.
SELECT sift._test_f2_poke_sealed('facts_ldep_pa', :ldep_blk, :ldep_off + 88, 2, 2);
SELECT count(*) > 0 AS codec2_check_failed FROM sift.check('facts_ldep_pa', false);
\set VERBOSITY sqlstate
SELECT sift.maintain('facts_ldep_pa');
\set VERBOSITY terse
SELECT sift._test_f2_poke_sealed('facts_ldep_pa', :ldep_blk, :ldep_off + 88, :orig_fk_codec, 2);

-- 1b. Reject LDEP spec mismatch against owning derived-list spec during incremental refresh.
SELECT sift._test_f2_poke_sealed('facts_ldep_pa', :ldep_blk, :ldep_off + 18, :orig_spec_key0 + 1, 2);
\set VERBOSITY sqlstate
SELECT sift.maintain('facts_ldep_pa');
\set VERBOSITY terse
SELECT sift._test_f2_poke_sealed('facts_ldep_pa', :ldep_blk, :ldep_off + 18, :orig_spec_key0, 2);

-- 1c. Reject LDEP bypass short-circuit abuse on dependent slot with refs/fks.
SELECT sift._test_f2_poke_sealed('facts_ldep_pa', :ldep_blk, :ldep_off + 92, :orig_slot_flags | 1, 2);
SELECT count(*) > 0 AS bypass_abuse_check_failed FROM sift.check('facts_ldep_pa', false);
\set VERBOSITY sqlstate
SELECT sift.maintain('facts_ldep_pa');
\set VERBOSITY terse
SELECT sift._test_f2_poke_sealed('facts_ldep_pa', :ldep_blk, :ldep_off + 92, :orig_slot_flags, 2);

-- After restoring the original bytes, both check and incremental refresh succeed cleanly.
SELECT count(*) AS ldep_restored_errors FROM sift.check('facts_ldep_pa', false);
SELECT sift.maintain('facts_ldep_pa') IS NOT NULL AS ldep_restored_maintain;

DROP TABLE facts_ldep, dim_mappings, dim_entities;
DROP EXTENSION pageinspect, pg_sift_test, pg_sift;
