-- Deferred leaf loading in Sift Aggregate / Sift Join Key Aggregate must pass
-- the full-granule surviving-row mask (b->live) to b->load_leaves() on standard
-- 8192-row granules (b->n > SIFT_VEC_LEN = 2048), enabling sparse row decoding
-- for deferred join-key and payload columns with NULLs and col_delta patches.
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;

CREATE TABLE dsd_ents (
  id int4 PRIMARY KEY,
  kind text,
  code text NOT NULL,
  val int4,
  note text
) WITH (autovacuum_enabled = false);

CREATE TABLE dsd_mem (
  scope_id int4 NOT NULL,
  ent_id int4 NOT NULL,
  deleted_at timestamptz
);
CREATE INDEX dsd_mem_active ON dsd_mem (scope_id, ent_id) WHERE deleted_at IS NULL;

-- 40,960 rows = 5 full 8192-row granules.
-- code = 'C1' selects ~1% (~82 rows/granule <= SIFT_POINT_ROWS_MAX = 256).
-- NULLs appear in both group key (kind) and payload columns (val, note).
INSERT INTO dsd_ents (id, kind, code, val, note)
SELECT
  g,
  CASE WHEN g % 300 = 0 THEN NULL ELSE 'kind_' || lpad((g % 4)::text, 16, 'x') END,
  CASE WHEN g % 100 = 0 THEN 'C1' ELSE 'C' || ((g % 19) + 2) END,
  CASE WHEN g % 200 = 0 THEN NULL ELSE (g % 997) END,
  CASE WHEN g % 500 = 0 THEN NULL ELSE repeat('n', 120) || '_' || g::text END
FROM generate_series(1, 40960) g;

INSERT INTO dsd_mem (scope_id, ent_id, deleted_at)
SELECT 1, g, NULL
FROM generate_series(1, 40960) g
WHERE g % 6 = 0;

CREATE INDEX dsd_col_idx ON dsd_ents USING sift_col (id, kind, code, val, note)
  WITH (track_changes = id);

VACUUM ANALYZE dsd_ents, dsd_mem;

-- Helper: check bidirectional EXCEPT ALL parity (Sift vs seqscan) and assert
-- sparse decode keeps Decoded Bytes well below full-granule decoding.
CREATE FUNCTION dsd_verify(label text, q text, max_decoded bigint)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  j jsonb;
  agg_node jsonb;
  scanned int;
  decoded bigint;
  d1 int;
  d2 int;
BEGIN
  EXECUTE 'CREATE TEMP TABLE dsd_on ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_agg', 'off', true);
  PERFORM set_config('sift.enable_scan', 'off', true);
  EXECUTE 'CREATE TEMP TABLE dsd_off ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.enable_scan', 'on', true);

  SELECT count(*) INTO d1 FROM (SELECT * FROM dsd_on EXCEPT ALL SELECT * FROM dsd_off) x;
  SELECT count(*) INTO d2 FROM (SELECT * FROM dsd_off EXCEPT ALL SELECT * FROM dsd_on) x;
  DROP TABLE dsd_on, dsd_off;
  IF d1 <> 0 OR d2 <> 0 THEN
    RAISE EXCEPTION '%: parity mismatch on-off=% off-on=%', label, d1, d2;
  END IF;

  EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, FORMAT JSON) ' || q INTO j;
  WITH RECURSIVE walk(n) AS (
    SELECT j->0->'Plan'
    UNION ALL
    SELECT child FROM walk, jsonb_array_elements(COALESCE(walk.n->'Plans', '[]'::jsonb)) child
  )
  SELECT n INTO agg_node
  FROM walk
  WHERE n->>'Custom Plan Provider' IN ('Sift Aggregate', 'Sift Join Key Aggregate')
  LIMIT 1;

  IF agg_node IS NULL THEN
    RAISE EXCEPTION '%: expected Sift Aggregate / Sift Join Key Aggregate node', label;
  END IF;

  scanned := COALESCE((agg_node->'Sift'->'Granules'->>'Scanned')::int, 0);
  decoded := COALESCE((agg_node->'Sift'->'Decode Bytes'->>'Decoded Bytes')::bigint, 0);

  IF scanned < 5 THEN
    RAISE EXCEPTION '%: expected >= 5 scanned 8192-row granules, got %', label, scanned;
  END IF;
  IF max_decoded > 0 AND decoded > max_decoded THEN
    RAISE EXCEPTION '%: sparse decode did not engage (decoded=% > max=%, scanned=%)',
      label, decoded, max_decoded, scanned;
  END IF;

  RETURN format('%s: ok (parity=0, sparse=%s)', label, max_decoded = 0 OR decoded <= max_decoded);
END $$;

-- 1. Selective filter + join-key + deferred payload columns with NULLs
SELECT dsd_verify(
  'join_sparse',
  $q$
    SELECT kind, count(*) AS cnt, sum(val) AS sval, max(note) AS mnote
    FROM dsd_ents
    WHERE id IN (SELECT ent_id FROM dsd_mem WHERE deleted_at IS NULL AND scope_id = 1)
      AND code = 'C1'
    GROUP BY kind
    ORDER BY kind NULLS LAST
  $q$,
  250000
);

-- 2. Plain Sift Aggregate with selective pushed filter + deferred wide text + NULLs
SELECT dsd_verify(
  'agg_sparse',
  $q$
    SELECT kind, count(*) AS cnt, sum(val) AS sval, min(note) AS min_note, max(note) AS max_note
    FROM dsd_ents
    WHERE code = 'C1'
    GROUP BY kind
    ORDER BY kind NULLS LAST
  $q$,
  250000
);

-- 3. Higher selectivity (> 25% rows -> full-granule fallback): verify parity
SELECT dsd_verify(
  'agg_full_fallback',
  $q$
    SELECT kind, count(*) AS cnt, sum(val) AS sval
    FROM dsd_ents
    WHERE code IN ('C1', 'C2', 'C3', 'C4', 'C5', 'C6', 'C7')
    GROUP BY kind
    ORDER BY kind NULLS LAST
  $q$,
  0
);

-- 4. col_delta patches on surviving and non-surviving rows (including NULL flips)
UPDATE dsd_ents
SET val = CASE WHEN id % 400 = 0 THEN 77777 ELSE NULL END,
    note = CASE WHEN id % 600 = 0 THEN NULL ELSE 'patched_' || id::text END,
    kind = CASE WHEN id % 1200 = 0 THEN 'kind_patched' ELSE kind END
WHERE code = 'C1' AND id <= 25000;

UPDATE dsd_ents
SET val = -999, note = 'non_surviving_patch'
WHERE code = 'C2' AND id <= 5000;

SELECT dsd_verify(
  'join_sparse_after_col_delta',
  $q$
    SELECT kind, count(*) AS cnt, sum(val) AS sval, max(note) AS mnote
    FROM dsd_ents
    WHERE id IN (SELECT ent_id FROM dsd_mem WHERE deleted_at IS NULL AND scope_id = 1)
      AND code = 'C1'
    GROUP BY kind
    ORDER BY kind NULLS LAST
  $q$,
  250000
);

SELECT dsd_verify(
  'agg_sparse_after_col_delta',
  $q$
    SELECT kind, count(*) AS cnt, sum(val) AS sval, min(note) AS min_note, max(note) AS max_note
    FROM dsd_ents
    WHERE code = 'C1'
    GROUP BY kind
    ORDER BY kind NULLS LAST
  $q$,
  250000
);

DROP FUNCTION dsd_verify(text, text, bigint);
DROP TABLE dsd_ents, dsd_mem;
