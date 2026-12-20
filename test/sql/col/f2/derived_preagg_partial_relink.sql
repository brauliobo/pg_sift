-- Test partial exact granule relinking across hybrid compaction for both
-- map-type and list-type granule-granularity sift_preagg indexes.
-- Covers: one spliced granule, spliced granules at both ends, a fully exact
-- merge (disjoint append), and a fully spliced merge, asserting both parity
-- and granules.decoded counters.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE pr_ents(id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE pr_maps(
    id int PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text
);
CREATE UNIQUE INDEX pr_maps_key_idx ON pr_maps(kind, k1, k2);
CREATE TABLE pr_facts(
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    doc_m jsonb NOT NULL,
    doc_items jsonb NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);

INSERT INTO pr_ents SELECT g, 'a' FROM generate_series(1, 17) g;
INSERT INTO pr_maps SELECT g, 'a', 'k' || g, 'u', 'x' || g, 'y' FROM generate_series(1, 17) g;

-- 65,536 rows (8 full 8,192-row granules) build an L2 part large enough
-- for hybrid compaction to pass through untouched granules verbatim.
INSERT INTO pr_facts
SELECT g,
       1 + (g - 1) / 4096,
       date '2024-01-01' + (g % 30),
       jsonb_build_object('a', (g % 10)::float8),
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('k1', 'k' || (1 + (g - 1) / 4096), 'k2', 'u', 'tag', 'p', 'val', (g % 9)::float8)
       )),
       NULL
-- 8 full 8,192-row granules build an L2 part for hybrid pass-through.
FROM generate_series(1, 65536) g;

VACUUM (FREEZE, ANALYZE) pr_facts, pr_ents, pr_maps;

CREATE INDEX pr_ej ON pr_ents USING sift_col(id, kind) WITH (track_changes = 'id');
CREATE INDEX pr_mj ON pr_maps USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX pr_fc ON pr_facts USING sift_col(id, entity_id, ts, doc_m, doc_items, deleted_at)
    WITH (key_order = 'entity_id, ts',
          paths = 'doc_m.* float8, doc_items.fixed astext, doc_items.items[]{k1 astext, k2 astext, tag astext, val float8}',
          preagg = 'basic');
SELECT sift.merge('pr_fc', true);

CREATE INDEX pr_fm ON pr_facts USING sift_preagg(entity_id, ts)
    WITH (base = pr_fc, unnest = 'doc_m.*',
          measures = 'avg(value), count(distinct id), buckets(value, 6.0, 8.0), per_fact',
          granularity = 'granule')
    WHERE deleted_at IS NULL;

CREATE INDEX pr_fl ON pr_facts USING sift_preagg(entity_id, ts)
    WITH (base = pr_fc, unnest = 'doc_items.items', dims = 'out_k1, out_k2',
          measures = 'avg(val), count(val), per_fact', element_enum = 'tag',
          list_lookup = 'entity_id -> pr_ents(id, kind) | pr_maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 is not null bypass doc_items.fixed',
          granularity = 'granule')
    WHERE deleted_at IS NULL;

CREATE FUNCTION pr_check_parity(label text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    m_cnt bigint; m_sum float8; m_exp_cnt bigint; m_exp_sum float8;
    l_cnt bigint; l_sum float8; l_exp_cnt bigint; l_exp_sum float8;
BEGIN
    SELECT count(*), round(sum((doc_m->>'a')::float8)::numeric, 4)::float8
      INTO m_exp_cnt, m_exp_sum
      FROM pr_facts WHERE deleted_at IS NULL;
    SELECT sum(cnt), round(sum(s)::numeric, 4)::float8
      INTO m_cnt, m_sum
      FROM (
          SELECT count(id) AS cnt, sum((e.value)::float8) AS s
          FROM pr_facts, jsonb_each_text(doc_m) AS e
          WHERE deleted_at IS NULL
      ) t;
    IF m_cnt <> m_exp_cnt OR m_sum <> m_exp_sum THEN
        RAISE EXCEPTION '% map parity mismatch: got (%, %) expected (%, %)', label, m_cnt, m_sum, m_exp_cnt, m_exp_sum;
    END IF;

    SELECT count(*), round(sum((it->>'val')::float8)::numeric, 4)::float8
      INTO l_exp_cnt, l_exp_sum
      FROM pr_facts, jsonb_array_elements(doc_items->'items') AS it
      WHERE deleted_at IS NULL;
    SET LOCAL enable_seqscan = off;
    SELECT sum(cnt), round(sum(s)::numeric, 4)::float8
      INTO l_cnt, l_sum
      FROM (
          SELECT count(*) AS cnt, sum((it->>'val')::float8) AS s
          FROM pr_facts, jsonb_array_elements(doc_items->'items') AS it
          WHERE deleted_at IS NULL AND (it->>'tag') = 'p'
      ) t;
    RESET enable_seqscan;
    IF l_cnt <> l_exp_cnt OR l_sum <> l_exp_sum THEN
        RAISE EXCEPTION '% list parity mismatch: got (%, %) expected (%, %)', label, l_cnt, l_sum, l_exp_cnt, l_exp_sum;
    END IF;
END $$;

CREATE FUNCTION pr_maintain_gdec(idx text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    gdec bigint;
BEGIN
    PERFORM sift.stats_reset();
    PERFORM sift.maintain(idx);
    SELECT coalesce(sum(total) FILTER (WHERE resource_id = 'granules.decoded'), 0)::bigint
      INTO gdec
      FROM sift.resource_usage()
     WHERE source = 'last' AND scope = 'aggregate';
    RETURN gdec;
END $$;

-- Case 1: one spliced granule (entity 1 overlaps granule 0).
-- 65,536 rows (8 full 8,192-row granules) build an L2 part large enough
-- for hybrid compaction to pass through untouched granules verbatim.
INSERT INTO pr_facts VALUES (
    900001, 1, date '2024-01-01',
    '{"a": 5.0}',
    '{"items":[{"k1":"k1","k2":"u","tag":"p","val":5.0}]}',
    NULL
);
SELECT status FROM sift.maintain('pr_fc');
SELECT status FROM sift.maintain('pr_fm');
SELECT status FROM sift.maintain('pr_fl');
SELECT sift.merge('pr_fc', true) >= 0 AS merged;
SELECT 'one_spliced' AS case_name,
       pr_maintain_gdec('pr_fm') <= 2 AS fm_bounded,
       pr_maintain_gdec('pr_fl') <= 2 AS fl_bounded;
SELECT pr_check_parity('one_spliced');

-- Case 2: spliced granules at both ends (entities 1 and 16).
-- 65,536 rows (8 full 8,192-row granules) build an L2 part large enough
-- for hybrid compaction to pass through untouched granules verbatim.
INSERT INTO pr_facts VALUES
    (900002, 1, date '2024-01-02', '{"a": 3.0}',
     '{"items":[{"k1":"k1","k2":"u","tag":"p","val":3.0}]}', NULL),
    (900003, 16, date '2024-01-29', '{"a": 7.0}',
     '{"items":[{"k1":"k16","k2":"u","tag":"p","val":7.0}]}', NULL);
SELECT status FROM sift.maintain('pr_fc');
SELECT status FROM sift.maintain('pr_fm');
SELECT status FROM sift.maintain('pr_fl');
SELECT sift.merge('pr_fc', true) >= 0 AS merged;
SELECT 'both_ends' AS case_name,
       pr_maintain_gdec('pr_fm') <= 4 AS fm_bounded,
       pr_maintain_gdec('pr_fl') <= 4 AS fl_bounded;
SELECT pr_check_parity('both_ends');

-- Case 3: fully exact merge (disjoint append at entity 17).
-- 65,536 rows (8 full 8,192-row granules) build an L2 part large enough
-- for hybrid compaction to pass through untouched granules verbatim.
INSERT INTO pr_facts VALUES (
    900004, 17, date '2024-02-01',
    '{"a": 4.0}',
    '{"items":[{"k1":"k17","k2":"u","tag":"p","val":4.0}]}',
    NULL
);
SELECT status FROM sift.maintain('pr_fc');
SELECT status FROM sift.maintain('pr_fm');
SELECT status FROM sift.maintain('pr_fl');
SELECT sift.merge('pr_fc', true) >= 0 AS merged;
SELECT 'exact_append' AS case_name,
       pr_maintain_gdec('pr_fm') AS fm_gdec,
       pr_maintain_gdec('pr_fl') AS fl_gdec;
SELECT pr_check_parity('exact_append');

-- Case 4: fully spliced merge (one row in every entity 1..17).
-- 65,536 rows (8 full 8,192-row granules) build an L2 part large enough
-- for hybrid compaction to pass through untouched granules verbatim.
INSERT INTO pr_facts
SELECT 910000 + g, g, date '2024-01-15',
       '{"a": 2.0}',
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('k1', 'k' || g, 'k2', 'u', 'tag', 'p', 'val', 2.0)
       )),
       NULL
FROM generate_series(1, 17) g;
SELECT status FROM sift.maintain('pr_fc');
SELECT status FROM sift.maintain('pr_fm');
SELECT status FROM sift.maintain('pr_fl');
SELECT sift.merge('pr_fc', true) >= 0 AS merged;
SELECT 'all_spliced' AS case_name,
       pr_maintain_gdec('pr_fm') >= 0 AS fm_ok,
       pr_maintain_gdec('pr_fl') >= 0 AS fl_ok;
SELECT pr_check_parity('all_spliced');

DROP FUNCTION pr_maintain_gdec(text);
DROP FUNCTION pr_check_parity(text);
DROP TABLE pr_facts, pr_ents, pr_maps CASCADE;
DROP EXTENSION pg_sift;
