-- Wave 9 Track 4B: T4-4 (zero-copy aggregate input vectors across encodings),
-- T4-6 (shared cell/range matching across per-fact preagg consumers),
-- T4-13 (L0 projected decode on wide table with narrow aggregate),
-- T4-17 (O(1) active-lane bitmask work stealing on skewed parallel partitions).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';

CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS pg_sift_test;

CREATE FUNCTION w9_t4b_parity(label text, q text, par_workers int)
RETURNS TABLE(case_name text, pushed bool, exact_parity bool, preagg_hits int)
LANGUAGE plpgsql AS $$
DECLARE
	l text;
	is_pushed bool := false;
	pa int := 0;
	diff_a bigint;
	diff_b bigint;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('max_parallel_workers_per_gather', par_workers::text, true);
	IF par_workers > 0 THEN
		PERFORM set_config('parallel_setup_cost', '0', true);
		PERFORM set_config('parallel_tuple_cost', '0', true);
		PERFORM set_config('min_parallel_table_scan_size', '0', true);
		PERFORM set_config('min_parallel_index_scan_size', '0', true);
	ELSE
		PERFORM set_config('parallel_setup_cost', '1000', true);
		PERFORM set_config('parallel_tuple_cost', '0.1', true);
	END IF;

	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift ' THEN
			is_pushed := true;
		END IF;
		pa := pa + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
	END LOOP;
	EXECUTE format('CREATE TEMP TABLE w9_sift ON COMMIT DROP AS %s', q);

	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('enable_seqscan', 'on', true);
	EXECUTE format('CREATE TEMP TABLE w9_pg ON COMMIT DROP AS %s', q);

	SELECT count(*) INTO diff_a FROM (SELECT * FROM w9_sift EXCEPT ALL SELECT * FROM w9_pg) d;
	SELECT count(*) INTO diff_b FROM (SELECT * FROM w9_pg EXCEPT ALL SELECT * FROM w9_sift) d;
	DROP TABLE w9_sift, w9_pg;
	RETURN QUERY SELECT label, is_pushed, (diff_a = 0 AND diff_b = 0), pa;
END $$;

-- T4-4: Multi-encoding table (int2, int4, int8, float8, numeric, dict text, wide text, date, bool, NULLs).
CREATE TABLE w9_enc_tbl (
	id int PRIMARY KEY,
	k_i2 smallint,
	k_i4 int,
	k_i8 bigint,
	v_f8 float8,
	v_num numeric(12,2),
	s_dict text,
	s_wide text,
	d_day date,
	b_flag boolean
) WITH (autovacuum_enabled = false);

INSERT INTO w9_enc_tbl
SELECT
	g,
	CASE WHEN g % 23 = 0 THEN NULL ELSE (g % 11)::smallint END,
	CASE WHEN g % 19 = 0 THEN NULL ELSE g % 29 END,
	CASE WHEN g % 31 = 0 THEN NULL ELSE (g * 37)::bigint END,
	CASE WHEN g % 17 = 0 THEN NULL ELSE ((g * 7) % 500) / 4.0 END,
	CASE WHEN g % 13 = 0 THEN NULL ELSE round((((g * 11) % 900) / 3.0)::numeric, 2) END,
	CASE WHEN g % 29 = 0 THEN NULL ELSE 'code_' || (g % 8) END,
	CASE WHEN g % 37 = 0 THEN NULL ELSE 'long_payload_prefix_' || (g % 1200) || '_tail' END,
	DATE '2025-01-01' + (g % 90),
	(g % 2 = 0)
FROM generate_series(1, 16384) g;

CREATE INDEX w9_enc_col ON w9_enc_tbl USING sift_col (
	k_i2, k_i4, k_i8, v_f8, v_num, s_dict, s_wide, d_day, b_flag
) WITH (key_order = 'k_i2, d_day');
VACUUM (FREEZE, ANALYZE) w9_enc_tbl;

SELECT * FROM w9_t4b_parity('T4_4_all_encodings',
	$$SELECT s_dict, b_flag,
	         count(*),
	         sum(k_i4),
	         sum(k_i8),
	         round(sum(v_f8)::numeric, 2),
	         sum(v_num),
	         min(d_day),
	         max(s_wide),
	         count(DISTINCT s_dict)
	  FROM w9_enc_tbl
	  GROUP BY s_dict, b_flag
	  ORDER BY s_dict NULLS LAST, b_flag$$, 0);

-- T4-6: Multi-measure per-fact preaggregation with multiple distinct consumers and period range join.
CREATE TABLE w9_pa_fact (
	id bigint PRIMARY KEY,
	grp_id bigint NOT NULL,
	ev_date date NOT NULL,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE w9_pa_periods (
	p_label text NOT NULL,
	d_lo date NOT NULL,
	d_hi date NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w9_pa_periods VALUES
	('P1', DATE '2025-01-01', DATE '2025-02-28'),
	('P2', DATE '2025-03-01', DATE '2025-04-30'),
	('P3', DATE '2025-02-01', DATE '2025-03-31');

INSERT INTO w9_pa_fact
SELECT
	g,
	CASE WHEN g <= 4096 THEN 1 WHEN g <= 8192 THEN 2 ELSE 10 + (g % 20) END,
	DATE '2025-01-01' + ((g * 119) / 12288),
	format('{"m1":%s,"m2":%s,"m3":%s}',
		round((4.0 + (g % 51) * 0.1)::numeric, 1),
		round((5.0 + ((g * 3) % 41) * 0.1)::numeric, 1),
		round((3.0 + ((g * 7) % 61) * 0.1)::numeric, 1))::jsonb
FROM generate_series(1, 12288) g;

CREATE INDEX w9_pa_col ON w9_pa_fact USING sift_col (
	id, grp_id, ev_date, doc
) WITH (
	key_order = 'grp_id, ev_date',
	paths = 'doc.* float8',
	buckets = 'doc.*: [6.0, 8.0]'
);
VACUUM (FREEZE, ANALYZE) w9_pa_fact, w9_pa_periods;

SELECT case_name, pushed, exact_parity, preagg_hits > 0 AS preagg_used
FROM w9_t4b_parity('T4_6_multi_measure_per_fact_preagg',
	$$SELECT p.p_label,
	         r.key,
	         round(avg((r.value #>> '{}')::float8)::numeric, 4) AS avg_v,
	         count(DISTINCT f.id) AS n_facts,
	         count(DISTINCT f.grp_id) AS n_grps,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi,
	         count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0) AS n_lo
	  FROM w9_pa_fact f
	  JOIN w9_pa_periods p ON f.ev_date BETWEEN p.d_lo AND p.d_hi
	  CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	  GROUP BY p.p_label, r.key
	  ORDER BY p.p_label, r.key$$, 0);

-- T4-13: Wide table with fresh L0 rows (compact + columnar micro-slabs) + narrow aggregate projection.
CREATE TABLE w9_l0_wide (
	id int PRIMARY KEY,
	grp_c int NOT NULL,
	v_num bigint NOT NULL,
	c01 text, c02 text, c03 text, c04 text, c05 text,
	c06 text, c07 text, c08 text, c09 text, c10 text,
	c11 text, c12 text, c13 text, c14 text
) WITH (autovacuum_enabled = false);

CREATE INDEX w9_l0_wide_col ON w9_l0_wide USING sift_col (
	grp_c, v_num, c01, c02, c03, c04, c05, c06, c07, c08, c09, c10, c11, c12, c13, c14
);

-- Small batch (< 16 rows -> compact L0 slab) + medium batch (64 rows -> columnar L0 slab)
INSERT INTO w9_l0_wide
SELECT g, g % 5, g * 10,
       repeat('x', 40), repeat('y', 40), repeat('z', 40), repeat('w', 40), repeat('v', 40),
       repeat('u', 40), repeat('t', 40), repeat('s', 40), repeat('r', 40), repeat('q', 40),
       repeat('p', 40), repeat('o', 40), repeat('n', 40), repeat('m', 40)
FROM generate_series(1, 10) g;

INSERT INTO w9_l0_wide
SELECT g, g % 5, g * 10,
       repeat('x', 40), repeat('y', 40), repeat('z', 40), repeat('w', 40), repeat('v', 40),
       repeat('u', 40), repeat('t', 40), repeat('s', 40), repeat('r', 40), repeat('q', 40),
       repeat('p', 40), repeat('o', 40), repeat('n', 40), repeat('m', 40)
FROM generate_series(11, 74) g;

SELECT l0_slabs > 0 AS t4_13_has_l0_slabs FROM sift.status('w9_l0_wide_col');

SELECT case_name, pushed, exact_parity
FROM w9_t4b_parity('T4_13_l0_wide_narrow_agg',
	$$SELECT grp_c, count(*), sum(v_num)
	  FROM w9_l0_wide
	  WHERE grp_c >= 1
	  GROUP BY grp_c
	  ORDER BY grp_c$$, 0);

-- T4-17: Skewed partitions in parallel exercising O(1) active-lane morsel stealing.
CREATE TABLE w9_par_skew (
	id int PRIMARY KEY,
	part_k int NOT NULL,
	grp_k int NOT NULL,
	val_i bigint NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w9_par_skew
SELECT
	g,
	CASE WHEN g <= 28000 THEN 0 ELSE 1 + (g % 7) END,
	g % 64,
	(g * 19) % 5000
FROM generate_series(1, 32768) g;

CREATE INDEX w9_par_skew_col ON w9_par_skew USING sift_col (part_k, grp_k, val_i)
WITH (key_order = 'part_k, grp_k');
VACUUM (FREEZE, ANALYZE) w9_par_skew;

SELECT case_name, pushed, exact_parity
FROM w9_t4b_parity('T4_17_parallel_skew_morsel',
	$$SELECT part_k, grp_k % 8 AS bucket, count(*), sum(val_i), min(val_i), max(val_i)
	  FROM w9_par_skew
	  GROUP BY part_k, grp_k % 8
	  ORDER BY part_k, bucket$$, 4);

DROP FUNCTION w9_t4b_parity(text, text, int);
DROP TABLE w9_enc_tbl, w9_pa_fact, w9_pa_periods, w9_l0_wide, w9_par_skew;
RESET timezone;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
DROP EXTENSION pg_sift_test, pg_sift;
