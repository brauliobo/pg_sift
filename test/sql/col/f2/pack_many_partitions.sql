-- Packing underfilled packed tails across P=128 partitions stays O(P) without O(P^2) manifest scans.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE items (id bigint, label text, value_num bigint, set_id bigint);
CREATE INDEX items_idx ON items USING sift_col (id, label, value_num, set_id) WITH (key_order = 'id');
SELECT sift._test_f2_split_many('items_idx', 1, NULL, 127, 1000) = 127 AS split_128;

\o /dev/null
SELECT sift._test_f2_add_part('items_idx', part_id, key_lo, 40, coalesce(key_lo, 0) + 10, part_id * 1000, 0, 1)
FROM sift._test_f2_partitions('items_idx');
SELECT sift._test_f2_add_part('items_idx', part_id, key_lo, 40, coalesce(key_lo, 0) + 100, part_id * 1000 + 200, 0, 1)
FROM sift._test_f2_partitions('items_idx');
SELECT sift._test_f2_add_part('items_idx', part_id, key_lo, 40, coalesce(key_lo, 0) + 200, part_id * 1000 + 400, 0, 1)
FROM sift._test_f2_partitions('items_idx');
\o

SELECT sift._test_f2_pack_tails('items_idx') BETWEEN 383 AND 384 AS initially_packed;

\o /dev/null
SELECT format('SELECT done FROM sift._test_f2_compact(''items_idx'', %s, %s, ARRAY[%s, %s]::int8[])', p.part_id, coalesce(p.key_lo::text, 'NULL'), g1, g2)
FROM sift._test_f2_partitions('items_idx') p,
LATERAL (SELECT (array_agg(part_gen ORDER BY part_gen))[1] AS g1, (array_agg(part_gen ORDER BY part_gen))[2] AS g2
		 FROM sift._test_f2_parts('items_idx', p.part_id, p.key_lo)) x \gexec
\o

SELECT pg_stat_force_next_flush();
SELECT coalesce(idx_blks_hit + idx_blks_read, 0) AS idx_before
FROM pg_statio_user_indexes WHERE indexrelname = 'items_idx' \gset

SELECT sift._test_f2_pack_tails('items_idx') > 0 AS repacked;

SELECT pg_stat_force_next_flush();
SELECT (idx_blks_hit + idx_blks_read) - :idx_before < 40 * 128 AS index_hits_linear
FROM pg_statio_user_indexes WHERE indexrelname = 'items_idx';

SELECT sift.col_maintain('items_idx') IS NOT NULL AS maintained;
SELECT 'verified' AS status FROM (SELECT sift.col_verify('items_idx')) v;

\pset format unaligned
SELECT sift._test_f2_add_part('items_idx', 1, NULL, 8, 500, 2000, 0, 1) IS NOT NULL AS unpacked;
SELECT sift._test_f2_pack_drain('items_idx') AS published;
\pset format aligned
DROP TABLE items;

SET maintenance_work_mem = '8MB';
SET work_mem = '4MB';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.enable_agg = off;

CREATE TEMP TABLE release_work (
	fmt text, partitions int, requests bigint, pages bigint, descriptors bigint,
	probes bigint, reads bigint, writes bigint, retired bigint, locked_pages bigint,
	traffic bigint, wal_bytes bigint, peak bigint
);
CREATE PROCEDURE pg_temp.measure_release(n int) LANGUAGE plpgsql AS $$
DECLARE
	p record;
	fmt text;
	reads bigint;
	initial record;
	final record;
	touched bigint;
	shared bigint;
	released bigint;
	completed int := 0;
BEGIN
	CREATE TABLE release_items (id bigint, label text, v bigint, tag bigint) WITH (autovacuum_enabled = false);
	CREATE INDEX release_idx ON release_items USING sift_col (id, label, v, tag) WITH (key_order = 'id');
	SELECT format_major || '.' || format_minor INTO fmt FROM sift._test_f2_meta_caps('release_idx');
	IF (SELECT (compat_flags & (1 << 23)) = 0 FROM sift._test_f2_meta_caps('release_idx'))
		OR fmt <> current_setting('sift.format_version') OR sift._test_f2_split_many('release_idx', 1, NULL, n - 1, 1000) <> n - 1 THEN
		RAISE EXCEPTION 'unexpected format or partition count';
	END IF;
	FOR batch IN 0..2 LOOP
		INSERT INTO release_items
		SELECT j * 1000 + batch * 100 + k, 'item', k, batch
		FROM generate_series(0, n - 1) j, generate_series(1, 8) k;
		COMMIT;
		PERFORM sift._test_f2_slab_flush('release_idx', part_id, key_lo) FROM sift._test_f2_partitions('release_idx');
		PERFORM sift._test_f2_compact('release_idx', e.part_id, e.key_lo, ARRAY[d.part_gen])
		FROM sift._test_f2_partitions('release_idx') e,
		     LATERAL sift._test_f2_parts('release_idx', e.part_id, e.key_lo) d WHERE d.level = 0;
		COMMIT;
	END LOOP;
	CREATE TEMP TABLE twin AS TABLE release_items;
	IF sift._test_f2_pack_tails('release_idx') <> 3 * n THEN
		RAISE EXCEPTION 'expected three packed parts per partition';
	END IF;
	CREATE TEMP TABLE packed AS
	SELECT e.part_id, e.key_lo, i.part_gen, i.header_blk, i.slot
	FROM sift._test_f2_partitions('release_idx') e,
	     LATERAL sift._test_f2_pack_info('release_idx', e.part_id, e.key_lo) i WHERE i.packed;
	CREATE TEMP TABLE targets AS
	SELECT part_id, key_lo, array_agg(part_gen ORDER BY part_gen) AS gens
	FROM packed GROUP BY 1, 2 HAVING count(*) = 3;
	IF (SELECT count(*) FROM targets) <> n OR (SELECT count(DISTINCT (header_blk, slot)) FROM packed) <> 3 * n
		OR NOT EXISTS (SELECT FROM packed GROUP BY header_blk HAVING count(DISTINCT part_id) > 1) THEN
		RAISE EXCEPTION 'invalid shared page geometry';
	END IF;
	SELECT count(DISTINCT header_blk), count(DISTINCT (part_id, header_blk)) FILTER (WHERE part_gen = ANY(gens[1:2]))
	INTO shared, touched FROM packed JOIN targets USING (part_id);
	SELECT count(*) INTO released FROM (
		SELECT header_blk FROM packed JOIN targets USING (part_id)
		GROUP BY header_blk HAVING bool_and(part_gen = ANY(gens[1:2]))
	) remaining;
	COMMIT;
	CHECKPOINT;
	SELECT * INTO initial FROM sift._test_f2_pack_stats();
	reads := sift._test_f2_partlist_reads();
	FOR p IN SELECT * FROM targets ORDER BY part_id LOOP
		IF (SELECT done FROM sift._test_f2_compact('release_idx', p.part_id, p.key_lo, p.gens[1:2])) THEN
			completed := completed + 1;
		END IF;
		COMMIT;
	END LOOP;
	reads := sift._test_f2_partlist_reads() - reads;
	SELECT * INTO final FROM sift._test_f2_pack_stats();
	IF completed <> n OR reads = 0 OR final.publications - initial.publications <> n THEN
		RAISE EXCEPTION 'completed % of % compactions with % list requests', completed, n, reads;
	END IF;
	IF final.probes - initial.probes <> touched OR final.checks - initial.checks > 16 * touched
		OR final.reads - initial.reads > 5 * touched OR final.writes - initial.writes > 5 * touched
		OR final.retired - initial.retired <> released OR final.peak NOT BETWEEN 1 AND 65536
		OR final.spill_read <> initial.spill_read OR final.spill_written <> initial.spill_written
		OR final.conflicts <> initial.conflicts OR final.locked_pages <= initial.locked_pages THEN
		RAISE EXCEPTION 'unexpected packed ownership work for % partitions', n;
	END IF;
	INSERT INTO release_work VALUES (fmt, n, reads, final.list_pages - initial.list_pages,
		final.descriptors - initial.descriptors, touched, final.reads - initial.reads, final.writes - initial.writes,
		released, final.locked_pages - initial.locked_pages, final.hits + final.reads_pg - initial.hits - initial.reads_pg,
		final.wal_bytes - initial.wal_bytes, final.peak);
	IF (SELECT count(*) FROM targets t, LATERAL sift._test_f2_pack_info('release_idx', t.part_id, t.key_lo) i
		WHERE i.packed AND i.part_gen = t.gens[3]) <> n THEN
		RAISE EXCEPTION 'lost a surviving generation';
	END IF;
	IF n = 16 THEN
		PERFORM sift._test_f2_merge('release_idx', 1, NULL, 2, 1000);
		COMMIT;
		SELECT array_agg(gens[3] ORDER BY part_id) AS gens INTO p FROM targets WHERE part_id <= 2;
		BEGIN
			SET LOCAL sift.test_dsm_fail = 'manifest_held';
			PERFORM sift._test_f2_compact('release_idx', 1, NULL, p.gens);
			RAISE EXCEPTION 'expected publication failure';
		EXCEPTION WHEN disk_full THEN
			NULL;
		END;
		IF NOT (SELECT done FROM sift._test_f2_compact('release_idx', 1, NULL, p.gens)) THEN
			RAISE EXCEPTION 'merged compaction failed';
		END IF;
		COMMIT;
	END IF;
	PERFORM sift.col_verify('release_idx', true);
	FOR p IN SELECT e.part_id, e.key_lo, array_agg(d.part_gen) AS gens
		FROM sift._test_f2_partitions('release_idx') e,
		     LATERAL sift._test_f2_pack_info('release_idx', e.part_id, e.key_lo) d
		GROUP BY 1, 2 HAVING bool_or(d.packed)
	LOOP
		IF NOT (SELECT done FROM sift._test_f2_compact('release_idx', p.part_id, p.key_lo, p.gens)) THEN
			RAISE EXCEPTION 'final compact failed';
		END IF;
		COMMIT;
	END LOOP;
	IF (SELECT retired FROM sift._test_f2_pack_stats()) - initial.retired <> shared THEN
		RAISE EXCEPTION 'expected exactly one retirement per packed page';
	END IF;
	PERFORM sift.col_verify('release_idx', true);
	IF EXISTS (SELECT FROM sift.check('release_idx', true)) OR sift._test_f2_sweep('release_idx') <> 0 THEN
		RAISE EXCEPTION 'inconsistent index or orphan';
	END IF;
	SET LOCAL enable_seqscan = off;
	IF EXISTS ((SELECT * FROM release_items WHERE id > 0 EXCEPT ALL TABLE twin)
	    UNION ALL (TABLE twin EXCEPT ALL SELECT * FROM release_items WHERE id > 0)) THEN
		RAISE EXCEPTION 'indexed rows differ from heap';
	END IF;
	DROP TABLE targets, packed, twin, release_items;
END
$$;

SET sift.format_version = '2.0';
CALL pg_temp.measure_release(16);
CALL pg_temp.measure_release(64);
CALL pg_temp.measure_release(256);
SET sift.format_version = '2.1';
CALL pg_temp.measure_release(16);
CALL pg_temp.measure_release(64);
CALL pg_temp.measure_release(256);
\pset format unaligned
SELECT b.fmt, count(*) = 2 AND bool_and(
	b.requests BETWEEN 1 AND 5 * a.requests AND b.pages BETWEEN 1 AND 5 * a.pages
	AND b.descriptors BETWEEN 1 AND 5 * a.descriptors AND b.traffic BETWEEN 1 AND 5 * a.traffic
	AND b.wal_bytes BETWEEN 1 AND 6 * a.wal_bytes AND b.peak <= 1.25 * a.peak) AS release_linear
FROM release_work a JOIN release_work b ON a.fmt = b.fmt AND b.partitions = 4 * a.partitions
GROUP BY b.fmt ORDER BY b.fmt;
SELECT bool_and(backend_visits > 0) AS visited FROM sift._test_phases()
WHERE phase_id = 'core.manifest.publish';
DROP TABLE release_work;
RESET sift.format_version;
RESET sift.enable_agg;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET work_mem;
RESET maintenance_work_mem;

DROP EXTENSION pg_sift_test, pg_sift;
