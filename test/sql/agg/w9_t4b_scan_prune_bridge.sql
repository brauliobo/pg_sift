-- Wave 9 Track 4B: T4-3 (bitmap-decided filters + deletes), T4-11 (single-pass pruning + JSONB exceptions),
-- T4-12 (two-stage late materialization on selective residual predicates), T4-18 (bridge scan single TID/DV decode).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';

CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS pg_sift_test;

CREATE FUNCTION w9_t4b_check(label text, q text)
RETURNS TABLE(case_name text, pushed bool, exact_parity bool)
LANGUAGE plpgsql AS $$
DECLARE
	l text;
	is_pushed bool := false;
	diff_a bigint;
	diff_b bigint;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('enable_seqscan', 'off', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift ' THEN
			is_pushed := true;
		END IF;
	END LOOP;
	EXECUTE format('CREATE TEMP TABLE w9_sift ON COMMIT DROP AS %s', q);

	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('enable_seqscan', 'on', true);
	EXECUTE format('CREATE TEMP TABLE w9_pg ON COMMIT DROP AS %s', q);

	SELECT count(*) INTO diff_a FROM (SELECT * FROM w9_sift EXCEPT ALL SELECT * FROM w9_pg) d;
	SELECT count(*) INTO diff_b FROM (SELECT * FROM w9_pg EXCEPT ALL SELECT * FROM w9_sift) d;
	DROP TABLE w9_sift, w9_pg;
	RETURN QUERY SELECT label, is_pushed, (diff_a = 0 AND diff_b = 0);
END $$;

-- 24,576 rows (3 granules) with multi-column keys, wide payloads, JSONB exceptions, and text body for bridge scans.
CREATE TABLE w9_scan_fact (
	id int PRIMARY KEY,
	grp_k int NOT NULL,
	filt_k int NOT NULL,
	tag_s text NOT NULL,
	val_i bigint NOT NULL,
	val_f float8 NOT NULL,
	pay_a text NOT NULL,
	pay_b text NOT NULL,
	doc jsonb NOT NULL,
	body text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w9_scan_fact
SELECT
	g,
	(g - 1) / 8192,
	g % 32,
	'tag_' || (g % 16),
	((g - 1) / 8192) * 10000 + ((g * 17) % 1000),
	((g * 13) % 1000) / 10.0,
	repeat('a' || (g % 9), 24),
	repeat('b' || (g % 7), 24),
	CASE
		WHEN g % 500 = 0 THEN jsonb_build_object('k', 'non_numeric', 'p', 'exc')
		WHEN g % 700 = 0 THEN jsonb_build_object('k', jsonb_build_array(1, 2), 'p', 'arr')
		ELSE jsonb_build_object('k', g % 40, 'p', 'v' || (g % 5))
	END,
	concat_ws(' ',
		CASE WHEN g % 3 = 0 THEN 'tok_common' END,
		CASE WHEN g % 40 = 0 THEN 'tok_mid' END,
		CASE WHEN g % 250 = 0 THEN 'tok_rare' END,
		'base'
	)
FROM generate_series(1, 24576) g;

CREATE INDEX w9_scan_bm ON w9_scan_fact USING sift (body);
CREATE INDEX w9_scan_col ON w9_scan_fact USING sift_col (
	grp_k, filt_k, tag_s, val_i, val_f, pay_a, pay_b, doc
) WITH (
	key_order = 'grp_k, filt_k',
	paths = 'doc.k int8, doc.p astext'
);
VACUUM (FREEZE, ANALYZE) w9_scan_fact;

-- Introduce deletes (DV bitmaps) to exercise bitmap-decided filters + deletes (T4-3) and bridge deletes (T4-18).
DELETE FROM w9_scan_fact WHERE id % 9 = 0;

-- T4-3: Fully decided predicates + deletes bypass per-row scalar verdicts.
SELECT sift._test_f2_scan_counters(true) IS NOT NULL AS reset_ok;
SELECT * FROM w9_t4b_check('T4_3_bitmap_decided_deletes',
	$$SELECT grp_k, count(*), sum(val_i), round(sum(val_f)::numeric, 2)
	  FROM w9_scan_fact
	  WHERE filt_k IN (3, 7, 11)
	  GROUP BY grp_k
	  ORDER BY grp_k$$);
SELECT (c[9] > 0) AS t4_3_compressed_used
FROM (SELECT sift._test_f2_scan_counters(true) AS c) s;

-- T4-11: Selective multi-column predicates + JSONB exceptions prune granules without repeated exception work.
SELECT * FROM w9_t4b_check('T4_11_prune_multpred_exc',
	$$SELECT tag_s, count(*), sum(val_i)
	  FROM w9_scan_fact
	  WHERE val_i BETWEEN 10000 AND 10500 AND filt_k = 5 AND (doc->>'k')::bigint = 13
	  GROUP BY tag_s
	  ORDER BY tag_s$$);
SELECT (c[3] > 0 OR c[7] > 0) AS t4_11_granules_pruned
FROM (SELECT sift._test_f2_scan_counters(true) AS c) s;

-- T4-12: Selective residual predicate eliminates rows before decoding payload columns (pay_a, pay_b).
SELECT * FROM w9_t4b_check('T4_12_late_mat_residual_zero',
	$$SELECT pay_a, pay_b, count(*), sum(val_i)
	  FROM w9_scan_fact
	  WHERE tag_s LIKE 'tag_1%' AND val_i = 999999
	  GROUP BY pay_a, pay_b
	  ORDER BY pay_a, pay_b$$);
SELECT * FROM w9_t4b_check('T4_12_late_mat_residual_sparse',
	$$SELECT pay_a, count(*), sum(val_i)
	  FROM w9_scan_fact
	  WHERE grp_k = 2 AND (doc->>'p') = 'v3' AND val_i % 199 = 0
	  GROUP BY pay_a
	  ORDER BY pay_a$$);
SELECT (c[10] > 0 OR c[3] > 0) AS t4_12_late_or_zone_skipped
FROM (SELECT sift._test_f2_scan_counters(true) AS c) s;

-- T4-18: Bridge scan with deleted rows (pending deletes before VACUUM + DV bitmaps after VACUUM).
SELECT * FROM w9_t4b_check('T4_18_bridge_pend_del',
	$$SELECT grp_k, count(*), sum(val_i)
	  FROM w9_scan_fact
	  WHERE body @@> 'tok_mid' AND filt_k < 16
	  GROUP BY grp_k
	  ORDER BY grp_k$$);

VACUUM (ANALYZE) w9_scan_fact;
DELETE FROM w9_scan_fact WHERE id % 17 = 0;

SELECT * FROM w9_t4b_check('T4_18_bridge_dv_and_pend',
	$$SELECT grp_k, count(*), sum(val_i), min(tag_s)
	  FROM w9_scan_fact
	  WHERE body @@> 'tok_rare' AND filt_k < 24
	  GROUP BY grp_k
	  ORDER BY grp_k$$);

DROP FUNCTION w9_t4b_check(text, text);
DROP TABLE w9_scan_fact;
RESET timezone;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
DROP EXTENSION pg_sift_test, pg_sift;
