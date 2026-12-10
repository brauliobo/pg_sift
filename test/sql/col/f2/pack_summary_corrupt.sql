-- A resealed directory root cannot hide two packing candidates.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pageinspect;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.on_corruption = error;
SET client_min_messages = warning;
\pset format unaligned
\set VERBOSITY terse

CREATE PROCEDURE pg_temp.pack_fixture(name text) LANGUAGE plpgsql AS $$
DECLARE
	p record;
	idx regclass;
BEGIN
	EXECUTE format('CREATE TABLE %I (id bigint, label text, v bigint, tag bigint)', name);
	EXECUTE format('CREATE INDEX %I ON %I USING sift_col (id, label, v, tag) WITH (key_order = %L)', name || '_idx', name, 'id');
	idx := (name || '_idx')::regclass;
	PERFORM sift._test_f2_split_many(idx, 1, NULL, 63, 1000);
	EXECUTE format('INSERT INTO %I SELECT g, g::text, g, 1 FROM generate_series(1, 1040) g WHERE g <= 40 OR g > 1000', name);
	COMMIT;
	FOR p IN SELECT part_id, key_lo FROM sift._test_f2_partitions(idx) WHERE part_id <= 2 LOOP
		PERFORM sift._test_f2_slab_flush(idx, p.part_id, p.key_lo);
	END LOOP;
	COMMIT;
	FOR p IN SELECT part_id, key_lo FROM sift._test_f2_partitions(idx) WHERE part_id <= 2 LOOP
		PERFORM sift._test_f2_compact(idx, p.part_id, p.key_lo,
			(SELECT array_agg(part_gen) FROM sift._test_f2_parts(idx, p.part_id, p.key_lo)));
	END LOOP;
	COMMIT;
END $$;

CALL pg_temp.pack_fixture('pack_control');
CALL pg_temp.pack_fixture('pack_fault');
SELECT count(*) AS control_check_errors FROM sift.check('pack_control_idx', false);
SELECT sift._test_f2_pack_tails('pack_control_idx') AS control_packed;
SELECT partdir_level FROM sift._test_f2_meta('pack_fault_idx');

-- Read SiftColMetaPageData.partdir_root_blk at offset 88, then change the first interior key's pack_count at offset 52.
SELECT sum(get_byte(page, 88 + i)::bigint << (8 * i)) AS root
FROM (SELECT get_raw_page('pack_fault_idx', 0) AS page) m, generate_series(0, 3) i \gset
SELECT get_byte(get_raw_page('pack_fault_idx', :root), 52) AS original_count_low_byte;
SELECT sift._test_f2_poke_sealed('pack_fault_idx', :root, 52, 4294967293, 4);
SELECT regexp_replace(detail, '^Block [0-9]+:', 'Block N:') AS detail FROM sift.check('pack_fault_idx', false);
\set VERBOSITY sqlstate
SELECT sift._test_f2_pack_tails('pack_fault_idx') AS fault_packed;
\set VERBOSITY terse

-- A matching page total still disagrees with the child directory.
SELECT sift._test_f2_poke_sealed('pack_fault_idx', :root, 36, 1, 4);
SELECT regexp_replace(detail, '[0-9]+', 'N', 'g') AS detail FROM sift.check('pack_fault_idx', false);

DROP TABLE pack_control, pack_fault;
DROP EXTENSION pageinspect, pg_sift_test, pg_sift;
