-- Format 2.0 online SIFT_MK_TRACK_SEAL sealing (CIC + ALTER INDEX re-arm) and sift.status() dirty_granules reporting.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = on;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE facts (id int PRIMARY KEY, entity_id int, event_date date, val int);
INSERT INTO facts
SELECT i, (i % 64) + 1, date '2025-01-01' + (i % 30), i
FROM generate_series(1, 16000) i;
VACUUM (FREEZE) facts;

-- 1. Online SIFT_MK_TRACK_SEAL after CREATE INDEX CONCURRENTLY without manual VACUUM
CREATE INDEX CONCURRENTLY facts_idx ON facts
	USING sift_col (entity_id, event_date, val)
	WITH (track_changes = 'ctid');

DO $$
DECLARE
	deadline timestamptz := clock_timestamp() + interval '15 seconds';
	settled bool := false;
BEGIN
	WHILE clock_timestamp() < deadline LOOP
		SELECT t.triggers AND t.complete AND t.heap_free INTO settled
		FROM sift.col_tracking('facts_idx') t;
		EXIT WHEN settled;
		PERFORM pg_sleep(0.05);
	END LOOP;
	IF NOT settled THEN
		RAISE EXCEPTION 'SIFT_MK_TRACK_SEAL did not seal facts_idx online after CIC';
	END IF;
END $$;

SELECT track_changes, triggers, complete, heap_free FROM sift.col_tracking('facts_idx');

-- 2. Re-arm via ALTER INDEX after off + deletes (>10% dead): online SIFT_MK_TRACK_SEAL probes pre-trigger dead rows and seals
ALTER INDEX facts_idx SET (track_changes = 'off');
DELETE FROM facts WHERE id % 8 = 0;
ALTER INDEX facts_idx SET (track_changes = 'ctid');

DO $$
DECLARE
	deadline timestamptz := clock_timestamp() + interval '15 seconds';
	settled bool := false;
BEGIN
	WHILE clock_timestamp() < deadline LOOP
		SELECT t.triggers AND t.complete AND t.heap_free INTO settled
		FROM sift.col_tracking('facts_idx') t;
		EXIT WHEN settled;
		PERFORM pg_sleep(0.05);
	END LOOP;
	IF NOT settled THEN
		RAISE EXCEPTION 'SIFT_MK_TRACK_SEAL did not re-seal facts_idx after ALTER INDEX';
	END IF;
END $$;

SET enable_seqscan = off;
SELECT count(*) = 14000 AS rows_match, sum(val)::bigint = 112000000 AS sum_match
FROM facts WHERE entity_id >= 1;
RESET enable_seqscan;

-- 3. dirty_granules in sift.status() across clean, L0 slab, pend_del, and delvec states
SET sift.async_maintenance = off;
DO $$
DECLARE
	deadline timestamptz := clock_timestamp() + interval '15 seconds';
	dg int8 := -1;
BEGIN
	WHILE clock_timestamp() < deadline LOOP
		PERFORM sift.merge('facts_idx', true);
		SELECT dirty_granules INTO dg FROM sift.status('facts_idx');
		EXIT WHEN dg = 0;
		PERFORM pg_sleep(0.05);
	END LOOP;
	IF dg <> 0 THEN
		RAISE EXCEPTION 'facts_idx dirty_granules stayed %', dg;
	END IF;
END $$;

VACUUM facts;
SELECT dirty_granules = 0 AS clean_zero FROM sift.status('facts_idx');

INSERT INTO facts
SELECT 20000 + i, (i % 16) + 1, date '2025-01-15', i
FROM generate_series(1, 32) i;
SELECT dirty_granules > 0 AS slab_dirty FROM sift.status('facts_idx');

SELECT sift.promote('facts_idx') >= 0 AS promoted_first_slab;
INSERT INTO facts
SELECT 20100 + i, (i % 16) + 1, date '2025-01-16', i
FROM generate_series(1, 32) i;
SELECT sift.merge('facts_idx', true) >= 0 AS merged_slabs;
SELECT dirty_granules = 0 AS after_slab_maintain FROM sift.status('facts_idx');

-- Sparse delete (<10%) moves from pend_del to delvec on VACUUM without rewriting the part
DELETE FROM facts WHERE id IN (101, 1001, 5001, 10001, 15001);
SELECT dirty_rows > 0 AS pend_del_rows, dirty_granules > 0 AS pend_del_dirty FROM sift.status('facts_idx');

VACUUM facts;
SELECT dirty_rows = 0 AS dv_no_pend_rows, dirty_granules > 0 AS delvec_dirty FROM sift.status('facts_idx');

-- Crossing rewrite threshold (>=10%) lets VACUUM compact away all dirty granules
DELETE FROM facts WHERE id % 7 = 0;
VACUUM facts;
SELECT dirty_granules = 0 AS after_delete_maintain FROM sift.status('facts_idx');

-- 4. Non-F2 indexes report dirty_granules AS NULL
CREATE TABLE quotes (id int, body text);
INSERT INTO quotes VALUES (1, 'hospitality review analytics');
CREATE INDEX quotes_idx ON quotes USING sift (body);
SELECT am, dirty_granules IS NULL AS bm25_dirty_null FROM sift.status('quotes_idx');

DROP TABLE quotes, facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
