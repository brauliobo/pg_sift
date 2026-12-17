-- Parameterized sift_col AM rescan costing and execution safety:
-- 1. Overlapping uncompacted batches with correlated dimension filters (underestimated keys)
--    and cross-relation skew cohorts (dense / sparse / empty) stay within matched B-tree work bounds
--    and preserve one-pass early exit on out-of-range empty windows.
-- 2. Direct parameterized sift_col rescans preserve exact PG parity across repeated parameters,
--    empty misses, NULL keys, duplicate rows, overlapping periods, and same-transaction DML,
--    while avoiding redundant part scans on repeated identical keys.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA am_rescan;
SET search_path = am_rescan, public;

CREATE UNLOGGED TABLE frames (seq int, bucket int, lane int, retired int, stamp date, weight int);
INSERT INTO frames
SELECT i, i % 1024, i % 23, CASE WHEN i % 13 = 0 THEN i END,
       DATE '2012-01-01' + (i * 17) % 367, i % 43
FROM generate_series(0, 32767) i;

CREATE UNLOGGED TABLE nodes (bucket int PRIMARY KEY, band int, slot int);
INSERT INTO nodes SELECT i, i / 64, i / 64 FROM generate_series(0, 1023) i;

CREATE UNLOGGED TABLE cohorts (cohort int, bucket int, PRIMARY KEY (cohort, bucket));
INSERT INTO cohorts
SELECT c, CASE c WHEN 1 THEN 768 + i + (i = 63)::int WHEN 2 THEN 16 * i ELSE i END
FROM generate_series(1, 3) c CROSS JOIN generate_series(0, 63) i;

VACUUM (FREEZE, ANALYZE) nodes, cohorts, frames;

CREATE INDEX frames_bt ON frames (bucket, lane, stamp, retired);
CREATE INDEX frames_col ON frames USING sift_col (seq, bucket, lane, retired, stamp, weight)
  WITH (key_order = 'bucket, stamp', preagg = 'off');

CREATE PROCEDURE load_batches() LANGUAGE plpgsql AS $$
BEGIN
  FOR n IN 100 .. 127 LOOP
    INSERT INTO frames
    SELECT i, i % 1024, i % 23, NULL, DATE '2012-01-01' + i % 367, 1
    FROM generate_series(n * 1024, n * 1024 + 1023) i;
    COMMIT;
  END LOOP;
END $$;
CALL load_batches();
DROP PROCEDURE load_batches();
ANALYZE frames;

-- Part 1: Correlated dimension filter (estimated 4 vs actual 64) + empty window early exit.
CREATE TEMP TABLE rescan_checks (mode text, label text, loops int, touches int, rows_out int, diff int);
CREATE TEMP TABLE ref_frames AS
SELECT * FROM frames WHERE bucket BETWEEN 768 AND 831 AND retired IS NULL;

CREATE FUNCTION probe_correlated(mode text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  s record;
  q text;
  j jsonb;
  p jsonb;
  idx jsonb;
BEGIN
  FOR s IN SELECT * FROM (VALUES
    ('mixed', DATE '2012-01-15', DATE '2012-01-16'),
    ('empty', DATE '2014-01-15', DATE '2014-01-16')
  ) t(label, lo, hi) LOOP
    q := format(
      'WITH sel AS MATERIALIZED (SELECT bucket FROM nodes WHERE band = 12 AND slot = 12)
       SELECT f.* FROM sel d JOIN frames f ON f.bucket = d.bucket
       WHERE f.stamp BETWEEN %L AND %L AND f.retired IS NULL',
      s.lo, s.hi);
    IF mode = 'single_filter' THEN
      q := replace(q, 'band = 12 AND slot = 12', 'band = 12');
    END IF;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE obs AS ' || q INTO j;
    p := j #> '{0,Plan}';
    idx := jsonb_path_query_first(p, 'strict $.** ? (@."Relation Name" == "frames")');
    INSERT INTO rescan_checks
    SELECT mode, s.label, (idx ->> 'Actual Loops')::int,
           (p ->> 'Shared Hit Blocks')::int + (p ->> 'Shared Read Blocks')::int,
           (SELECT count(*) FROM obs),
           (SELECT count(*) FROM (
             (TABLE obs EXCEPT ALL SELECT * FROM ref_frames WHERE stamp BETWEEN s.lo AND s.hi)
             UNION ALL
             (SELECT * FROM ref_frames WHERE stamp BETWEEN s.lo AND s.hi EXCEPT ALL TABLE obs)
           ) d);
    DROP TABLE obs;
  END LOOP;
END $$;

-- Part 2: Cross-relation skew cohorts (dense 63 / sparse 4 / empty 0, all estimated 4).
CREATE TEMP TABLE skew_checks (cohort int, variant text, keys int, loops int, touches int, rows_out int, diff int);

CREATE FUNCTION probe_skew(c int, mode text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  q text;
  j jsonb;
  p jsonb;
  idx jsonb;
  sc jsonb;
BEGIN
  q := format('SELECT bucket FROM nodes WHERE bucket IN (SELECT bucket FROM cohorts WHERE cohort = %s) AND band = 12', c);
  IF mode = 'duplicate' THEN
    q := q || ' AND band = 12';
  ELSIF mode = 'analyzed' THEN
    EXECUTE 'CREATE TEMP TABLE act_scope AS ' || q;
    ANALYZE act_scope;
    q := 'SELECT bucket FROM act_scope';
  END IF;
  EXECUTE format(
    $q$EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE obs AS
       WITH sel AS MATERIALIZED (%s)
       SELECT f.* FROM sel d JOIN frames f ON f.bucket = d.bucket
       WHERE f.stamp BETWEEN DATE '2012-01-15' AND DATE '2012-01-16' AND f.retired IS NULL$q$,
    q) INTO j;
  p := j #> '{0,Plan}';
  idx := jsonb_path_query_first(p, 'strict $.** ? (@."Relation Name" == "frames")');
  sc := jsonb_path_query_first(p, 'strict $.** ? (@."Subplan Name" == "CTE sel")');
  CREATE TEMP TABLE want AS
  SELECT * FROM ref_frames
  WHERE stamp BETWEEN DATE '2012-01-15' AND DATE '2012-01-16'
    AND ((c = 1 AND bucket < 831) OR (c = 2 AND bucket % 16 = 0));
  INSERT INTO skew_checks
  SELECT c, mode, (sc ->> 'Actual Rows')::numeric::int,
         (idx ->> 'Actual Loops')::int,
         (idx ->> 'Shared Hit Blocks')::int + (idx ->> 'Shared Read Blocks')::int,
         (SELECT count(*) FROM obs),
         (SELECT count(*) FROM ((TABLE obs EXCEPT ALL TABLE want) UNION ALL (TABLE want EXCEPT ALL TABLE obs)) d);
  DROP TABLE obs, want;
  IF mode = 'analyzed' THEN
    DROP TABLE act_scope;
  END IF;
END $$;

SELECT probe_correlated('both'), probe_correlated('single_filter');
SELECT probe_skew(c, v) FROM generate_series(1, 3) c, unnest(ARRAY['original', 'duplicate', 'analyzed']) v;

DROP INDEX frames_col;
SELECT probe_correlated('tree');
SELECT probe_skew(c, 'tree') FROM generate_series(1, 3) c;

SELECT count(*) = 6 AS corr_count_ok,
       bool_and(diff = 0 AND (rows_out > 0) = (label = 'mixed')) AS corr_parity_ok
FROM rescan_checks;

SELECT bool_and(b.touches <= 2 * t.touches + 64) AS corr_work_bounded,
       bool_and(CASE WHEN b.label = 'empty' THEN b.loops = 1 OR (current_setting('server_version_num')::int < 180000 AND b.touches <= t.touches + 16) ELSE true END) AS empty_single_pass
FROM rescan_checks b
JOIN rescan_checks t USING (label)
WHERE b.mode = 'both' AND t.mode = 'tree';

SELECT count(*) = 12 AS skew_count_ok,
       bool_and(diff = 0 AND keys = (ARRAY[63, 4, 0])[cohort] AND (rows_out > 0) = (cohort <> 3)) AS skew_parity_ok,
       bool_and(CASE WHEN cohort = 3 THEN loops = 0 AND touches = 0 ELSE true END) AS skew_empty_zero
FROM skew_checks;

SELECT bool_and(x.touches <= 2 * t.touches + 64) AS skew_work_bounded
FROM skew_checks x
JOIN skew_checks t USING (cohort)
WHERE x.variant IN ('original', 'duplicate', 'analyzed') AND t.variant = 'tree';

-- Part 3: Direct forced parameterized sift_col rescans:
-- repeated parameters, empty misses, NULLs, duplicate rows, overlapping periods, and same-tx DML.
DROP INDEX frames_bt;
CREATE INDEX frames_col ON frames USING sift_col (seq, bucket, lane, retired, stamp, weight)
  WITH (key_order = 'bucket, stamp', preagg = 'off');
INSERT INTO frames SELECT -1, 768, 1, NULL, DATE '2012-01-15', 9;
INSERT INTO frames SELECT -1, 768, 1, NULL, DATE '2012-01-15', 9;
ANALYZE frames;

SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_seqscan = off;
SET enable_material = off;
SET enable_memoize = off;

CREATE FUNCTION probe_direct(tag text, q text) RETURNS TABLE (label text, loops int, idx_touches int, rows_out int)
LANGUAGE plpgsql AS $$
DECLARE
  j jsonb;
  p jsonb;
  idx jsonb;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE obs AS ' || q INTO j;
  p := j #> '{0,Plan}';
  idx := jsonb_path_query_first(p, 'strict $.** ? (@."Relation Name" == "frames")');
  label := tag;
  loops := (idx ->> 'Actual Loops')::int;
  idx_touches := (idx ->> 'Shared Hit Blocks')::int + (idx ->> 'Shared Read Blocks')::int;
  SELECT count(*) INTO rows_out FROM obs;
  DROP TABLE obs;
  RETURN NEXT;
END $$;

-- Repeated identical key (64 loops) should replay without 64x index scans, and match Seq Scan exactly.
SELECT label, loops = 64 AS loops_ok, idx_touches < 400 AS replay_bounded, rows_out > 0 AS has_rows
FROM probe_direct('repeat_hit',
  $q$SELECT f.* FROM generate_series(0, 63) g
     LEFT JOIN LATERAL (
       SELECT f.* FROM frames f
       WHERE f.bucket = 768 + (g * 0) AND f.stamp BETWEEN DATE '2012-01-15' AND DATE '2012-01-16' AND f.retired IS NULL
       OFFSET 0
     ) f ON true$q$);

-- Repeated empty miss (64 loops) and NULL keys (64 loops).
SELECT label, loops = 64 AS loops_ok, idx_touches <= 80 AS empty_bounded, rows_out = 64 AS left_join_rows
FROM probe_direct('repeat_empty',
  $q$SELECT f.* FROM generate_series(0, 63) g
     LEFT JOIN LATERAL (
       SELECT f.* FROM frames f
       WHERE f.bucket = 768 + (g * 0) AND f.stamp BETWEEN DATE '2014-01-15' AND DATE '2014-01-16' AND f.retired IS NULL
       OFFSET 0
     ) f ON true$q$);

SELECT label, loops = 64 AS loops_ok, idx_touches <= 4 AS null_bounded, rows_out = 64 AS left_join_rows
FROM probe_direct('null_keys',
  $q$SELECT f.* FROM generate_series(0, 63) g
     LEFT JOIN LATERAL (
       SELECT f.* FROM frames f
       WHERE f.bucket = (CASE WHEN g >= 0 THEN NULL::int END) AND f.stamp BETWEEN DATE '2012-01-15' AND DATE '2012-01-16' AND f.retired IS NULL
       OFFSET 0
     ) f ON true$q$);

-- Exact EXCEPT ALL parity for duplicate keys/rows + overlapping time periods + NULLs mixed in one rescan stream.
CREATE TEMP TABLE periods (ord int, bucket int, lo date, hi date);
INSERT INTO periods VALUES
  (1, 768,  DATE '2012-01-15', DATE '2012-01-16'),
  (2, 768,  DATE '2012-01-15', DATE '2012-01-16'),
  (3, 768,  DATE '2012-01-15', DATE '2012-01-18'),
  (4, 768,  DATE '2012-01-16', DATE '2012-01-19'),
  (5, NULL, DATE '2012-01-15', DATE '2012-01-16'),
  (6, 768,  DATE '2014-01-15', DATE '2014-01-16'),
  (7, 769,  DATE '2012-01-15', DATE '2012-01-16'),
  (8, 769,  DATE '2012-01-15', DATE '2012-01-16');

CREATE TEMP TABLE sift_out AS
SELECT p.ord, f.seq, f.bucket, f.stamp, f.weight
FROM periods p
JOIN LATERAL (
  SELECT f.* FROM frames f
  WHERE f.bucket = p.bucket AND f.stamp BETWEEN p.lo AND p.hi AND f.retired IS NULL
  OFFSET 0
) f ON true;

SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_seqscan = on;

CREATE TEMP TABLE pg_out AS
SELECT p.ord, f.seq, f.bucket, f.stamp, f.weight
FROM periods p
JOIN LATERAL (
  SELECT f.* FROM frames f
  WHERE f.bucket = p.bucket AND f.stamp BETWEEN p.lo AND p.hi AND f.retired IS NULL
  OFFSET 0
) f ON true;

SELECT count(*) = 0 AS mixed_rescan_parity
FROM ((TABLE sift_out EXCEPT ALL TABLE pg_out) UNION ALL (TABLE pg_out EXCEPT ALL TABLE sift_out)) d;

-- Same-transaction DML invalidates rescan replay safely.
SET enable_indexscan = on;
SET enable_bitmapscan = on;
SET enable_seqscan = off;
BEGIN;
INSERT INTO frames VALUES (-2, 768, 1, NULL, DATE '2012-01-15', 77);
SELECT count(*) FILTER (WHERE seq = -2) = 2 AS sees_same_tx_insert
FROM (VALUES (1, 768), (2, 768)) k(ord, bucket)
JOIN LATERAL (
  SELECT f.* FROM frames f
  WHERE f.bucket = k.bucket AND f.stamp = DATE '2012-01-15' AND f.retired IS NULL
  OFFSET 0
) f ON true;
ROLLBACK;

RESET enable_indexscan;
RESET enable_bitmapscan;
RESET enable_seqscan;
RESET enable_hashjoin;
RESET enable_mergejoin;
RESET enable_material;
RESET enable_memoize;
RESET search_path;
DROP SCHEMA am_rescan CASCADE;
