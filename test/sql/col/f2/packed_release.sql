CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.enable_agg = off;
SET client_min_messages = warning;
\pset format unaligned
CREATE TABLE readings (id bigint, label text, v bigint, tag bigint);
CREATE TABLE reference_rows (LIKE readings);
CREATE INDEX readings_idx ON readings USING sift_col (id, label, v, tag) WITH (key_order = 'id');
SELECT sift._test_f2_split_many('readings_idx', 1, NULL, 7, 1000) = 7 AS split;
DO $$
BEGIN
	FOR batch IN 0..1 LOOP
		INSERT INTO reference_rows
		SELECT j * 1000 + batch * 100 + k, 'item', k, batch
		FROM generate_series(0, 7) j, generate_series(1, 8) k;
		INSERT INTO readings SELECT * FROM reference_rows WHERE tag = batch;
		COMMIT;
		PERFORM sift._test_f2_slab_flush('readings_idx', part_id, key_lo) FROM sift._test_f2_partitions('readings_idx');
		PERFORM sift._test_f2_compact('readings_idx', e.part_id, e.key_lo, ARRAY[d.part_gen])
		FROM sift._test_f2_partitions('readings_idx') e,
		     LATERAL sift._test_f2_parts('readings_idx', e.part_id, e.key_lo) d WHERE d.level = 0;
		COMMIT;
	END LOOP;
END
$$;
SELECT publications AS prior FROM sift._test_f2_pack_stats() \gset
SET sift.test_limits = 'owner_run=4';
SELECT sift._test_f2_pack_tails('readings_idx') = 16 AS packed;
RESET sift.test_limits;
SELECT NOT EXISTS (SELECT FROM sift.check('readings_idx', true)) AS live_slots;
CREATE TEMP TABLE targets AS
SELECT e.part_id, e.key_lo, array_agg(i.part_gen) AS gens, array_agg(i.header_blk) AS blocks
FROM sift._test_f2_partitions('readings_idx') e,
     LATERAL sift._test_f2_pack_info('readings_idx', e.part_id, e.key_lo) i
WHERE i.packed GROUP BY 1, 2 HAVING count(*) = 2;
SELECT count(*) = 16 AND count(DISTINCT blk) = 2 AS shared FROM targets, unnest(blocks) blk;
SELECT publications - :prior = 1 AS joint_publication FROM sift._test_f2_pack_stats();
SET enable_seqscan = off;
CREATE TEMP VIEW differences AS
(SELECT * FROM readings WHERE id > 0 EXCEPT ALL TABLE reference_rows)
UNION ALL (TABLE reference_rows EXCEPT ALL SELECT * FROM readings WHERE id > 0);
SET sift.test_limits = 'fsm_release_batch=2';
DO $$
BEGIN
	SET LOCAL sift.test_dsm_fail = 'manifest_held';
	PERFORM sift._test_f2_compact('readings_idx', part_id, key_lo, gens) FROM targets WHERE part_id = 1;
	RAISE EXCEPTION 'expected publication failure';
EXCEPTION WHEN disk_full THEN
	NULL;
END
$$;
SELECT NOT EXISTS (TABLE differences) AS aborted_rows;
SELECT sift._test_f2_partlist_reads() AS before \gset
SELECT done FROM targets t, LATERAL sift._test_f2_compact('readings_idx', t.part_id, t.key_lo, t.gens) WHERE t.part_id = 1;
SELECT sift._test_f2_partlist_reads() - :before <= 3 AS local_lists;
RESET sift.test_limits;
SELECT NOT EXISTS (TABLE differences) AS shared_rows;
SELECT count(*) = 7 AND bool_and(done) AS done FROM targets t,
     LATERAL sift._test_f2_compact('readings_idx', t.part_id, t.key_lo, t.gens) WHERE t.part_id > 1;
SELECT NOT EXISTS (TABLE differences) AS released_rows;
SELECT NOT EXISTS (SELECT FROM sift.check('readings_idx', true)) AS consistent;
SELECT phase_id, bool_and(backend_visits > 0) AS visited FROM sift._test_phases()
WHERE phase_id IN ('col.pack.publish', 'core.manifest.inspect', 'core.manifest.ownership', 'core.manifest.retire')
GROUP BY phase_id ORDER BY phase_id;
DROP VIEW differences;
DROP TABLE targets, readings, reference_rows;
DROP EXTENSION pg_sift_test, pg_sift;
