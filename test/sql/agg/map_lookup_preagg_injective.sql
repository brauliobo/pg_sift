-- Track 10E-A: map_preagg over small LEFT JOIN (row_dim, map_key) mapping tables with per-granule injectivity
--   P1: Section 0 P1: clean granules answered from stored aggregates, colliding granule falls back to exact scan
--   P2: Section 0 P2: combined kmap (LEFT JOIN on (src_id, m.k)) + entity ldim (JOIN t10e_entities)
--   P3..P9: 1-key kmap, e_qual filtering collision, multi-match !has_count_rows, GROUPING SETS, text attr key, empty t_kmap, jsonb_each_text
--   N1..N7 (Adversarial): duplicate t_kmap keys, fallback-vs-mapped collision, NULL join keys, (X, NULL) sentinel collision,
--                         nondeterministic collation, volatile/raising kmap exprs, GROUPING SETS dropping kmap key
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';

CREATE TABLE t10e_entities (
  id int PRIMARY KEY,
  city text
) WITH (autovacuum_enabled = false);
INSERT INTO t10e_entities VALUES (1, 'alpha'), (2, 'alpha'), (3, 'beta'), (4, 'beta');

CREATE TABLE t10e_group_members (
  group_id int NOT NULL,
  entity_id int NOT NULL,
  deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX t10e_gm_active ON t10e_group_members (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO t10e_group_members VALUES (10, 1, NULL), (10, 2, NULL), (10, 3, NULL);

CREATE TABLE t10e_kmap (
  src_id int NOT NULL,
  src_key text NOT NULL,
  mapped_cat text,
  mapped_sub text,
  PRIMARY KEY (src_id, src_key)
) WITH (autovacuum_enabled = false);
-- src_id=1: clean 1-to-1 remap (no collisions)
-- src_id=2: colliding remap ('k1' and 'k2' BOTH map to ('mc1', NULL))
INSERT INTO t10e_kmap VALUES
  (1, 'k1', 'mc1', 'ms1'),
  (1, 'k2', 'mc2', NULL),
  (2, 'k1', 'mc1', NULL),
  (2, 'k2', 'mc1', NULL);

CREATE TABLE t10e_kmap_1k (
  src_key text PRIMARY KEY,
  mapped_cat text,
  mapped_sub text
) WITH (autovacuum_enabled = false);
INSERT INTO t10e_kmap_1k VALUES
  ('k1', 'mc1', 'ms1'),
  ('k2', 'mc2', NULL);

CREATE TABLE t10e_kmap_dup (
  src_id int NOT NULL,
  src_key text NOT NULL,
  mapped_cat text,
  mapped_sub text
) WITH (autovacuum_enabled = false);
INSERT INTO t10e_kmap_dup VALUES
  (1, 'k1', 'mc1', 'ms1'),
  (1, 'k1', 'mc1', 'ms2'),
  (1, 'k2', 'mc2', NULL);

CREATE TABLE t10e_kmap_fb (
  src_id int NOT NULL,
  src_key text NOT NULL,
  mapped_cat text,
  mapped_sub text,
  PRIMARY KEY (src_id, src_key)
) WITH (autovacuum_enabled = false);
-- 'k1' maps to ('mc1', NULL), while 'mc1' is NOT in t10e_kmap_fb and falls back to ('mc1', NULL)
INSERT INTO t10e_kmap_fb VALUES
  (1, 'k1', 'mc1', NULL);

CREATE TABLE t10e_kmap_nulls (
  src_id int,
  src_key text,
  mapped_cat text,
  mapped_sub text
) WITH (autovacuum_enabled = false);
INSERT INTO t10e_kmap_nulls VALUES
  (NULL, 'k1', 'bad_null_src', NULL),
  (1, NULL, 'bad_null_key', NULL),
  (1, 'k1', 'mc1', 'ms1');

CREATE TABLE t10e_kmap_empty (
  src_id int NOT NULL,
  src_key text NOT NULL,
  mapped_cat text,
  mapped_sub text
) WITH (autovacuum_enabled = false);

CREATE TABLE t10e_kmap_seg (
  seg text NOT NULL,
  src_key text NOT NULL,
  mapped_cat text,
  mapped_sub text,
  PRIMARY KEY (seg, src_key)
) WITH (autovacuum_enabled = false);
INSERT INTO t10e_kmap_seg VALUES
  ('s0', 'k1', 'mc1', 'ms1'),
  ('s1', 'k1', 'mc1_s1', NULL);

CREATE TABLE t10e_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  src_id int NOT NULL,
  seg text NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamp,
  metrics jsonb
) WITH (autovacuum_enabled = false);

-- Entity 1 & 2 (rows 1..8000): src_id = 1 ONLY (clean)
-- Entity 3 (rows 8001..12000): src_id = 2 (colliding 'k1'/'k2')
INSERT INTO t10e_facts
SELECT
  g,
  CASE WHEN g <= 8000 THEN 1 + ((g - 1) % 2) ELSE 3 END,
  CASE WHEN g <= 8000 THEN 1 ELSE 2 END,
  CASE WHEN g % 2 = 0 THEN 's0' ELSE 's1' END,
  DATE '2025-01-01' + ((g * 7) % 360),
  NULL,
  jsonb_build_object(
    'overall', round((5.0 + (g % 6))::numeric, 1),
    'k1', round((4.0 + (g % 7))::numeric, 1),
    'k2', round((6.0 + (g % 5))::numeric, 1)
  )
FROM generate_series(1, 12000) g;

VACUUM (FREEZE, ANALYZE) t10e_entities, t10e_group_members, t10e_kmap, t10e_kmap_1k,
  t10e_kmap_dup, t10e_kmap_fb, t10e_kmap_nulls, t10e_kmap_empty, t10e_kmap_seg, t10e_facts;

CREATE INDEX t10e_facts_sift ON t10e_facts USING sift_col
  (id, entity_id, src_id, seg, event_date, deleted_at, metrics)
WITH (
  key_order = 'entity_id, event_date',
  paths = 'metrics.* float8',
  buckets = 'metrics.*: [6.0, 8.0]',
  preagg = 'cube(src_id; seg)',
  scope = 'group_id: entity_id -> t10e_group_members(entity_id, group_id) using t10e_gm_active max_multiplicity(3)'
);
ANALYZE t10e_entities, t10e_group_members, t10e_kmap, t10e_kmap_1k,
  t10e_kmap_dup, t10e_kmap_fb, t10e_kmap_nulls, t10e_kmap_empty, t10e_kmap_seg, t10e_facts;

CREATE FUNCTION pg_temp.check_10e(
  tag text,
  q text,
  want_mode text   -- 'all' | 'partial' | 'none'
) RETURNS TABLE(label text, parity_ok bool, plan_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
  l text;
  stored_agg int := 0;
  gran_scanned int := 0;
  scope_stored bool := false;
  diff bigint := 0;
  is_f1 bool := coalesce(current_setting('sift.test_create_format1', true), 'off') = 'on';
BEGIN
  PERFORM set_config('sift.enable_scan', 'on', true);
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.enable_col_scan', 'on', true);
  FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, SUMMARY OFF, TIMING OFF) ' || q LOOP
    stored_agg := stored_agg + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
    gran_scanned := gran_scanned + coalesce(substring(l from 'Granules:\s*(\d+) scanned')::int, 0);
    scope_stored := scope_stored OR (l LIKE '%Scope Source: Stored summary%');
  END LOOP;
  EXECUTE 'CREATE TEMP TABLE _on ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_agg', 'off', true);
  PERFORM set_config('sift.enable_col_scan', 'off', true);
  EXECUTE 'CREATE TEMP TABLE _off ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_scan', 'on', true);
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config('sift.enable_col_scan', 'on', true);
  SELECT count(*) INTO diff FROM ((TABLE _on EXCEPT ALL TABLE _off) UNION ALL (TABLE _off EXCEPT ALL TABLE _on)) x;
  DROP TABLE _on, _off;
  label := tag;
  parity_ok := (diff = 0);
  IF is_f1 THEN
    plan_ok := true;
  ELSIF want_mode = 'all' THEN
    plan_ok := ((stored_agg > 0 OR scope_stored) AND gran_scanned = 0);
  ELSIF want_mode = 'partial' THEN
    plan_ok := (stored_agg > 0 AND gran_scanned > 0);
  ELSE
    plan_ok := (stored_agg = 0);
  END IF;
  IF NOT parity_ok THEN
    RAISE EXCEPTION '% parity mismatch: diff=%', tag, diff;
  END IF;
  IF NOT plan_ok THEN
    RAISE EXCEPTION '% plan mismatch: want=% stored_agg=% gran_scanned=%',
      tag, want_mode, stored_agg, gran_scanned;
  END IF;
  RETURN NEXT;
END $$;

CREATE FUNCTION pg_temp.check_10e_err(tag text, q text)
RETURNS TABLE(label text, same_err bool)
LANGUAGE plpgsql AS $$
DECLARE
  s1 text := 'OK';
  s2 text := 'OK';
BEGIN
  BEGIN
    PERFORM set_config('sift.enable_agg', 'on', true);
    EXECUTE q;
  EXCEPTION WHEN OTHERS THEN
    s1 := SQLSTATE;
  END;
  BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE q;
  EXCEPTION WHEN OTHERS THEN
    s2 := SQLSTATE;
  END;
  PERFORM set_config('sift.enable_agg', 'on', true);
  label := tag;
  same_err := (s1 = s2);
  IF NOT same_err THEN
    RAISE EXCEPTION '% error parity mismatch: sift=% pg=%', tag, s1, s2;
  END IF;
  RETURN NEXT;
END $$;

-- P1: Section 0 P1: clean granules (entity 1 & 2, src_id=1) answer from stored aggregates;
-- colliding granule (entity 3, src_id=2) falls back to exact scan -> ZERO COUNT(DISTINCT id) overcounting
SELECT * FROM pg_temp.check_10e('P1_per_granule_kmap_partial', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
)
SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
       coalesce(km.mapped_sub, nullif(split_part(m.k, '_', 2), '')) AS sub,
       p.period,
       round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(DISTINCT f.id) AS c_id,
       count(DISTINCT f.entity_id) AS c_ent,
       count(DISTINCT f.id) FILTER (WHERE (m.v #>> '{}')::float8 >= 8.0) AS c_hi,
       count(DISTINCT f.id) FILTER (WHERE (m.v #>> '{}')::float8 < 6.0) AS c_lo
FROM t10e_facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31')
    OR (f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'))
GROUP BY 1, 2, 3
$q$, 'partial');

-- P2: Section 0 P2: Combined kmap + entity ldim (jsonb_build_object('city', e.city)) on src_id = 1
SELECT * FROM pg_temp.check_10e('P2_kmap_plus_entity_ldim', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)
)
SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
       coalesce(km.mapped_sub, nullif(split_part(m.k, '_', 2), '')) AS sub,
       p.period,
       jsonb_build_object('city', e.city) AS dim,
       round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts f
JOIN periods p ON f.event_date <@ p.rng
JOIN t10e_entities e ON e.id = f.entity_id
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL AND f.src_id = 1
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
GROUP BY 1, 2, 3, 4
$q$, 'all');

-- P3: 1-key kmap (ON km.src_key = m.k) with COUNT(DISTINCT f.id)
SELECT * FROM pg_temp.check_10e('P3_1key_kmap', $q$
SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
       coalesce(km.mapped_sub, nullif(split_part(m.k, '_', 2), '')) AS sub,
       round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap_1k km ON km.src_key = m.k
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
GROUP BY 1, 2
$q$, 'all');

-- P4: e_qual (m.k <> 'k2') eliminates the colliding key on src_id=2 -> ALL granules hit stored aggregates
SELECT * FROM pg_temp.check_10e('P4_kmap_equal_eliminates_collision', $q$
SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
       coalesce(km.mapped_sub, nullif(split_part(m.k, '_', 2), '')) AS sub,
       round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL
  AND m.k <> 'k2'
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
GROUP BY 1, 2
$q$, 'all');

-- P5: Multi-match kmap WITHOUT COUNT(DISTINCT f.id) (!has_count_rows) -> iterates chain cleanly
SELECT * FROM pg_temp.check_10e('P5_multimatch_no_count_rows', $q$
SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
       coalesce(km.mapped_sub, nullif(split_part(m.k, '_', 2), '')) AS sub,
       round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(*) AS cnt,
       count(DISTINCT f.entity_id) AS c_ent
FROM t10e_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap_dup km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
GROUP BY 1, 2
$q$, 'all');

-- P6: GROUPING SETS keeping (cat, sub) in common_mask
SELECT * FROM pg_temp.check_10e('P6_kmap_gsets_common', $q$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
)
SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
       coalesce(km.mapped_sub, nullif(split_part(m.k, '_', 2), '')) AS sub,
       f.entity_id, p.period, grouping(f.entity_id) AS grp_ent,
       round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL AND f.src_id = 1
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31')
    OR (f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'))
GROUP BY GROUPING SETS (
  (coalesce(km.mapped_cat, split_part(m.k, '_', 1)), coalesce(km.mapped_sub, nullif(split_part(m.k, '_', 2), '')), f.entity_id, p.period),
  (coalesce(km.mapped_cat, split_part(m.k, '_', 1)), coalesce(km.mapped_sub, nullif(split_part(m.k, '_', 2), '')), p.period)
)
$q$, 'all');

-- P7: TEXT-typed SAGG_SRC_ATTR join key (km.seg = f.seg AND km.src_key = m.k)
SELECT * FROM pg_temp.check_10e('P7_kmap_text_attr_key', $q$
SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
       coalesce(km.mapped_sub, nullif(split_part(m.k, '_', 2), '')) AS sub,
       round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap_seg km ON km.seg = f.seg AND km.src_key = m.k
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
GROUP BY 1, 2
$q$, 'all');

-- P8: Empty t_kmap LEFT JOIN emits NULL payloads cleanly
SELECT * FROM pg_temp.check_10e('P8_empty_kmap', $q$
SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
       km.mapped_sub AS sub,
       round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap_empty km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
GROUP BY 1, 2
$q$, 'all');

-- P9: jsonb_each_text (SAGG_E_EACH_TEXT) with kmap
SELECT * FROM pg_temp.check_10e('P9_jsonb_each_text_kmap', $q$
SELECT coalesce(km.mapped_cat, m.k) AS cat,
       km.mapped_sub AS sub,
       round(avg(m.v::float8)::numeric, 6) AS avg_v,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts f
CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
LEFT JOIN t10e_kmap km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL AND f.src_id = 1
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
GROUP BY 1, 2
$q$, 'all');

-- N1 (Adversarial): Non-unique t_kmap (duplicate (src_id, src_key)) + COUNT(DISTINCT f.id) -> MUST reject kmap preagg
SELECT * FROM pg_temp.check_10e('N1_dup_kmap_count_distinct_id', $q$
SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
       coalesce(km.mapped_sub, nullif(split_part(m.k, '_', 2), '')) AS sub,
       round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap_dup km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL AND f.src_id = 1
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
GROUP BY 1, 2
$q$, 'none');

-- N2 (Adversarial): Collision ONLY via fallback ('k1' -> 'mc1' via kmap while 'mc1' unmapped falls back to 'mc1')
CREATE TABLE t10e_facts_fb (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  src_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamp,
  metrics jsonb
) WITH (autovacuum_enabled = false);
INSERT INTO t10e_facts_fb
SELECT
  g,
  CASE WHEN g <= 8000 THEN 1 + ((g - 1) % 2) ELSE 3 END,
  CASE WHEN g <= 8000 THEN 1 ELSE 2 END,
  DATE '2025-07-01' + (g % 90),
  NULL,
  CASE
    WHEN g <= 8000 THEN jsonb_build_object('k1', 7.0 + (g % 3), 'k2', 8.0)
    ELSE jsonb_build_object('k1', 7.0 + (g % 3), 'mc1', 8.0)
  END
FROM generate_series(1, 12000) g;
VACUUM (FREEZE, ANALYZE) t10e_facts_fb;
CREATE INDEX t10e_facts_fb_sift ON t10e_facts_fb USING sift_col
  (id, entity_id, src_id, event_date, deleted_at, metrics)
WITH (
  key_order = 'entity_id, event_date',
  paths = 'metrics.* float8',
  buckets = 'metrics.*: [6.0, 8.0]',
  preagg = 'cube(src_id)'
);
ANALYZE t10e_facts_fb;
-- Add src_id=2 -> ('k1' -> ('mc1', NULL)); rows > 8192 (granule 1) have BOTH 'k1' and 'mc1' -> fallback collision!
INSERT INTO t10e_kmap_fb VALUES (2, 'k1', 'mc1', NULL);
ANALYZE t10e_kmap_fb;

SELECT * FROM pg_temp.check_10e('N2_fallback_vs_mapped_collision', $q$
SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
       coalesce(km.mapped_sub, nullif(split_part(m.k, '_', 2), '')) AS sub,
       round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts_fb f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap_fb km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL
GROUP BY 1, 2
$q$, 'partial');

-- N3 (Adversarial): NULL join key in fact table AND NULL join keys in t_kmap -> NULL=NULL never matches
CREATE TABLE t10e_facts_null (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  src_id int,
  event_date date NOT NULL,
  deleted_at timestamp,
  metrics jsonb
) WITH (autovacuum_enabled = false);
INSERT INTO t10e_facts_null
SELECT
  g,
  1 + ((g - 1) % 2),
  CASE WHEN g <= 8192 THEN NULL ELSE 1 END,
  DATE '2025-07-01' + (g % 90),
  NULL,
  jsonb_build_object('k1', 7.0 + (g % 3), 'k2', 8.0)
FROM generate_series(1, 12000) g;
VACUUM (FREEZE, ANALYZE) t10e_facts_null;
CREATE INDEX t10e_facts_null_sift ON t10e_facts_null USING sift_col
  (id, entity_id, src_id, event_date, deleted_at, metrics)
WITH (
  key_order = 'entity_id, event_date',
  paths = 'metrics.* float8',
  buckets = 'metrics.*: [6.0, 8.0]',
  preagg = 'cube(src_id)'
);
ANALYZE t10e_facts_null;

SELECT * FROM pg_temp.check_10e('N3_null_join_keys_no_match', $q$
SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
       km.mapped_sub AS sub,
       round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_v,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts_null f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap_nulls km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL
GROUP BY 1, 2
$q$, 'all');

-- N4 (Adversarial): Direct km.mapped_cat + km.mapped_sub where unmapped keys ALL become (NULL, NULL)
SELECT * FROM pg_temp.check_10e('N4_null_sentinel_collision', $q$
SELECT km.mapped_cat, km.mapped_sub, count(DISTINCT f.id) AS c_id
FROM t10e_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL AND f.src_id = 2
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
GROUP BY 1, 2
$q$, 'none');

-- N5 (Adversarial): Non-deterministic ICU collation on output key & join key -> rejected cleanly with exact parity
CREATE COLLATION t10e_ci_coll (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE t10e_kmap_coll (
  src_id int NOT NULL,
  src_key text NOT NULL,
  mapped_cat text COLLATE t10e_ci_coll
) WITH (autovacuum_enabled = false);
INSERT INTO t10e_kmap_coll VALUES (1, 'k1', 'A'), (1, 'k2', 'a');
VACUUM (FREEZE, ANALYZE) t10e_kmap_coll;

SELECT * FROM pg_temp.check_10e('N5a_nondet_coll_output_key', $q$
SELECT coalesce(km.mapped_cat, m.k COLLATE t10e_ci_coll) AS cat,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap_coll km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL AND f.src_id = 1
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
GROUP BY 1
$q$, 'none');

SELECT * FROM pg_temp.check_10e('N5b_nondet_coll_join_key', $q$
SELECT coalesce(km.mapped_cat, m.k) AS cat,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap km ON km.src_id = f.src_id AND km.src_key COLLATE t10e_ci_coll = m.k
WHERE f.deleted_at IS NULL AND f.src_id = 1
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
GROUP BY 1
$q$, 'none');

-- N6 (Adversarial): Volatile / raising expressions in kmap GROUP BY -> rejected cleanly with error parity
SELECT * FROM pg_temp.check_10e('N6a_volatile_kmap_expr', $q$
SELECT coalesce(km.mapped_cat, m.k) || (CASE WHEN random() < 0 THEN 'x' ELSE '' END) AS cat,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL AND f.src_id = 1
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
GROUP BY 1
$q$, 'none');

SELECT * FROM pg_temp.check_10e_err('N6b_raising_kmap_expr', $q$
SELECT coalesce(km.mapped_cat, (1 / (CASE WHEN m.k = 'k1' THEN 0 ELSE 1 END))::text) AS cat,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL AND f.src_id = 1
GROUP BY 1
$q$);

-- N7 (Adversarial): GROUPING SETS dropping kmap key -> must NOT overcount COUNT(DISTINCT f.id)
SELECT * FROM pg_temp.check_10e('N7_gsets_drop_kmap_key', $q$
SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
       f.entity_id,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL AND f.src_id = 1
  AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
GROUP BY GROUPING SETS (
  (coalesce(km.mapped_cat, split_part(m.k, '_', 1)), f.entity_id),
  (f.entity_id)
)
$q$, 'none');

-- P10: NestedLoop Left Join rescan parity with plain jexpr & SubPlan jexpr (zero ExecutorState / ExprContext leak)
BEGIN;
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_mergejoin = off;
SET LOCAL enable_material = off;

SELECT * FROM pg_temp.check_10e('P10a_nestedloop_rescan_plain_jexpr', $q$
SELECT g.tag, lat.cat, lat.sub, lat.c_id
FROM (VALUES ('a'), ('b'), ('c'), ('d'), ('e'), ('f')) g(tag)
LEFT JOIN (
  SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
         coalesce(km.mapped_sub, nullif(split_part(m.k, '_', 2), '')) AS sub,
         count(DISTINCT f.id) AS c_id
  FROM t10e_facts f
  CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
  LEFT JOIN t10e_kmap km ON km.src_id = f.src_id AND km.src_key = m.k
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
  GROUP BY 1, 2
) lat ON lat.cat <> g.tag
$q$, 'partial');

SELECT * FROM pg_temp.check_10e('P10b_nestedloop_rescan_subplan_jexpr', $q$
SELECT g.tag, lat.cat, lat.c_id
FROM (VALUES ('a'), ('b'), ('c'), ('d'), ('e'), ('f')) g(tag)
LEFT JOIN (
  SELECT CASE WHEN coalesce(km.mapped_cat, m.k) IN (SELECT k FROM (VALUES ('mc1'), ('overall')) s(k))
              THEN coalesce(km.mapped_cat, m.k) || '_top'
              ELSE coalesce(km.mapped_cat, m.k) || '_other' END AS cat,
         count(DISTINCT f.id) AS c_id
  FROM t10e_facts f
  CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
  LEFT JOIN t10e_kmap km ON km.src_id = f.src_id AND km.src_key = m.k
  WHERE f.deleted_at IS NULL AND f.src_id = 1
    AND f.entity_id IN (SELECT entity_id FROM t10e_group_members WHERE deleted_at IS NULL AND group_id = 10)
  GROUP BY 1
) lat ON lat.cat <> g.tag
$q$, 'all');
COMMIT;

-- P11: Multi-period shifted-month with unmatched '1000 years' period + year 294000 facts (period_row must update for matched period)
CREATE TABLE t10e_facts_shift (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  src_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamp,
  metrics jsonb
) WITH (autovacuum_enabled = false);
INSERT INTO t10e_facts_shift
SELECT g, 1, 1, DATE '294000-06-01' + (g % 20), NULL,
       jsonb_build_object('k1', 7.0 + (g % 3), 'k2', 8.0)
FROM generate_series(1, 200) g;
VACUUM (FREEZE, ANALYZE) t10e_facts_shift;
CREATE INDEX t10e_facts_shift_sift ON t10e_facts_shift USING sift_col
  (id, entity_id, src_id, event_date, deleted_at, metrics)
WITH (
  key_order = 'entity_id, event_date',
  paths = 'metrics.* float8',
  buckets = 'metrics.*: [6.0, 8.0]',
  preagg = 'cube(src_id)'
);
ANALYZE t10e_facts_shift;

SELECT * FROM pg_temp.check_10e('P11_multiperiod_shift_year294000', $q$
WITH periods AS (
  SELECT * FROM (VALUES
    ('p_ovf', daterange('2020-01-01', '2020-12-31', '[]'), INTERVAL '1000 years'),
    ('p_cur', daterange('294000-01-01', '294000-12-31', '[]'), INTERVAL '0 days')
  ) p(period, rng, iv)
)
SELECT coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
       p.period,
       ((date_trunc('month', f.event_date)::date + p.iv)::date) AS bdate,
       count(DISTINCT f.id) AS c_id
FROM t10e_facts_shift f
JOIN periods p ON f.event_date <@ p.rng
CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
LEFT JOIN t10e_kmap km ON km.src_id = f.src_id AND km.src_key = m.k
WHERE f.deleted_at IS NULL
  AND ((f.event_date >= '2020-01-01' AND f.event_date <= '2020-12-31')
    OR (f.event_date >= '294000-01-01' AND f.event_date <= '294000-12-31'))
GROUP BY 1, 2, 3
$q$, 'all');

DROP TABLE t10e_facts_shift, t10e_facts_null, t10e_facts_fb, t10e_facts, t10e_kmap_coll, t10e_kmap_seg,
  t10e_kmap_empty, t10e_kmap_nulls, t10e_kmap_fb, t10e_kmap_dup, t10e_kmap_1k,
  t10e_kmap, t10e_group_members, t10e_entities;
DROP COLLATION t10e_ci_coll;
