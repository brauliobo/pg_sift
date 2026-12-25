-- Scope route and summary planning memos must support arbitrary key-list lengths
-- (> 64 keys), preserve route share computed during candidate selection, and skip
-- exact router construction when key_share already exceeds ROUTE_SHARE_MAX.
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE SCHEMA rm64;
SET search_path TO rm64, public;

CREATE TABLE ents (id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE mem2 (k2 int NOT NULL, ent_id int NOT NULL);
CREATE TABLE maps (id int PRIMARY KEY, kind text NOT NULL, k1 text NOT NULL, k2 text NOT NULL, tag text);
CREATE TABLE facts (
  id bigint PRIMARY KEY,
  ent_id int NOT NULL,
  d date NOT NULL,
  doc jsonb NOT NULL
);

INSERT INTO ents SELECT e, 'k' || (e % 3) FROM generate_series(1, 2000) e;
-- 70 groups covering >70% of entities so 64 or 65 keys exceed ROUTE_SHARE_MAX (0.60).
INSERT INTO mem2
SELECT g, 1 + ((g * 41 + j * 11) % 2000)
FROM generate_series(1, 70) g, generate_series(1, 35) j
ON CONFLICT DO NOTHING;
CREATE UNIQUE INDEX mem2_pk ON mem2 (ent_id, k2);
CREATE INDEX mem2_k2 ON mem2 (k2, ent_id);

INSERT INTO maps
SELECT i, 'k' || (i % 3), 'a' || ((i / 3) % 10), 'b' || ((i / 30) % 10), 'tag_' || (i % 20)
FROM generate_series(0, 299) i;
CREATE UNIQUE INDEX maps_key ON maps (kind, k1, k2) INCLUDE (tag);
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

INSERT INTO facts
SELECT i::bigint,
       1 + ((i - 1) % 2000),
       date '2024-01-01' + ((i * 19) % 400),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('k1', 'a' || (i % 10), 'k2', 'b' || ((i / 10) % 10), 'val', (1 + i % 9)::float8)
       ))
FROM generate_series(1, 10000) i;

CREATE INDEX by_day ON facts (ent_id, d);
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, d, doc)
  WITH (key_order = 'd, ent_id', paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}', preagg = 'off');
CREATE INDEX scope_b ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem2(ent_id, k2)', refresh = 'manual');
CREATE INDEX preagg_day ON facts USING sift_preagg (ent_id, d)
  WITH (base = col_idx, unnest = 'doc.items', dims = tag, measures = 'avg(val), count(val), per_fact', granularity = granule,
        list_lookup = 'ent_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (tag) where tag IS NOT NULL bypass doc.fixed');

ANALYZE ents, mem2, maps, facts;

CREATE FUNCTION rm64_query(nkeys int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  arr text;
BEGIN
  SELECT 'ARRAY[' || string_agg(g::text, ',') || ']' INTO arr FROM generate_series(1, nkeys) g;
  RETURN format($q$
    WITH ent_scope AS NOT MATERIALIZED (
      SELECT e.id, e.kind FROM ents e
      WHERE e.id IN (SELECT m2.ent_id FROM mem2 m2 WHERE m2.k2 = ANY(%s))
    ),
    base_f AS NOT MATERIALIZED (
      SELECT f.id, f.ent_id, f.doc, e.kind, 'cur'::text AS period
      FROM facts f JOIN ent_scope e ON e.id = f.ent_id
      WHERE f.d >= date '2025-01-01' AND f.d <= date '2025-01-31'
      UNION ALL
      SELECT f.id, f.ent_id, f.doc, e.kind, 'prev'::text AS period
      FROM facts f JOIN ent_scope e ON e.id = f.ent_id
      WHERE f.d >= date '2024-01-01' AND f.d <= date '2024-01-31'
    ),
    mapped AS NOT MATERIALIZED (
      SELECT f.id, f.ent_id, f.period,
             CASE WHEN f.doc ? 'fixed' THEN it.tag ELSE mp.tag END AS tag,
             it.k2 AS sub, it.val
      FROM base_f f
      JOIN LATERAL (SELECT x.k1, x.k2, x.tag, x.val FROM jsonb_to_recordset(f.doc->'items') AS x(k1 text, k2 text, tag text, val float8) WHERE x.val IS NOT NULL) it ON true
      LEFT JOIN LATERAL (SELECT m.tag FROM maps m WHERE m.kind = f.kind AND m.k1 = it.k1 AND m.k2 = it.k2 AND m.tag IS NOT NULL AND NOT (f.doc ? 'fixed') LIMIT 1) mp ON true
    ),
    per_fact AS (
      SELECT * FROM (
        SELECT id, ent_id, period, tag, sub, avg(val) AS v, count(id) AS n FROM mapped WHERE tag IS NOT NULL GROUP BY id, ent_id, period, tag, sub
        UNION ALL
        SELECT id, ent_id, period, tag, NULL::text AS sub, avg(val) AS v, count(id) AS n FROM mapped WHERE tag IS NOT NULL GROUP BY id, ent_id, period, tag
      ) t1
      UNION ALL
      SELECT id, ent_id, period, NULL::text AS tag, NULL::text AS sub, avg(val) AS v, count(id) AS n FROM mapped GROUP BY id, ent_id, period
    )
    SELECT period, coalesce(tag, 'all') AS tag, sub, round(avg(v)::numeric, 6) AS avg_v, sum(n)::bigint AS cnt
    FROM per_fact GROUP BY period, coalesce(tag, 'all'), sub ORDER BY period, tag, sub
  $q$, arr);
END $$;

-- Bidirectional EXCEPT ALL parity on 65 keys and 70 keys (ON vs OFF).
CREATE FUNCTION rm64_parity(nkeys int) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  q text := rm64_query(nkeys);
  d1 int;
  d2 int;
BEGIN
  EXECUTE 'CREATE TEMP TABLE _rm64_on ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_agg', 'off', true);
  PERFORM set_config('sift.enable_scan', 'off', true);
  EXECUTE 'CREATE TEMP TABLE _rm64_off ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.enable_scan', 'on', true);
  SELECT count(*) INTO d1 FROM (SELECT * FROM _rm64_on EXCEPT ALL SELECT * FROM _rm64_off) x;
  SELECT count(*) INTO d2 FROM (SELECT * FROM _rm64_off EXCEPT ALL SELECT * FROM _rm64_on) x;
  DROP TABLE _rm64_on, _rm64_off;
  RETURN d1 = 0 AND d2 = 0;
END $$;

SELECT rm64_parity(65) AS parity_65, rm64_parity(70) AS parity_70;

CREATE TEMP TABLE _rm64_m (
  hit64 int, scope64 int, jrnl64 int,
  hit65 int, scope65 int, jrnl65 int
);
INSERT INTO _rm64_m VALUES (0, 0, 0, 0, 0, 0);

-- Warm and measure 64 keys.
DO $$
DECLARE j jsonb;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON, BUFFERS, COSTS) ' || rm64_query(64) INTO j;
END $$;
SELECT pg_stat_force_next_flush() IS NOT NULL AS flushed;
SELECT pg_stat_reset() IS NOT NULL AS reset_ok;
DO $$
DECLARE j jsonb;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON, BUFFERS, COSTS) ' || rm64_query(64) INTO j;
  UPDATE _rm64_m SET hit64 = COALESCE((j->0->'Planning'->>'Shared Hit Blocks')::int, 0);
END $$;
SELECT pg_stat_force_next_flush() IS NOT NULL AS flushed;
UPDATE _rm64_m SET
  scope64 = COALESCE((SELECT idx_blks_hit::int FROM pg_statio_user_indexes WHERE schemaname = 'rm64' AND indexrelname = 'scope_b'), 0),
  jrnl64  = COALESCE((SELECT idx_blks_hit::int FROM pg_statio_user_indexes WHERE schemaname = 'rm64' AND indexrelname LIKE 'mem2_%_sift_journal'), 0);

-- Warm and measure 65 keys.
DO $$
DECLARE j jsonb;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON, BUFFERS, COSTS) ' || rm64_query(65) INTO j;
END $$;
SELECT pg_stat_force_next_flush() IS NOT NULL AS flushed;
SELECT pg_stat_reset() IS NOT NULL AS reset_ok;
DO $$
DECLARE j jsonb;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON, BUFFERS, COSTS) ' || rm64_query(65) INTO j;
  UPDATE _rm64_m SET hit65 = COALESCE((j->0->'Planning'->>'Shared Hit Blocks')::int, 0);
END $$;
SELECT pg_stat_force_next_flush() IS NOT NULL AS flushed;
UPDATE _rm64_m SET
  scope65 = COALESCE((SELECT idx_blks_hit::int FROM pg_statio_user_indexes WHERE schemaname = 'rm64' AND indexrelname = 'scope_b'), 0),
  jrnl65  = COALESCE((SELECT idx_blks_hit::int FROM pg_statio_user_indexes WHERE schemaname = 'rm64' AND indexrelname LIKE 'mem2_%_sift_journal'), 0);

SELECT hit65 <= hit64 + 25 AS no_hit_cliff,
       scope65 <= 6 AS no_scope_cliff,
       jrnl65 <= 4 AS no_jrnl_cliff
FROM _rm64_m;

DROP TABLE _rm64_m;
RESET search_path;
DROP SCHEMA rm64 CASCADE;
