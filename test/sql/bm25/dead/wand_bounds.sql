-- Post-delete / post-VACUUM live block-bound tightening: deleting a small
-- fraction of high-scoring rows (below dead_rewrite_pct) and running VACUUM
-- leaves the segment SIFT_SEG_DIRTY. Scoring dirty blocks tightens their
-- cached live upper bounds so subsequent Block-Max WAND queries skip the
-- low-scoring blocks while preserving exact score parity.

SET enable_seqscan = off;

CREATE TABLE wand_docs (
  id int PRIMARY KEY,
  body text NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO wand_docs
SELECT g,
       CASE
         WHEN g % 600 = 1 THEN 'alpha alpha alpha alpha alpha'
         WHEN g <= 25000 THEN 'alpha ' || repeat('filler ', 30) || 'z' || g
         ELSE 'alpha alpha ' || repeat('filler ', 10) || 'z' || g
       END
FROM generate_series(1, 30000) g;

SET client_min_messages = warning;
CREATE INDEX wand_docs_idx ON wand_docs USING sift (body);
RESET client_min_messages;
VACUUM ANALYZE wand_docs;

-- Delete 50 high-scoring rows (0.17%, far below dead_rewrite_pct) and VACUUM
DELETE FROM wand_docs WHERE id % 600 = 1;
VACUUM wand_docs;

SELECT dirty, dead_docs = 50 AS fifty_dead
FROM sift.segments('wand_docs_idx')
WHERE kind = 'immutable';

SELECT sift.verify('wand_docs_idx', true);

-- First query warms the per-segment tightened live-bound cache; verify exact
-- bidirectional EXCEPT ALL parity against sift.enable_scan = off.
CREATE TEMP TABLE wb_on AS
  SELECT id FROM wand_docs WHERE body @@> 'alpha'
  ORDER BY sift.score(ctid) DESC, id ASC LIMIT 10;

SET sift.enable_scan = off;
CREATE TEMP TABLE wb_off AS
  SELECT id FROM wand_docs WHERE body @@> 'alpha'
  ORDER BY sift.score(ctid) DESC, id ASC LIMIT 10;
RESET sift.enable_scan;

SELECT count(*) = 0 AS parity_ok FROM (
  (SELECT id FROM wb_on EXCEPT ALL SELECT id FROM wb_off)
  UNION ALL
  (SELECT id FROM wb_off EXCEPT ALL SELECT id FROM wb_on)
) d;

-- Subsequent query must prune low-scoring dirty blocks via tightened bounds
CREATE FUNCTION wb_wand_pruned() RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
  line text;
  m text[];
  scored int := 0;
  skipped int := 0;
BEGIN
  FOR line IN
    EXPLAIN (ANALYZE, BUFFERS)
    SELECT id, sift.score(ctid) AS sc
    FROM wand_docs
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

SELECT wb_wand_pruned() AS pruned_after_vacuum;

-- Cache disabled: must still return exact parity
SET sift.backend_cache_kb = 0;
SELECT count(*) = 0 AS cache_off_parity_ok FROM (
  ((SELECT id FROM wand_docs WHERE body @@> 'alpha' ORDER BY sift.score(ctid) DESC, id ASC LIMIT 10)
   EXCEPT ALL
   SELECT id FROM wb_off)
  UNION ALL
  (SELECT id FROM wb_off
   EXCEPT ALL
   (SELECT id FROM wand_docs WHERE body @@> 'alpha' ORDER BY sift.score(ctid) DESC, id ASC LIMIT 10))
) d;
RESET sift.backend_cache_kb;

DROP FUNCTION wb_wand_pruned();
DROP TABLE wb_on, wb_off, wand_docs;
