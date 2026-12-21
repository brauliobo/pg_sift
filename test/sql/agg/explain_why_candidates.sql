-- sift.explain_why() keeps distinct candidate_index rows for sift_proj, sift_scope, and sift_preagg
-- and reports winner=<index> detail on cost-losing summary candidates.

\set ON_ERROR_STOP on

DROP TABLE IF EXISTS ewc_facts CASCADE;
DROP TABLE IF EXISTS ewc_mem CASCADE;

CREATE TABLE ewc_mem (
  k1 int NOT NULL,
  k2 int NOT NULL,
  deleted_at timestamptz
);
CREATE INDEX ewc_mem_active ON ewc_mem (k1, k2) WHERE deleted_at IS NULL;
INSERT INTO ewc_mem SELECT 1, g, NULL FROM generate_series(1, 20) g;

CREATE TABLE ewc_facts (
  id bigserial PRIMARY KEY,
  k2 int NOT NULL,
  ts date NOT NULL,
  deleted_at timestamptz,
  tag text,
  val double precision,
  num int,
  doc jsonb NOT NULL
);

INSERT INTO ewc_facts (k2, ts, tag, val, num, doc)
SELECT ((g - 1) % 30) + 1,
       date '2026-01-01' + (((g * 7) % 120) || ' days')::interval,
       't' || (g % 4),
       ((g % 10) + 1)::float8,
       g % 5,
       jsonb_build_object('m', jsonb_build_object('a', ((g % 10) + 1)::float8))
FROM generate_series(1, 3000) g;

CREATE INDEX ewc_facts_col ON ewc_facts USING sift_col (id, k2, ts, deleted_at, tag, val, num, doc)
  WITH (key_order = 'k2, ts', paths = 'doc.m.* float8');

CREATE INDEX ewc_proj_a ON ewc_facts USING sift_proj (num, ts, id) INCLUDE (k2, val) WITH (base = ewc_facts_col);
CREATE INDEX ewc_proj_b ON ewc_facts USING sift_proj (val, id) INCLUDE (k2, ts) WITH (base = ewc_facts_col);

CREATE INDEX ewc_scope_a ON ewc_facts USING sift_scope (k2, ts)
  WITH (base = ewc_facts_col, pairs = 'ewc_mem(k2, k1) using ewc_mem_active', dims = 'tag', measures = 'val')
  WHERE deleted_at IS NULL;
CREATE INDEX ewc_scope_b ON ewc_facts USING sift_scope (k2, ts)
  WITH (base = ewc_facts_col, pairs = 'ewc_mem(k2, k1) using ewc_mem_active', dims = 'num', measures = 'val')
  WHERE deleted_at IS NULL;

CREATE INDEX ewc_preagg_month ON ewc_facts USING sift_preagg (k2, date_trunc('month'::text, ts::timestamp without time zone), tag)
  WITH (base = ewc_facts_col, unnest = 'doc.m.*', measures = 'avg(value), count(distinct id)', granularity = granule)
  WHERE deleted_at IS NULL;
CREATE INDEX ewc_preagg_day ON ewc_facts USING sift_preagg (k2, ts, tag)
  WITH (base = ewc_facts_col, unnest = 'doc.m.*', measures = 'avg(value), count(distinct id)', granularity = granule)
  WHERE deleted_at IS NULL;

ANALYZE ewc_mem;
ANALYZE ewc_facts;

SELECT arm, used, candidate_index, slug,
       (reason IS NOT NULL AND position('winner=' || (
         SELECT candidate_index FROM sift.explain_why($$
           SELECT date_trunc('month', ts)::date AS mo, kv.key, avg((kv.value #>> '{}')::float8), count(DISTINCT f.id)
           FROM ewc_facts f CROSS JOIN LATERAL jsonb_each(f.doc->'m') kv
           WHERE f.deleted_at IS NULL AND f.ts >= '2026-01-01' AND f.ts < '2026-04-01'
           GROUP BY 1, 2
         $$) w WHERE w.arm = 'sift_preagg' AND w.used LIMIT 1
       ) IN reason) > 0) AS has_winner_detail
FROM sift.explain_why($$
  SELECT date_trunc('month', ts)::date AS mo, kv.key, avg((kv.value #>> '{}')::float8), count(DISTINCT f.id)
  FROM ewc_facts f CROSS JOIN LATERAL jsonb_each(f.doc->'m') kv
  WHERE f.deleted_at IS NULL AND f.ts >= '2026-01-01' AND f.ts < '2026-04-01'
  GROUP BY 1, 2
$$)
WHERE arm = 'sift_preagg'
ORDER BY used DESC, candidate_index;

SELECT arm, used, candidate_index, slug
FROM sift.explain_why('SELECT id, num, ts, val FROM ewc_facts WHERE deleted_at IS NULL AND num = 2 ORDER BY ts DESC, id DESC LIMIT 10')
WHERE arm = 'sift_proj'
ORDER BY used DESC, candidate_index;

SELECT arm, used, candidate_index, slug
FROM sift.explain_why('SELECT id, val FROM ewc_facts WHERE deleted_at IS NULL ORDER BY val ASC NULLS FIRST, id ASC LIMIT 10')
WHERE arm = 'sift_proj'
ORDER BY candidate_index;

SELECT arm, used, candidate_index, slug
FROM sift.explain_why($$
  SELECT tag, count(DISTINCT id)
  FROM ewc_facts
  WHERE deleted_at IS NULL AND k2 IN (SELECT k2 FROM ewc_mem WHERE k1 = 1 AND deleted_at IS NULL)
  GROUP BY 1
$$)
WHERE arm = 'sift_scope'
ORDER BY candidate_index;

DROP TABLE ewc_facts CASCADE;
DROP TABLE ewc_mem CASCADE;
