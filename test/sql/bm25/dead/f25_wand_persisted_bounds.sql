-- Persisted dirty-block WAND upper-bound overrides in live2:
-- Deleting a small fraction of high-scoring rows (below dead_rewrite_pct and
-- below the 5% dead-posting recount threshold) followed by VACUUM persists
-- tightened per-(term, SB) block upper bounds in the live2 sidecar so that a
-- fresh backend (\connect) immediately prunes cold blocks on its very first
-- query (even with backend cache disabled) while preserving exact parity.

SET enable_seqscan = off;

CREATE TABLE f25_wb_docs (
  id int PRIMARY KEY,
  body text NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO f25_wb_docs
SELECT g,
       CASE
         WHEN g % 600 = 1 THEN 'alpha alpha alpha alpha alpha'
         WHEN g <= 25000 THEN 'alpha ' || repeat('filler ', 30) || 'z' || g
         ELSE 'alpha alpha ' || repeat('filler ', 10) || 'z' || g
       END
FROM generate_series(1, 30000) g;

SET client_min_messages = warning;
CREATE INDEX f25_wb_idx ON f25_wb_docs USING sift (body);
RESET client_min_messages;
VACUUM ANALYZE f25_wb_docs;

CREATE FUNCTION f25_wb_pruned() RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
  line text;
  m text[];
  scored int := 0;
  skipped int := 0;
BEGIN
  FOR line IN
    EXPLAIN (ANALYZE, BUFFERS)
    SELECT id, sift.score(ctid) AS sc
    FROM f25_wb_docs
    WHERE body @@> 'alpha'
    ORDER BY sc DESC LIMIT 10
  LOOP
    IF line ~ '([0-9]+) blocks scored \(([0-9]+) skipped\)' THEN
      m := regexp_match(line, '([0-9]+) blocks scored \(([0-9]+) skipped\)');
      scored := m[1]::int;
      skipped := m[2]::int;
    END IF;
  END LOOP;
  RETURN scored > 0 AND scored <= 10 AND skipped >= 40;
END $$;

CREATE FUNCTION f25_wb_parity() RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
  d1 bigint;
  d2 bigint;
BEGIN
  CREATE TEMP TABLE _f25_on ON COMMIT DROP AS
    SELECT id FROM f25_wb_docs WHERE body @@> 'alpha'
    ORDER BY sift.score(ctid) DESC, id ASC LIMIT 10;
  PERFORM set_config('sift.enable_scan', 'off', true);
  CREATE TEMP TABLE _f25_off ON COMMIT DROP AS
    SELECT id FROM f25_wb_docs WHERE body @@> 'alpha'
    ORDER BY sift.score(ctid) DESC, id ASC LIMIT 10;
  PERFORM set_config('sift.enable_scan', 'on', true);
  SELECT count(*) INTO d1 FROM (SELECT id FROM _f25_on EXCEPT ALL SELECT id FROM _f25_off) t;
  SELECT count(*) INTO d2 FROM (SELECT id FROM _f25_off EXCEPT ALL SELECT id FROM _f25_on) t;
  RETURN d1 = 0 AND d2 = 0;
END $$;

-- 1. Sparse delete (0.17% of rows) + VACUUM
DELETE FROM f25_wb_docs WHERE id % 600 = 1;
VACUUM f25_wb_docs;

SELECT dirty, dead_docs = 50 AS fifty_dead
FROM sift.segments('f25_wb_idx')
WHERE kind = 'immutable';

SELECT sift.verify('f25_wb_idx', true);

-- Fresh backend: very first query must prune via persisted live2 bounds (no cache warmup)
\connect
SET enable_seqscan = off;
SELECT f25_wb_pruned() AS fresh_backend_pruned;
SELECT f25_wb_parity() AS fresh_backend_parity;

-- Fresh backend with backend cache disabled: exact parity preserved
\connect
SET enable_seqscan = off;
SET sift.backend_cache_kb = 0;
SELECT f25_wb_parity() AS fresh_nocache_parity;

-- 2. Second sparse delete + VACUUM refreshes the already-populated sidecar
\connect
SET enable_seqscan = off;
DELETE FROM f25_wb_docs WHERE id BETWEEN 29980 AND 30000;
VACUUM f25_wb_docs;
SELECT sift.verify('f25_wb_idx', true);

\connect
SET enable_seqscan = off;
SELECT f25_wb_pruned() AS second_vac_fresh_pruned;
SELECT f25_wb_parity() AS second_vac_fresh_parity;

DROP FUNCTION f25_wb_pruned(), f25_wb_parity();
DROP TABLE f25_wb_docs;
