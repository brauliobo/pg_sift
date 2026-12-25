-- Incremental INSERT/UPDATE into a multi-field prefix_index BM25 index must
-- not serialize synthetic prefix terms into WAL-logged write buffers. Open
-- wbuf scans match prefixes on base tokens (unqualified and field-qualified),
-- accumulate prefix tf identically to immutable segments, and promotion expands
-- synthetic prefix terms into immutable segments.

CREATE TABLE wbuf_pfx_base (
  id int PRIMARY KEY,
  f1 text NOT NULL,
  f2 text NOT NULL,
  f3 text NOT NULL,
  u1 int NOT NULL DEFAULT 0
) WITH (fillfactor = 100);

CREATE TABLE wbuf_pfx_on (
  id int PRIMARY KEY,
  f1 text NOT NULL,
  f2 text NOT NULL,
  f3 text NOT NULL,
  u1 int NOT NULL DEFAULT 0
) WITH (fillfactor = 100);

CREATE INDEX wbuf_pfx_base_idx ON wbuf_pfx_base
  USING sift (sift.sections(f1, f2, f3))
  WITH (fields = 'f1,f2,f3');

CREATE INDEX wbuf_pfx_on_idx ON wbuf_pfx_on
  USING sift (sift.sections(f1, f2, f3))
  WITH (fields = 'f1,f2,f3', prefix_index = 15);

-- Bulk incremental INSERT into open write buffer: WAL ratio <= 1.50x
DO $$
DECLARE
  lsn0 pg_lsn;
  wal_base bigint;
  wal_on bigint;
BEGIN
  lsn0 := pg_current_wal_insert_lsn();
  INSERT INTO wbuf_pfx_base
  SELECT g, 'alphabravocharl' || g, 'deltaechofoxtro' || g, 'golfhotelindiaj' || g
  FROM generate_series(1, 500) g;
  wal_base := pg_wal_lsn_diff(pg_current_wal_insert_lsn(), lsn0);

  lsn0 := pg_current_wal_insert_lsn();
  INSERT INTO wbuf_pfx_on
  SELECT g, 'alphabravocharl' || g, 'deltaechofoxtro' || g, 'golfhotelindiaj' || g
  FROM generate_series(1, 500) g;
  wal_on := pg_wal_lsn_diff(pg_current_wal_insert_lsn(), lsn0);

  IF wal_on > (wal_base * 15) / 10 THEN
    RAISE EXCEPTION 'INSERT WAL amplification too high: % vs %', wal_on, wal_base;
  END IF;
END $$;

-- Unpromoted wbuf: verify, unqualified & field-qualified prefix parity, exact-word prefix, TF sum ranking
INSERT INTO wbuf_pfx_on VALUES
  (1001, 'abc', 'other', 'tail'),
  (1002, 'apple apricot apex', 'other', 'tail'),
  (1003, 'apple', 'other', 'tail');

SELECT sift.verify('wbuf_pfx_on_idx', true);

-- Exact word matches its own prefix in wbuf
SELECT id FROM wbuf_pfx_on
WHERE sift.sections(f1, f2, f3) @@> 'abc*'
ORDER BY id;

-- Multiple matching words sum tf for prefix ranking in wbuf (1002 has 3 'ap*' words vs 1003's 1)
SELECT id FROM wbuf_pfx_on
WHERE sift.sections(f1, f2, f3) @@> 'f1:ap*'
ORDER BY sift.score(ctid) DESC, id;

-- Bidirectional parity on unqualified and field-qualified prefix queries in open wbuf
DO $$
DECLARE
  q text;
  diff_cnt bigint;
BEGIN
  FOREACH q IN ARRAY ARRAY['alphabravocharl1*', 'f1:alphabravocharl1*', 'f2:deltaechofoxtro2*', 'f3:golfhotelindiaj3*'] LOOP
    EXECUTE format($f$
      WITH on_res AS (
        SELECT id FROM wbuf_pfx_on
        WHERE sift.sections(f1, f2, f3) @@> %L
      ), off_res AS (
        SELECT id FROM wbuf_pfx_on
        WHERE sift.match(sift.sections(f1, f2, f3), %L)
      )
      SELECT count(*) FROM (
        (SELECT id FROM on_res EXCEPT ALL SELECT id FROM off_res)
        UNION ALL
        (SELECT id FROM off_res EXCEPT ALL SELECT id FROM on_res)
      ) d
    $f$, q, q) INTO diff_cnt;
    IF diff_cnt <> 0 THEN
      RAISE EXCEPTION 'wbuf parity mismatch for %: %', q, diff_cnt;
    END IF;
  END LOOP;
END $$;

-- Promote sealed wbuf into immutable segment (must expand synthetic prefix terms)
SELECT sift.promote('wbuf_pfx_on_idx') IS NOT NULL AS promoted;
SELECT sift.verify('wbuf_pfx_on_idx', true);

-- Promoted segment preserves exact-word prefix match and TF-summed ranking
SELECT id FROM wbuf_pfx_on
WHERE sift.sections(f1, f2, f3) @@> 'abc*'
ORDER BY id;

SELECT id FROM wbuf_pfx_on
WHERE sift.sections(f1, f2, f3) @@> 'f1:ap*'
ORDER BY sift.score(ctid) DESC, id;

-- Non-HOT UPDATE WAL ratio on promoted index + new wbuf <= 1.50x
SELECT sift.promote('wbuf_pfx_base_idx') IS NOT NULL AS base_promoted;
UPDATE wbuf_pfx_base SET u1 = u1 + 1 WHERE id = 1;
UPDATE wbuf_pfx_on SET u1 = u1 + 1 WHERE id = 1;

DO $$
DECLARE
  lsn0 pg_lsn;
  wal_base bigint;
  wal_on bigint;
BEGIN
  lsn0 := pg_current_wal_insert_lsn();
  UPDATE wbuf_pfx_base SET u1 = u1 + 1 WHERE id BETWEEN 10 AND 109;
  wal_base := pg_wal_lsn_diff(pg_current_wal_insert_lsn(), lsn0);

  lsn0 := pg_current_wal_insert_lsn();
  UPDATE wbuf_pfx_on SET u1 = u1 + 1 WHERE id BETWEEN 10 AND 109;
  wal_on := pg_wal_lsn_diff(pg_current_wal_insert_lsn(), lsn0);

  IF wal_on > (wal_base * 15) / 10 THEN
    RAISE EXCEPTION 'UPDATE WAL amplification too high: % vs %', wal_on, wal_base;
  END IF;
END $$;

SELECT sift.verify('wbuf_pfx_on_idx', true);

DROP TABLE wbuf_pfx_base, wbuf_pfx_on;
