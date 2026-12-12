-- Track B2: global ReadStream heap_probe (multi-batch, VM cache overflow, MVCC-safe slab/L0 narrowing),
-- single-pass adaptive prefix sift_part_visit_tids, and hoisted global sparse VACUUM across multi-part F2 indexes.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
CREATE EXTENSION dblink;

SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION probe_stats(reset bool,
	OUT vm_pages_read int8, OUT heap_pages_read int8, OUT batches int8,
	OUT tids_offered int8, OUT tids_vm_skipped int8, OUT tids_probed int8,
	OUT dead_found int8, OUT vm_overflow_skips int8)
RETURNS record LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_probe_stats';

CREATE FUNCTION vac_stats(reset bool,
	OUT parts_clean_skipped int8, OUT parts_sparse_probed int8, OUT parts_tid_scanned int8,
	OUT granules_clean_skipped int8, OUT granules_tid_scanned int8,
	OUT sparse_hash_probes int8, OUT slab_rows_offered int8)
RETURNS record LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_vac_stats';

CREATE FUNCTION wait_gate(gate int) RETURNS void LANGUAGE plpgsql AS $$
DECLARE stop timestamptz := clock_timestamp() + interval '30 seconds';
BEGIN
	WHILE clock_timestamp() < stop LOOP
		IF EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND classid = x'51F7'::int AND objid = gate AND objsubid = 2 AND NOT granted) THEN
			RETURN;
		END IF;
		PERFORM pg_sleep(0.010);
	END LOOP;
	RAISE EXCEPTION 'timed out waiting for gate %', gate;
END $$;

CREATE FUNCTION finish_dblink(conn text) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	LOOP
		PERFORM 1 FROM dblink_get_result(conn) AS t(r text);
		EXIT WHEN NOT FOUND;
	END LOOP;
END $$;

CREATE TABLE facts (
	id bigint,
	entity_id int,
	event_date date,
	payload text
) WITH (autovacuum_enabled = false, fillfactor = 70);

INSERT INTO facts
SELECT i, (i * 17) % 120 + 1, date '2025-01-01' + (i % 90), 'row-' || lpad(i::text, 6, '0') || '-' || repeat('a', 40)
FROM generate_series(1, 24000) i;

VACUUM (FREEZE) facts;

-- Dirty ~2% of heap pages via DELETE, HOT UPDATE, and non-HOT UPDATE while keeping >=95% of pages all-visible in VM.
DELETE FROM facts WHERE id BETWEEN 1 AND 80;
UPDATE facts SET payload = 'hot-' || id WHERE id BETWEEN 81 AND 160;
UPDATE facts SET entity_id = entity_id + 1000 WHERE id BETWEEN 161 AND 240;

-- 1a. Global ReadStream probe with VM cache overflow (each dirty heap block read at most once across all parts).
SET maintenance_work_mem = '4MB';
SET sift.test_limits = 'f2_granule_rows=512,probe_vm_bytes=8';
SELECT (probe_stats(true)).batches >= 0 AS stats_reset;

CREATE INDEX CONCURRENTLY facts_single_idx ON facts USING sift_col (id, entity_id, event_date, payload)
	WITH (key_order = 'entity_id, id', track_changes = 'off');

SELECT batches = 1 AS single_batch,
	   vm_overflow_skips > 0 AS vm_overflow,
	   tids_vm_skipped >= (tids_offered * 85) / 100 AS vm_mostly_skipped,
	   heap_pages_read > 0 AND heap_pages_read <= 15 AS heap_pages_once_per_dirty_blk,
	   tids_vm_skipped + tids_probed = tids_offered AS accounting_exact
FROM probe_stats(true);

DROP INDEX facts_single_idx;

-- 1b. Multi-batch probe_batch_bytes + probe_vm_bytes overflow on CIC validation.
SET maintenance_work_mem = '512kB';
SET sift.test_limits = 'f2_granule_rows=512,probe_batch_bytes=4096,probe_vm_bytes=8';
SELECT (probe_stats(true)).batches >= 0 AS stats_reset;

CREATE INDEX CONCURRENTLY facts_cic_idx ON facts USING sift_col (id, entity_id, event_date, payload)
	WITH (key_order = 'entity_id, id', track_changes = 'off');

\pset format unaligned
SELECT batches = 1 AS one_ordered_pass,
	   vm_overflow_skips > 0 AS vm_overflow,
	   tids_vm_skipped >= (tids_offered * 85) / 100 AS vm_mostly_skipped,
	   heap_pages_read > 0 AND heap_pages_read < tids_probed AS heap_pages_deduped,
	   tids_vm_skipped + tids_probed = tids_offered AS accounting_exact
FROM probe_stats(true);
\pset format aligned

SELECT indisvalid FROM pg_index WHERE indexrelid = 'facts_cic_idx'::regclass;
SELECT sift._test_f2_check('facts_cic_idx') AS check_cic;
SELECT sift.col_verify('facts_cic_idx', true) IS NOT NULL AS verify_cic;
SELECT sift_helpers.f2_same('SELECT id, payload FROM facts WHERE entity_id = 18 ORDER BY id'),
	   sift_helpers.f2_same('SELECT entity_id, count(*), sum(id) FROM facts WHERE event_date >= date ''2025-02-01'' GROUP BY entity_id ORDER BY entity_id');

-- 2. Concurrent CIC with pre-trigger DELETE/HOT/non-HOT UPDATE (between Phase 1 scan and track_changes install at gate 8) and post-trigger DML (at gate 20).
RESET sift.test_limits;
VACUUM (FREEZE) facts;
SET maintenance_work_mem = '4MB';
SET sift.test_limits = 'f2_granule_rows=512';

SELECT pg_advisory_lock(x'51F7'::int, 8), pg_advisory_lock(x'51F7'::int, 20);
SELECT dblink_connect('cic', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('cic', 'SET sift.test_create_format1 = off; SET sift.async_maintenance = off; SET max_parallel_maintenance_workers = 0; SET maintenance_work_mem = ''4MB''; SET sift.test_limits = ''f2_granule_rows=512''; SET sift.test_build_gate = on;');
SELECT dblink_send_query('cic', 'CREATE INDEX CONCURRENTLY facts_conc_idx ON facts USING sift_col (id, entity_id, event_date, payload) WITH (key_order = ''entity_id, id'', track_changes = ''ctid'');');

SELECT wait_gate(8);
-- Phase 1 scan already indexed rows 301..440, and track_changes is not installed yet: these deletes/updates bypass the trigger and must be caught by sift_heap_probe.
DELETE FROM facts WHERE id BETWEEN 301 AND 360;
UPDATE facts SET payload = 'hot-' || id WHERE id BETWEEN 361 AND 400;
UPDATE facts SET entity_id = entity_id + 1000 WHERE id BETWEEN 401 AND 440;
SELECT pg_advisory_unlock(x'51F7'::int, 8);

SELECT wait_gate(20);
-- Concurrent post-trigger DML before validate_index_scan finishes.
INSERT INTO facts SELECT 40000 + g, g % 20 + 1, date '2025-03-01', 'conc-ins-' || g FROM generate_series(1, 20) g;
DELETE FROM facts WHERE id BETWEEN 10001 AND 10020;
UPDATE facts SET payload = 'conc-' || id WHERE id BETWEEN 10021 AND 10040;
SELECT pg_advisory_unlock(x'51F7'::int, 20);

SELECT finish_dblink('cic');
\pset format unaligned
SELECT dead_found >= 140 AS found_pretrigger_dead,
	   batches = 1 AS single_global_flush,
	   tids_vm_skipped > 0 AS skipped_clean_vm
FROM dblink('cic', 'SELECT * FROM probe_stats(true)')
	AS s(vm_pages_read int8, heap_pages_read int8, batches int8, tids_offered int8, tids_vm_skipped int8, tids_probed int8, dead_found int8, vm_overflow_skips int8);
\pset format aligned
SELECT dblink_disconnect('cic');

SELECT indisvalid FROM pg_index WHERE indexrelid = 'facts_conc_idx'::regclass;
SELECT sift._test_f2_check('facts_conc_idx') LIKE 'parts=2 %' AS check_conc;
SELECT sift.col_verify('facts_conc_idx', true) IS NOT NULL AS verify_conc;
SELECT sift_helpers.f2_same('SELECT id, payload FROM facts WHERE id BETWEEN 290 AND 450 ORDER BY id'),
	   sift_helpers.f2_same('SELECT id, payload FROM facts WHERE id >= 40000 ORDER BY id'),
	   sift_helpers.f2_same('SELECT entity_id, count(*) FROM facts WHERE entity_id BETWEEN 1 AND 25 GROUP BY entity_id ORDER BY entity_id');

-- 3. Hoisted global sparse VACUUM across multi-part F2 indexes (>4 dirty blocks + L0 slab rows).
VACUUM (FREEZE) facts;
SELECT (vac_stats(true)).parts_clean_skipped >= 0 AS vac_reset;

DELETE FROM facts WHERE id IN (500, 3500, 7500, 11500, 15500, 19500, 23500);
INSERT INTO facts SELECT 50000 + g, g % 10 + 1, date '2025-03-15', 'slab-' || g FROM generate_series(1, 8) g;
DELETE FROM facts WHERE id IN (50002, 50005);

VACUUM facts;

SELECT parts_clean_skipped > 0 AS clean_parts_skipped,
	   granules_clean_skipped > 0 AS clean_granules_skipped,
	   slab_rows_offered > 0 AS slab_offered
FROM vac_stats(true);

SELECT sift._test_f2_check('facts_cic_idx') LIKE 'parts=3 %' AS check_cic_after_vac,
	   sift._test_f2_check('facts_conc_idx') IS NOT NULL
	   AND (SELECT sum(total_rows - total_dead) = (SELECT count(*) FROM facts) AND NOT bool_or(has_slab OR has_pending)
	        FROM sift._test_f2_partitions('facts_conc_idx')) AS check_conc_after_vac;
SELECT sift.col_verify('facts_cic_idx', true) IS NOT NULL AS verify_cic_after_vac,
	   sift.col_verify('facts_conc_idx', true) IS NOT NULL AS verify_conc_after_vac;
SELECT sift_helpers.f2_same('SELECT id, entity_id FROM facts WHERE id IN (500, 3500, 7500, 11500, 15500, 19500, 23500, 50001, 50002, 50005, 50008) ORDER BY id'),
	   sift_helpers.f2_same('SELECT count(*), sum(id) FROM facts');

RESET sift.test_limits;
DROP FUNCTION finish_dblink(text);
DROP FUNCTION wait_gate(int);
DROP FUNCTION probe_stats(bool);
DROP FUNCTION vac_stats(bool);
DROP TABLE facts;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
