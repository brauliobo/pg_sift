-- Verify 3-tier inline AggAcc COUNT(DISTINCT), SiftFusedDistinct + unnest cost fix,
-- and composite-PK / 1:1 injective-map SAGG_COUNT_ROWS / COUNT(*) rewrites.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE FUNCTION check_parity(q text) RETURNS TABLE (pushed boolean, differs bigint) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	pushed := false;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		pushed := pushed OR l ~ 'Custom Scan \(Sift Aggregate\)';
	END LOOP;
	EXECUTE 'CREATE TEMP TABLE got_res ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE want_res ON COMMIT DROP AS ' || q;
	RESET sift.enable_agg;
	EXECUTE 'SELECT count(*) FROM ((TABLE got_res EXCEPT ALL TABLE want_res) UNION ALL (TABLE want_res EXCEPT ALL TABLE got_res)) d' INTO differs;
	DROP TABLE got_res, want_res;
	RETURN NEXT;
END $$;

CREATE FUNCTION explain_peak_bytes(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text; m text[];
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		m := regexp_match(l, 'peak ([0-9.]+) (kB|MB|bytes) of ');
		IF m IS NOT NULL THEN
			IF m[2] = 'MB' THEN RETURN round(m[1]::numeric * 1024 * 1024)::int;
			ELSIF m[2] = 'kB' THEN RETURN round(m[1]::numeric * 1024)::int;
			ELSE RETURN m[1]::int;
			END IF;
		END IF;
	END LOOP;
	RETURN -1;
END $$;

-- 1. 3-tier inline AggAcc COUNT(DISTINCT): Tier 0 (1..3 values, <6 MB peak on 40,000 groups),
-- Tier 1 (4..32), Tier 2 (dense bitset), Tier 3 (spillable SiftDu64G under tight work_mem), NULLs, negative ints.
CREATE TABLE events (
	id int PRIMARY KEY,
	grp_t0 int NOT NULL,
	grp_t1 int NOT NULL,
	grp_t2 int NOT NULL,
	grp_t3 int NOT NULL,
	v_t0 bigint,
	v_t1 int,
	v_t2 int,
	v_t3 bigint,
	f int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO events
SELECT i,
       i % 40000,
       i % 2000,
       i % 200,
       i % 100,
       CASE WHEN i % 29 = 0 THEN NULL
            WHEN i % 3 = 0 THEN -((i % 40000)::bigint) - 1
            WHEN i % 5 = 0 THEN 0
            ELSE (i % 40000)::bigint * 1000003 END,
       CASE WHEN i % 19 = 0 THEN NULL ELSE (i % 15) - 7 END,
       CASE WHEN i % 23 = 0 THEN NULL ELSE (i % 120) - 40 END,
       CASE WHEN i % 17 = 0 THEN NULL ELSE (hashint4(i) & 2147483647)::bigint * 999983 - 500000000000 END,
       i % 8
FROM generate_series(1, 80000) i; -- 80,000 rows give 40,000 Tier 0 groups (1..2 distinct values each) to verify low peak memory
CREATE INDEX events_col ON events USING sift_col (id, grp_t0, grp_t1, grp_t2, grp_t3, v_t0, v_t1, v_t2, v_t3, f);
VACUUM (FREEZE, ANALYZE) events;

SET work_mem = '64MB';
-- Tier 0: 40,000 groups with 1..2 distinct values each -> inline in AggAcc, < 8 MB peak memory
SELECT explain_peak_bytes('SELECT grp_t0, count(DISTINCT v_t0) FROM events GROUP BY grp_t0') BETWEEN 1 AND 8192 * 1024 AS tier0_low_mem;
SELECT * FROM check_parity('SELECT grp_t0, count(DISTINCT v_t0) FROM events GROUP BY grp_t0');
SELECT * FROM check_parity('SELECT grp_t1, count(DISTINCT v_t1) FROM events GROUP BY grp_t1');
SELECT * FROM check_parity('SELECT grp_t2, count(DISTINCT v_t2) FROM events GROUP BY grp_t2');
SELECT * FROM check_parity('SELECT grp_t3, count(DISTINCT v_t3) FROM events GROUP BY grp_t3');

-- Tight work_mem spill across all tiers (including NULL-only groups)
SET work_mem = '64kB';
SET hash_mem_multiplier = 1;
SELECT * FROM check_parity('SELECT grp_t0, count(DISTINCT v_t0) FROM events GROUP BY grp_t0');
SELECT * FROM check_parity('SELECT grp_t2, count(DISTINCT v_t2) FROM events GROUP BY grp_t2');
SELECT * FROM check_parity('SELECT grp_t3, count(DISTINCT v_t3) FROM events GROUP BY grp_t3');
RESET work_mem;
RESET hash_mem_multiplier;

-- 2. SiftFusedDistinct: 8 filtered COUNT(DISTINCT) arms sharing v_t0 / v_t2 (grouped + ungrouped + tight work_mem)
SELECT * FROM check_parity($$
	SELECT grp_t1,
	       count(DISTINCT v_t0) AS all_d,
	       count(DISTINCT v_t0) FILTER (WHERE f = 0) AS f0,
	       count(DISTINCT v_t0) FILTER (WHERE f = 1) AS f1,
	       count(DISTINCT v_t0) FILTER (WHERE f IN (1, 2)) AS f12,
	       count(DISTINCT v_t0) FILTER (WHERE f >= 3) AS f3p,
	       count(DISTINCT v_t0) FILTER (WHERE f < 4) AS f03,
	       count(DISTINCT v_t0) FILTER (WHERE v_t1 > 0) AS pos_t1,
	       count(DISTINCT v_t0) FILTER (WHERE f = 7 AND v_t2 >= 0) AS f7p
	FROM events GROUP BY grp_t1
$$);

-- Ungrouped fused distinct
SELECT * FROM check_parity($$
	SELECT count(DISTINCT v_t2) AS all_d,
	       count(DISTINCT v_t2) FILTER (WHERE f = 0) AS f0,
	       count(DISTINCT v_t2) FILTER (WHERE f = 1) AS f1,
	       count(DISTINCT v_t2) FILTER (WHERE f IN (2, 3)) AS f23,
	       count(DISTINCT v_t2) FILTER (WHERE f >= 4) AS f4p,
	       count(DISTINCT v_t2) FILTER (WHERE v_t1 IS NULL) AS null_t1,
	       count(DISTINCT v_t2) FILTER (WHERE f <> 5) AS nf5
	FROM events
$$);

-- Fused distinct under tight work_mem spill
SET work_mem = '64kB';
SET hash_mem_multiplier = 1;
SET sift.agg_force = on;
SELECT * FROM check_parity($$
	SELECT grp_t1,
	       count(DISTINCT v_t0) AS all_d,
	       count(DISTINCT v_t0) FILTER (WHERE f = 0) AS f0,
	       count(DISTINCT v_t0) FILTER (WHERE f = 1) AS f1,
	       count(DISTINCT v_t0) FILTER (WHERE f IN (1, 2)) AS f12,
	       count(DISTINCT v_t0) FILTER (WHERE f >= 3) AS f3p,
	       count(DISTINCT v_t0) FILTER (WHERE f < 4) AS f03
	FROM events GROUP BY grp_t1
$$);
RESET sift.agg_force;
RESET work_mem;
RESET hash_mem_multiplier;

-- Parallel execution across Tier 0..3 & SiftFusedDistinct
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SELECT * FROM check_parity('SELECT grp_t0, count(DISTINCT v_t0) FROM events GROUP BY grp_t0');
SELECT * FROM check_parity($$
	SELECT grp_t1,
	       count(DISTINCT v_t0) AS all_d,
	       count(DISTINCT v_t0) FILTER (WHERE f = 0) AS f0,
	       count(DISTINCT v_t0) FILTER (WHERE f = 1) AS f1,
	       count(DISTINCT v_t0) FILTER (WHERE f IN (1, 2)) AS f12,
	       count(DISTINCT v_t0) FILTER (WHERE f >= 3) AS f3p,
	       count(DISTINCT v_t0) FILTER (WHERE f < 4) AS f03
	FROM events GROUP BY grp_t1
$$);
RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
RESET min_parallel_index_scan_size;

-- 3. Composite-PK / 1:1 injective-map SAGG_COUNT_ROWS & COUNT(*) rewrites + negative cases
CREATE TABLE items (
	dim1_id int NOT NULL,
	entity_id int NOT NULL,
	code int,
	metrics jsonb,
	PRIMARY KEY (dim1_id, entity_id)
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX items_dim1_code_uq ON items (dim1_id, code);
INSERT INTO items
SELECT i % 5, i,
       CASE WHEN i % 7 = 0 THEN NULL ELSE i END,
       jsonb_build_array(jsonb_build_object('cat', 'k' || i % 3, 'score', i % 10),
                         jsonb_build_object('cat', 'k' || (i + 1) % 3, 'score', (i * 3) % 10))
FROM generate_series(1, 5000) i;
CREATE INDEX items_col ON items USING sift_col (dim1_id, entity_id, code, metrics) WITH (paths = 'metrics[]{cat text, score float8}');
VACUUM (FREEZE, ANALYZE) items;

CREATE FUNCTION pushed_aggs(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; aggs text; rows_ text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (VERBOSE, COSTS OFF) ' || q LOOP
		IF l LIKE '%Aggregates:%' THEN aggs := regexp_replace(btrim(l), 'DISTINCT \w+\.', 'DISTINCT ', 'g'); END IF;
		IF l LIKE '%Distinct Row Key:%' THEN rows_ := substring(l FROM 'Distinct Row Key: (.*)$'); END IF;
	END LOOP;
	RETURN coalesce(aggs || coalesce(' / rows: ' || rows_, ''), 'no SiftAgg');
END $$;

-- Valid composite PK fixed by GROUP BY -> COUNT(*) (0 distinct memory)
SELECT * FROM check_parity('SELECT dim1_id, count(DISTINCT entity_id) FROM items GROUP BY dim1_id');

-- Valid composite PK fixed by equality predicate -> COUNT(*) (0 bytes peak memory) & injective map entity_id::bigint -> COUNT(*)
SELECT explain_peak_bytes('SELECT count(DISTINCT entity_id) AS c1, count(DISTINCT entity_id::bigint) AS c2 FROM items WHERE dim1_id = 2') = 0 AS rewritten_zero_mem;
SELECT * FROM check_parity('SELECT count(DISTINCT entity_id) AS c1, count(DISTINCT entity_id::bigint) AS c2 FROM items WHERE dim1_id = 2');

-- Valid composite PK in unnest with equality predicate -> SAGG_COUNT_ROWS
SELECT pushed_aggs('SELECT m.cat, count(DISTINCT i.entity_id) AS c1, count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 5) AS c2 FROM items i, jsonb_to_recordset(i.metrics) m(cat text, score float8) WHERE i.dim1_id = 2 GROUP BY m.cat');
SELECT * FROM check_parity('SELECT m.cat, count(DISTINCT i.entity_id) AS c1, count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 5) AS c2 FROM items i, jsonb_to_recordset(i.metrics) m(cat text, score float8) WHERE i.dim1_id = 2 GROUP BY m.cat');

-- Negative 1: other PK column NOT fixed -> keeps distinct set (peak memory > 0)
SELECT explain_peak_bytes('SELECT count(DISTINCT entity_id) FROM items') > 0 AS unfixed_uses_distinct_set;
SELECT * FROM check_parity('SELECT count(DISTINCT entity_id) FROM items');

-- Negative 2: ROLLUP drops dim1_id in coarser set -> keeps distinct set
SELECT * FROM check_parity('SELECT dim1_id, count(DISTINCT entity_id) FROM items GROUP BY ROLLUP (dim1_id)');

-- Negative 3: nullable unique column preserves COUNT(col) non-null semantics (does NOT become count(*))
SELECT explain_peak_bytes('SELECT count(DISTINCT code) FROM items WHERE dim1_id = 2') > 0 AS nullable_uses_distinct_set;
SELECT * FROM check_parity('SELECT dim1_id, count(DISTINCT code) FROM items GROUP BY dim1_id');

-- 6+ fused filtered COUNT(DISTINCT) over unnest (tests HEAVY_AGG_PAIR_FACTOR cost fix -> Sift Aggregate chosen)
SELECT (pushed_aggs($$
	SELECT m.cat,
	       count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 0) AS s0,
	       count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 2) AS s2,
	       count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 4) AS s4,
	       count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 5) AS s5,
	       count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 6) AS s6,
	       count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 8) AS s8
	FROM items i, jsonb_to_recordset(i.metrics) m(cat text, score float8)
	GROUP BY m.cat
$$) <> 'no SiftAgg') AS unnest_fused_pushed;
SELECT * FROM check_parity($$
	SELECT m.cat,
	       count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 0) AS s0,
	       count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 2) AS s2,
	       count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 4) AS s4,
	       count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 5) AS s5,
	       count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 6) AS s6,
	       count(DISTINCT i.entity_id) FILTER (WHERE m.score >= 8) AS s8
	FROM items i, jsonb_to_recordset(i.metrics) m(cat text, score float8)
	GROUP BY m.cat
$$);

DROP FUNCTION pushed_aggs(text);
DROP FUNCTION explain_peak_bytes(text);
DROP FUNCTION check_parity(text);
DROP TABLE items, events;
DROP EXTENSION pg_sift;
