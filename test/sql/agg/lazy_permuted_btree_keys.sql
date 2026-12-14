-- Lazy B-tree probing with permuted index column order:
-- join keys (kind, raw_cat, raw_sub) matched against B-tree index on
-- (raw_cat, raw_sub, kind, priority DESC, id ASC) must sort ScanKeys by
-- ascending sk_attno before index_rescan().
-- Exercises Sift Two-Level Aggregate + Streamed Arms + lazy B-tree probing.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE lpk_entities (
  id int PRIMARY KEY,
  kind text NOT NULL
);

CREATE TABLE lpk_mappings (
  id int PRIMARY KEY,
  kind text NOT NULL,
  raw_cat text NOT NULL,
  raw_sub text NOT NULL,
  mapped_cat text,
  mapped_sub text,
  priority int NOT NULL
);

CREATE TABLE lpk_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  payload jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO lpk_entities
SELECT i, CASE WHEN i % 2 = 0 THEN 'type_a' ELSE 'type_b' END
FROM generate_series(1, 50) i;

-- 4,096 lookup rows with duplicate (kind, raw_cat, raw_sub) keys to exercise DISTINCT ON tie-breaking.
INSERT INTO lpk_mappings
SELECT i,
       CASE WHEN i % 2 = 0 THEN 'type_a' ELSE 'type_b' END,
       'cat_' || ((i - 1) / 4),
       'sub_' || ((i - 1) % 2),
       'mcat_' || ((i - 1) % 31) || '_p' || (i % 7),
       'msub_' || ((i - 1) % 13),
       (i % 7)
FROM generate_series(1, 4096) i;

-- Intentionally permuted key order (raw_cat, raw_sub, kind) vs join order (kind, raw_cat, raw_sub).
CREATE INDEX lpk_mappings_perm_idx
  ON lpk_mappings (raw_cat, raw_sub, kind, priority DESC, id ASC);

-- 8 selective facts for entity_id IN (1, 2) with matched duplicate keys and unmatched keys.
INSERT INTO lpk_facts
SELECT i, 1 + (i % 2), date '2025-07-01' + i,
       jsonb_build_object(
         'items', jsonb_build_array(
           jsonb_build_object('cat', 'cat_' || (i % 4), 'sub', 'sub_' || (i % 2), 'pol', 'positive', 'score', 8.0 + (i % 3)),
           jsonb_build_object('cat', 'cat_unmatched_' || i, 'sub', 'sub_none', 'pol', 'negative', 'score', 3.0)
         )
       )
FROM generate_series(1, 8) i;

INSERT INTO lpk_facts
SELECT 100 + i, 3 + (i % 48), date '2025-01-01' + (i % 300),
       jsonb_build_object(
         'items', jsonb_build_array(
           jsonb_build_object('cat', 'cat_1', 'sub', 'sub_0', 'pol', 'positive', 'score', 7.0)
         )
       )
FROM generate_series(1, 2000) i;

VACUUM (FREEZE, ANALYZE) lpk_entities, lpk_mappings, lpk_facts;

CREATE INDEX lpk_facts_col ON lpk_facts USING sift_col (id, entity_id, event_date, payload)
WITH (
  key_order = 'entity_id, event_date',
  preagg = 'off',
  paths = 'payload.items[]{cat astext, sub astext, pol astext, score float8}'
);

ANALYZE lpk_entities, lpk_mappings, lpk_facts;

CREATE FUNCTION pg_temp.lpk_query() RETURNS text LANGUAGE sql AS $$
SELECT $q$
WITH mapped AS (
  SELECT f.id, f.entity_id,
         m.mapped_cat AS cat,
         m.mapped_sub AS sub,
         it.pol, it.score
  FROM lpk_facts f
  JOIN lpk_entities e ON e.id = f.entity_id
  JOIN LATERAL (
    SELECT x.cat, x.sub, x.pol, x.score
    FROM jsonb_to_recordset(f.payload->'items') AS x(cat text, sub text, pol text, score float8)
    WHERE x.score IS NOT NULL
  ) it ON true
  LEFT JOIN (
    SELECT DISTINCT ON (raw_cat, raw_sub, kind)
           kind, raw_cat, raw_sub, mapped_cat, mapped_sub
    FROM lpk_mappings
    ORDER BY raw_cat, raw_sub, kind, priority DESC, id ASC
  ) m ON m.kind = e.kind AND m.raw_cat = it.cat AND m.raw_sub = it.sub
  WHERE f.entity_id IN (1, 2)
    AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-07-31'
),
rolled AS (
  SELECT id, 'detail'::text AS lvl, cat, sub, avg(score) AS score,
         count(id) FILTER (WHERE pol = 'positive') AS pos_cnt
  FROM mapped GROUP BY id, cat, sub
  UNION ALL
  SELECT id, 'cat'::text AS lvl, cat, NULL::text, avg(score),
         count(id) FILTER (WHERE pol = 'positive') AS pos_cnt
  FROM mapped GROUP BY id, cat
  UNION ALL
  SELECT id, 'overall'::text AS lvl, NULL::text, NULL::text, avg(score),
         count(id) FILTER (WHERE pol = 'positive') AS pos_cnt
  FROM mapped GROUP BY id
)
SELECT lvl, COALESCE(cat, 'unmapped') AS cat, sub,
       round(avg(score)::numeric, 4) AS avg_score,
       sum(pos_cnt) AS pos,
       count(DISTINCT id) AS facts_cnt
FROM rolled
GROUP BY lvl, cat, sub
ORDER BY 1, 2, 3 NULLS FIRST
$q$
$$;

CREATE TEMP TABLE lpk_res (
  streamed_ok bool,
  lazy_probe_ok bool,
  parity_ok bool
);

DO $$
DECLARE
  plan jsonb;
  two jsonb;
  f2 bool := (SELECT format_major = 2 FROM sift.status('lpk_facts_col') LIMIT 1);
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.agg_force', 'on', true);
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || pg_temp.lpk_query() INTO plan;
  two := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  INSERT INTO lpk_res VALUES (
    two IS NOT NULL AND (NOT f2 OR COALESCE((two->>'Streamed Arms')::int, 0) >= 2),
    false,
    false
  );
END $$;

SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();

UPDATE lpk_res
SET lazy_probe_ok = (
  SELECT COALESCE(idx_tup_fetch, 0) > 0 AND COALESCE(idx_tup_fetch, 0) <= 64
  FROM pg_stat_user_indexes
  WHERE indexrelname = 'lpk_mappings_perm_idx'
);

DO $$
DECLARE
  q text := pg_temp.lpk_query();
  diff_ab int;
  diff_ba int;
BEGIN
  CREATE TEMP TABLE _lpk_on (lvl text, cat text, sub text, avg_score numeric, pos bigint, facts_cnt bigint);
  CREATE TEMP TABLE _lpk_off (lvl text, cat text, sub text, avg_score numeric, pos bigint, facts_cnt bigint);
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.agg_force', 'on', true);
  EXECUTE 'INSERT INTO _lpk_on ' || q;
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'INSERT INTO _lpk_off ' || q;

  SELECT count(*) INTO diff_ab FROM (SELECT * FROM _lpk_on EXCEPT ALL SELECT * FROM _lpk_off) d;
  SELECT count(*) INTO diff_ba FROM (SELECT * FROM _lpk_off EXCEPT ALL SELECT * FROM _lpk_on) d;

  UPDATE lpk_res SET parity_ok = (diff_ab = 0 AND diff_ba = 0);
  DROP TABLE _lpk_on, _lpk_off;
END $$;

SELECT streamed_ok, lazy_probe_ok, parity_ok FROM lpk_res;

DROP TABLE lpk_facts, lpk_mappings, lpk_entities;
RESET ALL;
