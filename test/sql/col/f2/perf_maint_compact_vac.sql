-- Pillar 4 regression gate: Format 2 maintenance (monotonic L1->L2 pass-through join compaction,
-- write amplification <= 3.0, dead-row rewrite + dictionary remap, sparse VM-guided ambulkdelete
-- across clean_part / offer_sparse / clean_granule, pack_tails + tail_shrink, and cold href slab flush).
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
CREATE EXTENSION dblink;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

-- small tables that still split into several key ranges in a parallel build
SET sift.test_limits = 'f2_granule_rows=512,l0_slab_flush_rows=512,par_range_granules=1';
SET maintenance_work_mem = '2MB';

-- 4a. Monotonic L1->L2 pass-through compaction + direct L1 writes + bounded WA <= 3.0.
CREATE TABLE orders (
	id bigint,
	tenant_id int,
	status text,
	code text,
	value_num float8
) WITH (autovacuum_enabled = false);
CREATE INDEX orders_idx ON orders USING sift_col (id, tenant_id, status, code, value_num)
	WITH (key_order = 'tenant_id, id');

SELECT (sift._test_f2_l0_stats(true)).slab_flushes >= 0 AS reset_l0_4a;
SELECT (sift._test_f2_compact_stats(true)).calls >= 0 AS reset_cmp_4a;

-- 9 ascending batches of 2048 rows (>= SIFT_L0_TO_L1_DIRECT_ROWS) across disjoint tenant_id ranges.
DO $$
DECLARE b int;
BEGIN
	FOR b IN 0 .. 8 LOOP
		INSERT INTO orders
		SELECT b * 2048 + g,
		       b * 10 + 1 + (g % 10),
		       (ARRAY['new', 'open', 'closed', 'paused'])[1 + g % 4],
		       'c-' || (g % 32),
		       (g % 500) / 10.0
		FROM generate_series(1, 2048) g;
		COMMIT;
	END LOOP;
END $$;

SELECT direct_l1_writes >= 8 AS direct_l1_ok FROM sift._test_f2_l0_stats(true);
SELECT sum(bytes) AS ingested_bytes FROM sift.parts('orders_idx') WHERE kind = 'immutable' \gset

-- Freeze + maintain to compact L1 -> L2, then append 4 more ascending frozen batches to exercise frozen join_only pass-through.
VACUUM (FREEZE) orders;
SELECT (sift.maintain('orders_idx')).busy = false AS maint_4a_1;
SELECT (sift.maintain('orders_idx')).busy = false AS maint_4a_2;

SELECT calls >= 1 AS did_compact_4a,
       bytes_out > 0 AS wrote_bytes_4a,
       round((:ingested_bytes + bytes_out)::numeric / :ingested_bytes, 2) <= 3.0 AS wa_within_3x
FROM sift._test_f2_compact_stats(false);

-- Join-only pass-through check on 3 frozen ascending L2 parts (zero re-encoded granules).
CREATE TABLE orders_join (
	id bigint,
	tenant_id int,
	value_num float8
) WITH (autovacuum_enabled = false);
CREATE INDEX orders_join_idx ON orders_join USING sift_col (id, tenant_id, value_num)
	WITH (key_order = 'id', preagg = 'off');

DO $$
DECLARE b int;
BEGIN
	FOR b IN 0 .. 2 LOOP
		INSERT INTO orders_join
		SELECT b * 8192 + g, g % 20, (g % 500) / 10.0
		FROM generate_series(1, 8192) g;
		COMMIT;
	END LOOP;
END $$;
-- Freeze each immutable L1 part individually into L2 (3 disjoint ascending L2 parts), then merge -> 100% pass-through copy.
SELECT count(*) = 3 AS frozen_input_parts
FROM sift.parts('orders_join_idx') p
CROSS JOIN LATERAL sift._test_f2_compact('orders_join_idx', p.part_id, NULL, ARRAY[p.part_gen]) c
WHERE p.kind = 'immutable' AND c.done;
SELECT (sift._test_f2_compact_stats(true)).calls >= 0 AS reset_join;
SELECT sift.merge('orders_join_idx', force => true) >= 1 AS merged_join;
SELECT calls >= 1 AS did_join_call,
       granules_copied > 0 AS copied_granules,
       granules_reencoded = 0 AS zero_reencoded
FROM sift._test_f2_compact_stats(true);
SELECT sift_helpers.f2_same('SELECT count(*), sum(value_num) FROM orders_join WHERE id BETWEEN 6000 AND 18000') AS join_parity;
DROP TABLE orders_join;

-- 4b. Overlapping keys + 30% dead rows -> rewrite compaction with dead_dropped + dict_cols_remapped.
SELECT (sift._test_f2_compact_stats(true)).calls >= 0 AS reset_4b;
DELETE FROM orders WHERE id % 10 IN (0, 1, 2);
SELECT count(*) AS deleted_approx FROM generate_series(1, 16384) g WHERE g % 10 IN (0, 1, 2) \gset
DO $$
DECLARE b int;
BEGIN
	FOR b IN 0 .. 1 LOOP
		INSERT INTO orders
		SELECT 30000 + b * 2048 + g,
		       1 + (g % 80),
		       (ARRAY['new', 'open', 'closed', 'paused', 'ov-' || b])[1 + g % 5],
		       'c-' || (b * 10 + g % 32),
		       (g % 500) / 10.0
		FROM generate_series(1, 2048) g;
		COMMIT;
	END LOOP;
END $$;
VACUUM (FREEZE) orders;
SELECT (sift.maintain('orders_idx')).busy = false AS maint_4b;
SELECT rewrite_calls >= 1 AS had_rewrite,
       dead_dropped >= (:deleted_approx * 90) / 100 AS dropped_dead_rows,
       dict_cols_remapped >= 1 AS remapped_dicts
FROM sift._test_f2_compact_stats(true);
SELECT dead_rows = 0 AS zero_dead_after_4b FROM sift.status('orders_idx');
SELECT count(*) = 0 AS check_4b_clean FROM sift.check('orders_idx', true);
DROP TABLE orders;

-- 4c. Sparse VM-guided ambulkdelete: clean_part + offer_sparse (SEC_TID_HASH) + clean_granule (bloom skip).
CREATE TABLE facts (
	id bigint,
	tenant_id int,
	event_date date,
	label text
) WITH (autovacuum_enabled = false, fillfactor = 70, parallel_workers = 2);

-- 6 descending tenant chunks of 5000 rows (30000 total -> >= 4096 rows/part so SEC_TID_HASH is emitted):
-- non-monotonic globally (builds >= 4 disjoint partitions), while each partition's rows live on disjoint heap block ranges.
INSERT INTO facts
SELECT i,
       1 + (5 - (i - 1) / 5000) * 50 + ((i * 773) % 50),
       date '2025-01-01' + (i % 90),
       md5(i::text) || md5((i * 7)::text)
FROM generate_series(1, 30000) i;
VACUUM (FREEZE) facts;

SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
SET maintenance_work_mem = '512kB';
CREATE INDEX facts_idx ON facts USING sift_col (id, tenant_id, event_date, label)
	WITH (key_order = 'tenant_id, id', preagg = 'cube(tenant_id, event_date: id)');
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '2MB';
SELECT count(*) >= 4 AS facts_multi_part FROM sift._test_f2_partitions('facts_idx');

-- Subtest 4c-1: Delete 2 rows on 1 heap page in Partition 1 + 1 L0 slab row -> clean_part skips untouched partitions (5 of 6),
-- sparse granule hits prune > 70% of granules in Partition 1, and L0 slab rows are offered.
SELECT (sift._test_f2_vac_stats(true)).parts_clean_skipped >= 0 AS reset_vac_1;
DELETE FROM facts WHERE id IN (25001, 25002);
INSERT INTO facts VALUES (40001, 1, date '2025-04-01', 'slab-row-1'), (40002, 1, date '2025-04-02', 'slab-row-2');
DELETE FROM facts WHERE id = 40001;
VACUUM (INDEX_CLEANUP ON) facts;
SELECT parts_clean_skipped >= 4 AS skipped_clean_parts_1,
       parts_tid_scanned <= 2 AS bounded_parts_scanned,
       granules_clean_skipped > granules_tid_scanned AS sparse_pruned_granules,
       slab_rows_offered >= 1 AS offered_slab_rows
FROM sift._test_f2_vac_stats(true);

-- Subtest 4c-2: Delete across ~10% of heap pages in Partition 1 -> clean_part skips untouched partitions, clean_granule bloom skips untouched granules.
VACUUM (FREEZE) facts;
SELECT (sift._test_f2_vac_stats(true)).parts_clean_skipped >= 0 AS reset_vac_2;
DELETE FROM facts WHERE id BETWEEN 25001 AND 26500 AND id % 5 = 0;
VACUUM (INDEX_CLEANUP ON) facts;
SELECT parts_clean_skipped >= 3 AS skipped_clean_parts_2,
       granules_clean_skipped > 0 AS bloom_skipped_granules
FROM sift._test_f2_vac_stats(true);
SELECT count(*) = 0 AS facts_check_clean FROM sift.check('facts_idx', true);
SELECT sift_helpers.f2_same('SELECT count(*), sum(id) FROM facts') AS facts_parity;
DROP TABLE facts;

-- 4d. pack_tails & tail_shrink: 32 tiny partitions packed into shared pages, used_blocks drops >= 30%, high_water shrinks, 0 orphans.
CREATE TABLE tiny_items (id bigint, label text, value_num bigint) WITH (autovacuum_enabled = false);
CREATE INDEX tiny_items_idx ON tiny_items USING sift_col (id, label, value_num) WITH (key_order = 'id');
SELECT sift._test_f2_split_many('tiny_items_idx', 1, NULL, 31, 1000) = 31 AS split_32_parts;
\o /dev/null
SELECT sift._test_f2_add_part('tiny_items_idx', part_id, key_lo, 40, coalesce(key_lo, 0) + 10, part_id * 1000, 0, 1)
FROM sift._test_f2_partitions('tiny_items_idx');
\o
SELECT used_blocks AS used_before_pack, high_water AS hw_before_pack FROM sift.space('tiny_items_idx') \gset
SELECT (sift._test_f2_compact_stats(true)).pack_parts_packed >= 0 AS reset_pack;
SELECT sift._test_f2_pack_tails('tiny_items_idx') >= 24 AS packed_at_least_24;
SELECT pack_parts_packed >= 24 AS stats_packed_24,
       pack_pages_freed >= 20 AS stats_freed_pages
FROM sift._test_f2_compact_stats(true);
SELECT bool_or(i.packed) AS pack_info_packed
FROM sift._test_f2_partitions('tiny_items_idx') p,
     LATERAL sift._test_f2_pack_info('tiny_items_idx', p.part_id, p.key_lo) i;
SELECT (sift.maintain('tiny_items_idx')).busy = false AS maint_pack;
SELECT used_blocks <= (:used_before_pack * 70) / 100 AS used_shrank_30pct,
       high_water < :hw_before_pack AS hw_shrank
FROM sift.space('tiny_items_idx');
SELECT sift._test_f2_sweep('tiny_items_idx') = 0 AS zero_orphans;
DROP TABLE tiny_items;

-- 4e. Cold href slab flush: sub-micro OLTP inserts (< 256 rows/txn) across 15 txns hitting l0_slab_flush_rows = 512.
CREATE TABLE events_oltp (
	id int PRIMARY KEY,
	tenant_id int NOT NULL,
	value_num int NOT NULL,
	label text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE INDEX events_oltp_idx ON events_oltp USING sift_col (id, tenant_id, value_num, label)
	WITH (key_order = 'tenant_id, id');

SELECT (sift._test_f2_l0_stats(true)).slab_flushes >= 0 AS reset_l0_4e;
DO $$
DECLARE t int;
BEGIN
	FOR t IN 0 .. 14 LOOP
		INSERT INTO events_oltp
		SELECT t * 64 + g, 1 + (g % 20), g * 3, 'oltp-' || t || '-' || g
		FROM generate_series(1, 64) g;
		COMMIT;
	END LOOP;
END $$;

SELECT cold_href_flushes >= 1 AS had_cold_href_flush,
       href_flushes >= 1 AS had_href_flush,
       slab_flushes >= 1 AS had_slab_flush
FROM sift._test_f2_l0_stats(true);
SELECT count(*) = 0 AS oltp_check_clean FROM sift.check('events_oltp_idx', true);
SELECT sift_helpers.f2_same('SELECT tenant_id, count(*), sum(value_num) FROM events_oltp GROUP BY tenant_id') AS oltp_parity;
DROP TABLE events_oltp;

RESET sift.test_limits;

-- 4f. Cold partitions add no relocation or packing work after compacting one partition, and a relocation step scans a
-- bounded window even when reusable space lets it move data. A second session holds the hole and the tail pin from their
-- allocation to their release, as a writer holds its extents until the commit that names them: an orphan sweep, due on every
-- relocation here, takes neither.
SET maintenance_work_mem = '64MB';
SELECT dblink_connect('holder', format('dbname=%s user=%s', current_database(), current_user)) = 'OK' AS holder_connected;
CREATE FUNCTION pg_temp.hold(nblocks int, OUT start int8, OUT nblocks_out int4) LANGUAGE sql AS $$
	SELECT dblink_exec('holder', 'BEGIN');
	SELECT * FROM dblink('holder', format('SELECT * FROM sift._test_f2_alloc(%L, %s)', 'items_idx', nblocks)) t(start int8, nblocks_out int4);
$$;
CREATE FUNCTION pg_temp.unhold(start int8, nblocks int4) RETURNS void LANGUAGE sql AS $$
	SELECT FROM dblink('holder', format('SELECT 1 FROM sift._test_f2_release(%L, %s, %s, %L)', 'items_idx', start, nblocks, 'old')) t(released int);
	SELECT dblink_exec('holder', 'COMMIT');
$$;

CREATE FUNCTION pg_temp.shared_buffers(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE plan json;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO plan;
	RETURN (plan->0->'Plan'->>'Shared Hit Blocks')::bigint +
	       (plan->0->'Plan'->>'Shared Read Blocks')::bigint;
END
$$;

CREATE TEMP TABLE tail_io (partitions int, relocate_buffers bigint, pack_buffers bigint, no_moves boolean, scan_buffers bigint,
	scan_lists bigint, clean boolean);
CREATE PROCEDURE pg_temp.measure_tail_io(partitions int) LANGUAGE plpgsql AS $$
DECLARE part record;
        hole record;
        pin record;
        reader refcursor;
        bytes_before bigint;
        relocate_buffers bigint;
        pack_buffers bigint;
        no_moves boolean;
        scan_buffers bigint;
        scan_lists bigint;
BEGIN
	CREATE TABLE items (id int PRIMARY KEY, k int NOT NULL, value int NOT NULL, label text NOT NULL)
		WITH (autovacuum_enabled = false);
	CREATE INDEX items_idx ON items USING sift_col (id, k, value, label)
		WITH (key_order = 'k, id', track_changes = 'id');
	COMMIT;
	SELECT * INTO hole FROM pg_temp.hold(8);
	PERFORM sift._test_f2_split_many('items_idx', 1, NULL, partitions - 1, 1000);
	COMMIT;

	FOR batch IN 1..6 LOOP
		INSERT INTO items
		SELECT batch * 100000 + g, g, g, md5(g::text) FROM generate_series(1, partitions * 1000, 10) g;
		COMMIT;
		FOR part IN SELECT part_id, key_lo FROM sift._test_f2_partitions('items_idx') LOOP
			PERFORM sift._test_f2_slab_flush('items_idx', part.part_id, part.key_lo);
		END LOOP;
		COMMIT;
	END LOOP;

	SELECT part_id, key_lo INTO part FROM sift._test_f2_partitions('items_idx') ORDER BY part_id LIMIT 1;
	PERFORM sift._test_f2_compact('items_idx', part.part_id, part.key_lo,
		(SELECT array_agg(part_gen) FROM sift._test_f2_parts('items_idx', part.part_id, part.key_lo)));
	COMMIT;

	PERFORM sift._test_f2_note_orphans('items_idx');
	bytes_before := pg_relation_size('items_idx');
	PERFORM sift._test_f2_compact_stats(true);
	relocate_buffers := pg_temp.shared_buffers($q$SELECT sift._test_f2_tail_relocate('items_idx')$q$);
	pack_buffers := pg_temp.shared_buffers($q$SELECT sift._test_f2_pack_tails('items_idx')$q$);
	SELECT pg_relation_size('items_idx') = bytes_before AND rewrite_calls = 0 AND pack_parts_packed = 0 INTO no_moves
	FROM sift._test_f2_compact_stats();
	COMMIT;

	PERFORM pg_temp.unhold(hole.start, hole.nblocks_out);
	PERFORM sift._test_f2_reclaim('items_idx');
	COMMIT;

	-- Pin the tail and hold an index scan open so the survey excludes movement and slab rehoming.
	SELECT * INTO pin FROM pg_temp.hold(512);
	COMMIT;
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_indexonlyscan = off;
	SET LOCAL sift.enable_agg = off;
	OPEN reader FOR SELECT id FROM items WHERE k >= 0;
	PERFORM sift._test_f2_note_orphans('items_idx');
	scan_lists := sift._test_f2_partlist_reads();
	scan_buffers := pg_temp.shared_buffers($q$SELECT sift._test_f2_tail_relocate('items_idx', true)$q$);
	scan_lists := sift._test_f2_partlist_reads() - scan_lists;
	CLOSE reader;
	PERFORM pg_temp.unhold(pin.start, pin.nblocks_out);
	COMMIT;

	INSERT INTO tail_io
	SELECT partitions, relocate_buffers, pack_buffers, no_moves, scan_buffers, scan_lists,
	       NOT EXISTS (SELECT FROM sift.check('items_idx', true));
	DROP TABLE items;
END
$$;

CALL pg_temp.measure_tail_io(4);
CALL pg_temp.measure_tail_io(16);
CALL pg_temp.measure_tail_io(64);
SELECT small.relocate_buffers > 0 AND large.relocate_buffers * 2 <= small.relocate_buffers * 3 AS relocate_bounded,
       small.pack_buffers > 0 AND large.pack_buffers * 2 <= small.pack_buffers * 3 AS pack_bounded,
       small.no_moves AND mid.no_moves AND large.no_moves AS no_moves,
       small.scan_lists >= 4 AND large.scan_lists <= 16 AS partlists_bounded,
       large.scan_buffers * 2 <= mid.scan_buffers * 3 AS scan_flat,
       small.clean AND mid.clean AND large.clean AS check_clean
FROM tail_io small, tail_io mid, tail_io large WHERE small.partitions = 4 AND mid.partitions = 16 AND large.partitions = 64;
SELECT backend_visits > 0 AS visited FROM sift._test_phases()
WHERE phase_id = 'col.compact.publish' AND resource_id = 'compact_online.visits';
SELECT dblink_disconnect('holder') = 'OK' AS holder_disconnected;

-- 4g. The packed headers leave the top metadata slab when the directory spans several relocation windows, and the index
-- shrinks as far as a pass over the whole directory takes it: in one foreground pass, and window by window in steps (across
-- a merge and a split in the middle of a cycle).
CREATE TEMP TABLE rehome AS SELECT 0 AS p, false AS pinned, 0 AS minor, s.* FROM sift._test_f2_rehome_stats() s WITH NO DATA;
CREATE TEMP TABLE packed_tail (partitions int, mode text, blocks_before bigint, blocks bigint, packed_above bigint, clean boolean);
CREATE FUNCTION pg_temp.packed_above(top bigint) RETURNS bigint LANGUAGE plpgsql AS $$
BEGIN
	RETURN (SELECT count(*) FROM sift._test_f2_partitions('packed_items_idx') p,
	        LATERAL sift._test_f2_pack_info('packed_items_idx', p.part_id, p.key_lo) i WHERE i.packed AND i.header_blk >= top);
END
$$;
CREATE PROCEDURE pg_temp.packed_tail(partitions int, mode text) LANGUAGE plpgsql AS $$
DECLARE hole record;
        meta_filler bigint;
        fillers bigint[] := '{}';
        top bigint;
        blocks_before bigint;
        last record;
        pinned boolean;
        extra int := CASE WHEN mode = 'long' THEN 32 ELSE 0 END;
BEGIN
	CREATE TABLE packed_items (id bigint, label text, value_num bigint) WITH (autovacuum_enabled = false);
	CREATE INDEX packed_items_idx ON packed_items USING sift_col (id, label, value_num) WITH (key_order = 'id');
	SELECT * INTO hole FROM sift._test_f2_alloc('packed_items_idx', 1024);
	PERFORM sift._test_f2_split_many('packed_items_idx', 1, NULL, partitions - 1, 1000);
	PERFORM sift._test_f2_add_part('packed_items_idx', part_id, key_lo, 40, coalesce(key_lo, 0) + 10, part_id * 1000, 0, 1)
	FROM sift._test_f2_partitions('packed_items_idx');
	IF extra > 0 THEN
		PERFORM sift._test_f2_add_part('packed_items_idx', 1, NULL, 8, 100 + i * 16, 100000 + i * 100, 0, 1)
		FROM generate_series(1, extra) i;
	END IF;
	-- Put the packed pages in a fresh metadata slab, then make room below them.
	SELECT high_water INTO top FROM sift.space('packed_items_idx');
	LOOP
		meta_filler := sift._test_f2_meta_alloc('packed_items_idx');
		EXIT WHEN meta_filler >= top;
		fillers := array_append(fillers, meta_filler);
	END LOOP;
	PERFORM sift._test_f2_release('packed_items_idx', meta_filler, 1, 'old');
	PERFORM sift._test_f2_pack_tails('packed_items_idx');
	PERFORM sift._test_f2_release('packed_items_idx', f, 1, 'old') FROM unnest(fillers) f;
	PERFORM sift._test_f2_release('packed_items_idx', hole.start, hole.nblocks_out, 'old');
	COMMIT;

	SELECT relation_blocks INTO blocks_before FROM sift.space('packed_items_idx');
	IF mode IN ('survey', 'long') THEN
		PERFORM sift._test_f2_reclaim('packed_items_idx');
		pinned := pg_temp.packed_above(top) > 0 AND
			(SELECT sum(nparts) = partitions + extra AND max(nparts) = 1 + extra FROM sift._test_f2_partitions('packed_items_idx'));
		PERFORM sift._test_f2_tail_relocate('packed_items_idx');
		INSERT INTO rehome SELECT partitions + extra, pinned, (sift._test_f2_meta('packed_items_idx')).minor, s.*
		FROM sift._test_f2_rehome_stats() s;
		COMMIT;
	ELSIF mode = 'fg' THEN
		PERFORM sift._test_f2_tail_relocate('packed_items_idx');
		COMMIT;
	ELSE
		FOR step IN 1 .. partitions / 32 + 2 LOOP
			PERFORM sift._test_f2_tail_relocate('packed_items_idx', true);
			COMMIT;
			IF mode = 'reshape' AND step = 1 THEN
				SELECT part_id, key_lo INTO last FROM sift._test_f2_partitions('packed_items_idx') ORDER BY key_lo DESC NULLS LAST LIMIT 1;
				PERFORM sift._test_f2_merge('packed_items_idx', part_id, key_lo, last.part_id, last.key_lo)
				FROM sift._test_f2_partitions('packed_items_idx') WHERE key_lo = last.key_lo - 1000;
				PERFORM sift._test_f2_split('packed_items_idx', part_id, NULL, 500)
				FROM sift._test_f2_partitions('packed_items_idx') WHERE key_lo IS NULL;
				COMMIT;
			END IF;
		END LOOP;
	END IF;
	PERFORM sift._test_f2_tail_shrink('packed_items_idx');
	COMMIT;
	INSERT INTO packed_tail
	SELECT partitions, mode, blocks_before, relation_blocks, pg_temp.packed_above(top),
	       sift._test_f2_check('packed_items_idx') LIKE 'parts=' || (partitions + extra) || ' %' AND sift._test_f2_sweep('packed_items_idx') = 0
	FROM sift.space('packed_items_idx');
	DROP TABLE packed_items;
	COMMIT;
END
$$;

CALL pg_temp.packed_tail(8, 'fg');
CALL pg_temp.packed_tail(8, 'step');
CALL pg_temp.packed_tail(80, 'fg');
CALL pg_temp.packed_tail(80, 'step');
CALL pg_temp.packed_tail(80, 'reshape');
CALL pg_temp.packed_tail(160, 'fg');
CALL pg_temp.packed_tail(160, 'step');
CALL pg_temp.packed_tail(320, 'fg');
CALL pg_temp.packed_tail(320, 'step');
-- The whole-directory pass retains two anchor blocks, live metadata including packed ownership, and free slab pages.
SELECT partitions, mode, blocks_before > 1000 AS tail_pinned,
       packed_tail.blocks <= 2 + whole.live + whole.free_pages AS tail_shrunk, packed_above = 0 AS packed_moved, clean
FROM packed_tail JOIN (VALUES (8, 16, 8), (80, 102, 10), (160, 198, 10), (320, 391, 33))
     whole(partitions, live, free_pages) USING (partitions)
ORDER BY partitions, mode;

SET maintenance_work_mem = '8MB';
SET work_mem = '4MB';
SET sift.format_version = '2.0';
CALL pg_temp.packed_tail(20, 'survey');
CALL pg_temp.packed_tail(80, 'survey');
CALL pg_temp.packed_tail(320, 'survey');
SET sift.format_version = '2.1';
CALL pg_temp.packed_tail(20, 'survey');
CALL pg_temp.packed_tail(80, 'survey');
CALL pg_temp.packed_tail(320, 'survey');
CALL pg_temp.packed_tail(20, 'long');
SELECT count(*) = 7 AND count(DISTINCT minor) = 2 AND bool_and(pinned AND cut > 10 AND cut < hw_before
       AND used > 0 AND reusable * 20 >= hw_before AND moved > 0 AND hw_after BETWEEN 1 AND hw_before - 1
       AND changes = 0 AND reason = 'complete') AS rehomed,
       bool_and(requests >= windows AND windows > 0 AND holders >= p AND (p <= 32 OR key_advances > 0)
       AND (p <> 52 OR offset_advances > 0)) AS resumed,
       bool_and(peak_holders BETWEEN 1 AND 32 AND peak_pages BETWEEN 1 AND 128
       AND peak_bytes BETWEEN 1 AND 2097152 AND peak_writes BETWEEN 1 AND 8192
       AND temp_read = 0 AND temp_written = 0 AND hits + reads > 0 AND wal > 0) AS bounded
FROM rehome;
SELECT count(*) = 4 AND bool_and(b.pages + b.checkpoint_pages <= (a.pages + a.checkpoint_pages) * 5) AS linear,
       bool_and(b.peak_bytes * 4 <= first.peak_bytes * 5) AS flat_scratch
FROM rehome a JOIN rehome b ON b.minor = a.minor AND b.p = a.p * 4
JOIN rehome first ON first.minor = a.minor AND first.p = 20;
SELECT count(*) = 7 AND bool_and(clean AND blocks < blocks_before AND packed_above = 0
       AND (partitions <> 320 OR blocks <= 410)) AS verified
FROM packed_tail WHERE mode IN ('survey', 'long');
RESET sift.format_version;
RESET work_mem;
SET maintenance_work_mem = '64MB';

-- 4h. Relocation steps in fresh backends resume the cursor of the relation: only the last of ten windows holds movable
-- data, and each step stops after two windows that move nothing.
CREATE TABLE window_items (id bigint, label text, value_num bigint) WITH (autovacuum_enabled = false);
CREATE INDEX window_items_idx ON window_items USING sift_col (id, label, value_num) WITH (key_order = 'id');
SELECT count(*) > 0 AS split FROM sift._test_f2_split_many('window_items_idx', 1, NULL, 319, 1000);
CREATE TABLE window_hole AS SELECT * FROM sift._test_f2_alloc('window_items_idx', 1024);
INSERT INTO window_items SELECT g, md5(g::text), g FROM generate_series(288001, 320000, 4) g;
SELECT count(sift._test_f2_slab_flush('window_items_idx', part_id, key_lo)) FROM sift._test_f2_partitions('window_items_idx');
SELECT sift._test_f2_release('window_items_idx', start, nblocks_out, 'old') IS NOT NULL AS released FROM window_hole;
CREATE TABLE window_before AS SELECT high_water FROM sift.space('window_items_idx');
\c
SELECT sift._test_f2_tail_relocate('window_items_idx', true) IS NOT NULL AS step;
\c
SELECT sift._test_f2_tail_relocate('window_items_idx', true) IS NOT NULL AS step;
\c
SELECT sift._test_f2_tail_relocate('window_items_idx', true) IS NOT NULL AS step;
\c
SELECT sift._test_f2_tail_relocate('window_items_idx', true) IS NOT NULL AS step;
\c
SELECT sift._test_f2_tail_relocate('window_items_idx', true) IS NOT NULL AS step;
SELECT s.high_water < b.high_water AS last_window_moved, sift._test_f2_check('window_items_idx') LIKE 'parts=32 %' AS clean
FROM sift.space('window_items_idx') s, window_before b;
DROP TABLE window_items, window_hole, window_before;

RESET maintenance_work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
RESET jit;
DROP EXTENSION dblink, pg_sift_helpers, pg_sift_test, pg_sift;
