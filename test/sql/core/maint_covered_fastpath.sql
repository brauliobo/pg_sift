-- Coalescing SIFT_MK_COMPACT_PART (kind 3) across P1 and P2 widens part_id to 0 (whole relation), after which covered() fast-path coalesces further partition requests without taking the exclusive lock or bumping seq.
CREATE EXTENSION pg_sift CASCADE;
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = on;

CREATE TABLE items (k int, v int) USING sift_table;
SELECT sift._test_maint_workers_hold(256) > 0 AS workers_held;

SELECT locked_coalesced AS lc0, fast_coalesced AS fc0, seq AS s0 FROM sift._test_maint_queue_diag() \gset
SELECT sift._test_maint_enqueue_part('items', 3, 1) AS enq_p1;
SELECT sift._test_maint_enqueue_part('items', 3, 2) AS enq_p2;
SELECT locked_coalesced - :lc0 AS lc_after_widen,
       fast_coalesced - :fc0 AS fc_after_widen,
       seq AS s1
FROM sift._test_maint_queue_diag() \gset
SELECT :lc_after_widen = 1 AS widened_coalesced_once;

DO $$
BEGIN
	FOR p IN 1..500 LOOP
		IF sift._test_maint_enqueue_part('items', 3, p) <> 'coalesced' THEN
			RAISE EXCEPTION 'expected coalesced for part %', p;
		END IF;
	END LOOP;
END $$;

SELECT locked_coalesced - :lc0 = 1 AS locked_coalesced_stayed_1,
       fast_coalesced - :fc0 = 500 AS fast_coalesced_500,
       seq = :s1 AS seq_stayed_flat
FROM sift._test_maint_queue_diag();

SELECT sift._test_maint_workers_hold(0) AS workers_released;
DROP TABLE items;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
