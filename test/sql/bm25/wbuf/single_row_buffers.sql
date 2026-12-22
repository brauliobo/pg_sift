-- Steady-state single-row OLTP UPDATEs touching a BM25 index should touch
-- ~1 index buffer per row (the lane WBUFDATA tail page), without per-statement
-- metapage reads or global WBUFHEADER exclusive locks / WAL writes.

CREATE TABLE wbuf_oltp_bufs (
  id bigint PRIMARY KEY,
  c1 text NOT NULL,
  u1 int NOT NULL DEFAULT 0
) WITH (fillfactor = 100);

INSERT INTO wbuf_oltp_bufs
SELECT g, 'alpha' || (g % 200) || ' token' || g, 0
FROM generate_series(1, 3000) g;

CREATE INDEX wbuf_oltp_bufs_idx ON wbuf_oltp_bufs USING sift (c1);
VACUUM ANALYZE wbuf_oltp_bufs;

-- Warm up active write buffer and relcache hint
UPDATE wbuf_oltp_bufs SET u1 = u1 + 1 WHERE id = 1;

-- Flush pending backend stats before resetting so only steady-state updates are counted
SELECT pg_stat_force_next_flush();
SELECT pg_stat_reset();

SELECT format('UPDATE wbuf_oltp_bufs SET c1 = %L WHERE id = %s;',
              'alpha' || (g % 200) || ' tok' || g, 20 + g * 25)
FROM generate_series(0, 99) g
\gexec

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();

-- 100 steady-state single-row updates should touch <= 130 index buffers (1.0/row + rare lane grows)
SELECT (coalesce(idx_blks_hit, 0) + coalesce(idx_blks_read, 0)) <= 130 AS within_budget
FROM pg_statio_user_indexes
WHERE indexrelname = 'wbuf_oltp_bufs_idx';

-- Open write buffer summary reflects all 101 buffered rows without per-statement WBUFHEADER writes
SELECT kind, ndocs
FROM sift.segments('wbuf_oltp_bufs_idx')
WHERE kind = 'buffer';

-- Structural integrity and bidirectional parity
SELECT sift.verify('wbuf_oltp_bufs_idx', true);
SELECT count(*) AS check_problems FROM sift.check('wbuf_oltp_bufs_idx', true);

DO $$
DECLARE
  n_diff int;
BEGIN
  SET LOCAL enable_seqscan = off;
  CREATE TEMP TABLE idx_hits AS
    SELECT id FROM wbuf_oltp_bufs WHERE sift.match(c1, 'alpha20') ORDER BY id;
  SET LOCAL enable_seqscan = on;
  SET LOCAL enable_indexscan = off;
  SET LOCAL enable_bitmapscan = off;
  CREATE TEMP TABLE seq_hits AS
    SELECT id FROM wbuf_oltp_bufs WHERE c1 LIKE 'alpha20 %' ORDER BY id;
  RESET enable_indexscan;
  RESET enable_bitmapscan;

  SELECT count(*) INTO n_diff FROM (
    (SELECT id FROM idx_hits EXCEPT ALL SELECT id FROM seq_hits)
    UNION ALL
    (SELECT id FROM seq_hits EXCEPT ALL SELECT id FROM idx_hits)
  ) d;
  IF n_diff <> 0 THEN
    RAISE EXCEPTION 'BM25 parity mismatch: % rows differ', n_diff;
  END IF;
END $$;

-- Sealing & promoting stamps exact summary and preserves integrity
SELECT sift.promote('wbuf_oltp_bufs_idx') IS NOT NULL AS promoted;
SELECT sift.verify('wbuf_oltp_bufs_idx', true);

DROP TABLE wbuf_oltp_bufs;
