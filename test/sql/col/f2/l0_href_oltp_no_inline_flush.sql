-- Single-row OLTP UPDATEs past SIFT_L0_SLAB_FLUSH_ROWS (4096) on a wide sift_col index
-- with sift.async_maintenance = off must keep appending to the cold L0 heapref slab in O(1)
-- instead of invoking sift_l0_slab_flush_at() inline inside PRE_COMMIT.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE wide_oltp (
  id bigint PRIMARY KEY,
  c1 int, c2 int, c3 int, c4 int, c5 int,
  c6 int, c7 int, c8 int, c9 int, c10 int,
  c11 text, c12 text, c13 text, c14 text, c15 text,
  c16 numeric, c17 numeric, c18 timestamptz, c19 timestamptz, c20 boolean,
  c21 text, c22 text, c23 text, c24 text, c25 jsonb,
  deleted_at timestamptz
) WITH (fillfactor = 100, autovacuum_enabled = false);

INSERT INTO wide_oltp
SELECT g,
  g % 100, g % 50, g % 25, g % 10, g % 7,
  g % 1000, g % 500, g % 200, g % 30, g % 13,
  'a' || g, 'b' || g, 'c' || g, 'd' || g, 'e' || g,
  (g % 1000)::numeric / 10, (g % 500)::numeric / 10,
  '2026-01-01 00:00:00+00'::timestamptz + (g || ' seconds')::interval,
  '2026-06-01 00:00:00+00'::timestamptz,
  (g % 2 = 0),
  't1_' || g || '_' || repeat('x', 30),
  't2_' || g || '_' || repeat('y', 30),
  't3_' || g || '_' || repeat('z', 30),
  't4_' || g || '_' || repeat('w', 30),
  jsonb_build_object('k1', g, 'k2', 'v' || g, 'arr', jsonb_build_array(g % 10, g % 20)),
  NULL
FROM generate_series(1, 5000) g;

CREATE INDEX wide_oltp_idx ON wide_oltp USING sift_col (
  id, c1, c2, c3, c4, c5, c6, c7, c8, c9, c10,
  c11, c12, c13, c14, c15, c16, c17, c18, c19, c20,
  c21, c22, c23, c24, c25, deleted_at
) WITH (track_changes = 'id');

VACUUM ANALYZE wide_oltp;

-- Pre-fill the cold L0 heapref slab past SIFT_L0_SLAB_FLUSH_ROWS (4096) via 4000 + 250 = 4250 rows.
INSERT INTO wide_oltp
SELECT g,
  g % 100, g % 50, g % 25, g % 10, g % 7,
  g % 1000, g % 500, g % 200, g % 30, g % 13,
  'a' || g, 'b' || g, 'c' || g, 'd' || g, 'e' || g,
  (g % 1000)::numeric / 10, (g % 500)::numeric / 10,
  '2026-01-01 00:00:00+00'::timestamptz + (g || ' seconds')::interval,
  '2026-06-01 00:00:00+00'::timestamptz,
  (g % 2 = 0),
  't1_' || g || '_' || repeat('x', 30),
  't2_' || g || '_' || repeat('y', 30),
  't3_' || g || '_' || repeat('z', 30),
  't4_' || g || '_' || repeat('w', 30),
  jsonb_build_object('k1', g, 'k2', 'v' || g, 'arr', jsonb_build_array(g % 10, g % 20)),
  NULL
FROM generate_series(5001, 9000) g;

INSERT INTO wide_oltp
SELECT g,
  g % 100, g % 50, g % 25, g % 10, g % 7,
  g % 1000, g % 500, g % 200, g % 30, g % 13,
  'a' || g, 'b' || g, 'c' || g, 'd' || g, 'e' || g,
  (g % 1000)::numeric / 10, (g % 500)::numeric / 10,
  '2026-01-01 00:00:00+00'::timestamptz + (g || ' seconds')::interval,
  '2026-06-01 00:00:00+00'::timestamptz,
  (g % 2 = 0),
  't1_' || g || '_' || repeat('x', 30),
  't2_' || g || '_' || repeat('y', 30),
  't3_' || g || '_' || repeat('z', 30),
  't4_' || g || '_' || repeat('w', 30),
  jsonb_build_object('k1', g, 'k2', 'v' || g, 'arr', jsonb_build_array(g % 10, g % 20)),
  NULL
FROM generate_series(9001, 9250) g;

SELECT (sift._test_f2_l0_stats(true)).slab_flushes >= 0 AS reset_stats;

CREATE TEMP TABLE wal_mark (lsn pg_lsn);
INSERT INTO wal_mark VALUES ('0/0');
CREATE TEMP TABLE per_stmt_wal (step int PRIMARY KEY, wal_bytes bigint);

-- 20 autocommit single-row UPDATEs touching 13 indexed columns (exceeds col_delta 12-col cap -> L0 href append).
SELECT cmd FROM (
  SELECT g, 1 AS ord, 'UPDATE wal_mark SET lsn = pg_current_wal_insert_lsn();' AS cmd
  FROM generate_series(1, 20) g
  UNION ALL
  SELECT g, 2 AS ord, format(
    'UPDATE wide_oltp SET c1=c1+1, c2=c2+1, c3=c3+1, c4=c4+1, c5=c5+1, c6=c6+1, c7=c7+1, c8=c8+1, c9=c9+1, c10=c10+1, c11=''u%s'', c12=''y%s'', c13=''w%s'' WHERE id = %s;',
    g, g, g, 100 + g * 10
  ) AS cmd
  FROM generate_series(1, 20) g
  UNION ALL
  SELECT g, 3 AS ord, format('INSERT INTO per_stmt_wal SELECT %s, pg_wal_lsn_diff(pg_current_wal_insert_lsn(), lsn)::bigint FROM wal_mark;', g) AS cmd
  FROM generate_series(1, 20) g
) s
ORDER BY g, ord
\gexec

SELECT cold_href_flushes = 0 AS no_cold_href_flush,
       href_flushes = 0 AS no_href_flush,
       slab_flushes = 0 AS no_slab_flush
FROM sift._test_f2_l0_stats(true);

SELECT max(wal_bytes) <= 32768 AS max_wal_bounded
FROM per_stmt_wal;

SELECT bool_or(has_slab) AS slab_still_present
FROM sift._test_f2_partitions('wide_oltp_idx');

SELECT count(*) = 0 AS check_clean_before_promote
FROM sift.check('wide_oltp_idx', true);

-- Verify parity before promote (reading across the grown L0 heapref chain).
DO $$
DECLARE
  n_diff int;
BEGIN
  SET LOCAL enable_seqscan = off;
  CREATE TEMP TABLE idx_rows_1 AS
    SELECT id, c1, c11 FROM wide_oltp WHERE id BETWEEN 100 AND 1600 AND c1 < 10 ORDER BY id;
  SET LOCAL enable_seqscan = on;
  SET LOCAL enable_indexscan = off;
  SET LOCAL enable_bitmapscan = off;
  CREATE TEMP TABLE seq_rows_1 AS
    SELECT id, c1, c11 FROM wide_oltp WHERE id BETWEEN 100 AND 1600 AND c1 < 10 ORDER BY id;
  RESET enable_indexscan;
  RESET enable_bitmapscan;

  SELECT count(*) INTO n_diff FROM (
    (SELECT * FROM idx_rows_1 EXCEPT ALL SELECT * FROM seq_rows_1)
    UNION ALL
    (SELECT * FROM seq_rows_1 EXCEPT ALL SELECT * FROM idx_rows_1)
  ) d;
  IF n_diff <> 0 THEN
    RAISE EXCEPTION 'parity mismatch before promote: % rows differ', n_diff;
  END IF;
END $$;

-- Explicit sift.promote() flushes the grown L0 heapref slab cleanly.
SELECT sift.promote('wide_oltp_idx') >= 1 AS promoted;
SELECT NOT bool_or(has_slab) AS slab_flushed
FROM sift._test_f2_partitions('wide_oltp_idx');
SELECT count(*) = 0 AS check_clean_after_promote
FROM sift.check('wide_oltp_idx', true);

DO $$
DECLARE
  n_diff int;
BEGIN
  SET LOCAL enable_seqscan = off;
  CREATE TEMP TABLE idx_rows_2 AS
    SELECT id, c1, c11 FROM wide_oltp WHERE id BETWEEN 100 AND 1600 AND c1 < 10 ORDER BY id;
  SET LOCAL enable_seqscan = on;
  SET LOCAL enable_indexscan = off;
  SET LOCAL enable_bitmapscan = off;
  CREATE TEMP TABLE seq_rows_2 AS
    SELECT id, c1, c11 FROM wide_oltp WHERE id BETWEEN 100 AND 1600 AND c1 < 10 ORDER BY id;
  RESET enable_indexscan;
  RESET enable_bitmapscan;

  SELECT count(*) INTO n_diff FROM (
    (SELECT * FROM idx_rows_2 EXCEPT ALL SELECT * FROM seq_rows_2)
    UNION ALL
    (SELECT * FROM seq_rows_2 EXCEPT ALL SELECT * FROM idx_rows_2)
  ) d;
  IF n_diff <> 0 THEN
    RAISE EXCEPTION 'parity mismatch after promote: % rows differ', n_diff;
  END IF;
END $$;

DROP TABLE wide_oltp;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
