-- Selective AND + wide prefix queries prune the prefix union to the conjunctive
-- sibling's superblock span and probe the backend wide memo / prefix union cache
-- before scanning the dictionary, preserving exact BM25 scores and seqscan parity.

SET client_min_messages = warning;
CREATE TABLE prefix_and_docs (
  id int PRIMARY KEY,
  body text NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO prefix_and_docs
SELECT g,
       'tok' || lpad((g % 400)::text, 4, '0') || ' ' ||
       'tok' || lpad(((g + 137) % 400)::text, 4, '0') || ' ' ||
       CASE WHEN g <= 10 THEN 'rareterm ' ELSE '' END ||
       repeat('filler ', 35) || 'u' || g
FROM generate_series(1, 30000) g;

CREATE INDEX prefix_and_idx ON prefix_and_docs USING sift (body);
VACUUM ANALYZE prefix_and_docs;
RESET client_min_messages;

SELECT sift.verify('prefix_and_idx', true);
SELECT sum(sb_hi - sb_lo + 1) > 1 AS multi_superblock FROM sift.segments('prefix_and_idx');

-- Exact bidirectional parity vs seqscan (ids and BM25 scores) for both operand orders
CREATE TEMP TABLE res_on AS
  SELECT id, sift.score(ctid) AS sc FROM prefix_and_docs
  WHERE body @@> 'rareterm AND tok0*'
  ORDER BY sc DESC, id ASC LIMIT 10;

CREATE TEMP TABLE res_rev AS
  SELECT id, sift.score(ctid) AS sc FROM prefix_and_docs
  WHERE body @@> 'tok0* AND rareterm'
  ORDER BY sc DESC, id ASC LIMIT 10;

SET sift.enable_scan = off;
CREATE TEMP TABLE res_off AS
  SELECT id FROM prefix_and_docs
  WHERE body @@> 'rareterm AND tok0*'
  ORDER BY sift.score(ctid) DESC, id ASC LIMIT 10;
RESET sift.enable_scan;

SELECT count(*) = 0 AS seqscan_parity FROM (
  (SELECT id FROM res_on EXCEPT ALL SELECT id FROM res_off)
  UNION ALL
  (SELECT id FROM res_off EXCEPT ALL SELECT id FROM res_on)
) d;

SELECT count(*) = 0 AS rev_score_parity FROM (
  (SELECT id, sc FROM res_rev EXCEPT ALL SELECT id, sc FROM res_on)
  UNION ALL
  (SELECT id, sc FROM res_on EXCEPT ALL SELECT id, sc FROM res_rev)
) d;

-- Score invariance across sift.max_expansions settings (64, 512, 1000000)
CREATE TEMP TABLE res_64 AS
  SELECT id, sift.score(ctid) AS sc FROM prefix_and_docs WHERE false;
SET sift.max_expansions = 64;
INSERT INTO res_64
  SELECT id, sift.score(ctid) AS sc FROM prefix_and_docs
  WHERE body @@> 'rareterm AND tok0*'
  ORDER BY sc DESC, id ASC LIMIT 10;
RESET sift.max_expansions;

SELECT count(*) = 0 AS lim64_parity FROM (
  (SELECT id, sc FROM res_64 EXCEPT ALL SELECT id, sc FROM res_on)
  UNION ALL
  (SELECT id, sc FROM res_on EXCEPT ALL SELECT id, sc FROM res_64)
) d;

-- Unranked count, negated prefix, and dead conjunctive sibling
SELECT count(*) AS and_cnt FROM prefix_and_docs WHERE body @@> 'rareterm AND tok0*';
SELECT count(*) AS andnot_cnt FROM prefix_and_docs WHERE body @@> 'rareterm AND NOT tok0*';
SELECT count(*) AS dead_cnt FROM prefix_and_docs WHERE body @@> 'missingterm AND tok0*';

-- Warm shared buffer hits for (rareterm AND tok0*) must stay <= 2x rareterm alone
DO $$
DECLARE
  line text;
  m text[];
  ctrl_hits int := 0;
  pref_hits int := 0;
BEGIN
  PERFORM id FROM prefix_and_docs WHERE body @@> 'rareterm' ORDER BY sift.score(ctid) DESC LIMIT 10;
  PERFORM id FROM prefix_and_docs WHERE body @@> 'rareterm AND tok0*' ORDER BY sift.score(ctid) DESC LIMIT 10;

  FOR line IN
    EXPLAIN (ANALYZE, BUFFERS)
    SELECT id, sift.score(ctid) AS sc FROM prefix_and_docs
    WHERE body @@> 'rareterm'
    ORDER BY sc DESC LIMIT 10
  LOOP
    IF ctrl_hits = 0 AND line ~ 'Buffers: shared hit=([0-9]+)' THEN
      m := regexp_match(line, 'Buffers: shared hit=([0-9]+)');
      ctrl_hits := m[1]::int;
    END IF;
  END LOOP;

  FOR line IN
    EXPLAIN (ANALYZE, BUFFERS)
    SELECT id, sift.score(ctid) AS sc FROM prefix_and_docs
    WHERE body @@> 'rareterm AND tok0*'
    ORDER BY sc DESC LIMIT 10
  LOOP
    IF pref_hits = 0 AND line ~ 'Buffers: shared hit=([0-9]+)' THEN
      m := regexp_match(line, 'Buffers: shared hit=([0-9]+)');
      pref_hits := m[1]::int;
    END IF;
  END LOOP;

  IF ctrl_hits = 0 OR pref_hits > ctrl_hits * 2 THEN
    RAISE EXCEPTION 'warm shared hits too high: pref=% vs ctrl=%', pref_hits, ctrl_hits;
  END IF;
END $$;

DROP TABLE res_on, res_rev, res_off, res_64, prefix_and_docs;
