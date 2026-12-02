-- Format-2 regression coverage for Batch 19B:
--   1. Spilled two-level spine hash (TwoHash): disjoint spill partition bits + recursive
--      repartitioning for oversized/skewed spine partitions (INNER, LEFT, IS NOT DISTINCT FROM).
--   2. Tight-budget COUNT(DISTINCT) spilling cleanly for both fused multi-arm FILTER
--      (SiftFusedDistinct) and grouped integer distinct (SiftDu64G).
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;

SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SET sift.agg_force = on;

CREATE FUNCTION same(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a bigint; n bigint;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE format('CREATE TEMP TABLE r_on AS %s', q);
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE r_off AS %s', q);
	RESET sift.enable_agg;
	SELECT count(*) INTO a FROM ((TABLE r_on EXCEPT TABLE r_off) UNION ALL (TABLE r_off EXCEPT TABLE r_on)) d;
	SELECT count(*) INTO n FROM r_off;
	DROP TABLE r_on, r_off;
	RETURN a = 0 AND n > 0 AND sift_helpers.plan_is_agg_scan(q);
END $$;

-- 1. Two-level aggregate with spilled spine (skewed + many distinct keys + unmatched + NULLs)
CREATE TABLE events (
	id int PRIMARY KEY,
	grp int,
	cat int,
	val float8
) WITH (autovacuum_enabled = false);

INSERT INTO events
SELECT i,
       CASE WHEN i % 29 = 0 THEN NULL ELSE i % 900 END,
       i % 7,
       ((i * 37) % 100) / 10.0
FROM generate_series(1, 2400) i;

CREATE INDEX events_col ON events USING sift_col (id, grp, cat, val);
VACUUM (FREEZE, ANALYZE) events;

-- Analyze spine while tiny so planner accepts the two-level spine plan at work_mem = 64kB,
-- then populate enough rows (distinct + heavily skewed key 7 + unmatched keys + NULLs) to spill
-- well past 64kB and trigger recursive repartitioning + heavy-hitter chunk fallback.
CREATE TABLE spine_rows (
	k int,
	bucket text,
	tag text,
	pad text
) WITH (autovacuum_enabled = false);

INSERT INTO spine_rows
SELECT i, 'b' || (i % 5), 'ok', repeat('x', 120)
FROM generate_series(1, 8) i;
ANALYZE spine_rows;

INSERT INTO spine_rows
SELECT i, 'b' || (i % 6), CASE WHEN i % 11 = 0 THEN 'skip' ELSE 'ok' END, repeat('p', 120)
FROM generate_series(9, 1400) i;

INSERT INTO spine_rows
SELECT 7, 'skew_' || (i % 3), CASE WHEN i % 5 = 0 THEN 'skip' ELSE 'ok' END, repeat('s', 120)
FROM generate_series(1, 700) i;

INSERT INTO spine_rows
SELECT NULL::int, 'null_b', 'ok', repeat('n', 120)
FROM generate_series(1, 40) i;

SET work_mem = '64kB';
SET hash_mem_multiplier = 1;

-- INNER JOIN spilled spine
SELECT same($q$
	SELECT sp.bucket, count(*) AS cells, round(avg(c.a)::numeric, 6) AS avg_a, sum(c.n)::bigint AS tot_n
	FROM spine_rows sp
	JOIN (SELECT id, grp, avg(val) AS a, count(*) AS n FROM events GROUP BY id, grp) c
	  ON c.grp = sp.k
	GROUP BY sp.bucket
$q$) AS two_spill_inner;

-- LEFT JOIN spilled spine (preserves unmatched spine rows and NULL keys)
SELECT same($q$
	SELECT sp.bucket, count(*) AS rows_in, count(c.id) AS matched, round(avg(c.a)::numeric, 6) AS avg_a, count(DISTINCT c.id) AS ids
	FROM spine_rows sp
	LEFT JOIN (SELECT id, grp, avg(val) AS a FROM events GROUP BY id, grp) c
	  ON c.grp = sp.k
	GROUP BY sp.bucket
$q$) AS two_spill_left;

-- LEFT JOIN spilled spine with IS NOT DISTINCT FROM and extra join condition
SELECT same($q$
	SELECT sp.bucket, count(*) AS rows_in, count(c.id) AS matched, round(sum(c.s)::numeric, 6) AS tot_s
	FROM spine_rows sp
	LEFT JOIN (SELECT id, grp, sum(val) AS s FROM events GROUP BY id, grp) c
	  ON c.grp IS NOT DISTINCT FROM sp.k AND sp.tag = 'ok'
	GROUP BY sp.bucket
$q$) AS two_spill_left_ndf_qual;

-- 2. Tight-budget COUNT(DISTINCT): SiftFusedDistinct (multi-arm FILTER) + SiftDu64G (grouped)
CREATE TABLE dist_items (
	id int PRIMARY KEY,
	grp int NOT NULL,
	v bigint NOT NULL,
	f1 bool NOT NULL,
	f2 bool NOT NULL,
	f3 bool NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO dist_items
SELECT i,
       i % 25,
       ((i * 2654435761::bigint) % 4500),
       i % 2 = 0,
       i % 3 = 0,
       i % 5 = 0
FROM generate_series(1, 14000) i;

CREATE INDEX dist_items_col ON dist_items USING sift_col (grp, v, f1, f2, f3);
VACUUM (FREEZE, ANALYZE) dist_items;

SELECT same($q$
	SELECT grp,
	       count(DISTINCT v) AS d_all,
	       count(DISTINCT v) FILTER (WHERE f1) AS d_f1,
	       count(DISTINCT v) FILTER (WHERE f2) AS d_f2,
	       count(DISTINCT v) FILTER (WHERE f3) AS d_f3,
	       count(DISTINCT v) FILTER (WHERE f1 AND f2) AS d_f12
	FROM dist_items
	GROUP BY grp
$q$) AS fused_distinct_spill;

SELECT same($q$
	SELECT grp, count(DISTINCT v) AS d_v, count(*) AS n
	FROM dist_items
	GROUP BY grp
$q$) AS du64g_distinct_spill;

RESET work_mem;
RESET hash_mem_multiplier;
RESET sift.agg_force;
RESET seq_page_cost;
RESET random_page_cost;
RESET jit;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;

DROP FUNCTION same(text);
DROP TABLE dist_items, spine_rows, events;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift;
