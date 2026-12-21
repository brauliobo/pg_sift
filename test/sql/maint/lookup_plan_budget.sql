-- Regression test: list_lookup + bypass granularity=granule sift_preagg must not
-- get trapped in 1-part micro-checkpoints on manual sift.maintain().

\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on

CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.progress_notices = off;

CREATE TABLE ents (
    id bigint PRIMARY KEY,
    kind text NOT NULL
);

CREATE TABLE maps (
    id bigserial PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text,
    flags int[]
);
CREATE INDEX maps_lookup_idx ON maps (kind, k1, k2);
CREATE INDEX ents_jrnl ON ents USING sift_col (id, kind) WITH (track_changes = id);
CREATE INDEX maps_jrnl ON maps USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (
    id bigserial PRIMARY KEY,
    entity_id bigint NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
);

INSERT INTO ents
SELECT g, 't0' FROM generate_series(1, 120) g;

INSERT INTO maps (kind, k1, k2, out_k1, out_k2, flags)
SELECT 't0', 'a' || g, 'b' || g, 'ok1_' || (g % 10), 'ok2_' || (g % 10), '{}'::int[]
FROM generate_series(1, 20000) g;

-- 120 daily base parts x 200 rows = 24,000 rows; every 3rd part is bypass-only (doc.flag='1').
INSERT INTO facts (entity_id, ts, doc)
SELECT
    d,
    DATE '2025-01-01' + (d - 1),
    CASE WHEN d % 3 = 0 THEN
        jsonb_build_object(
            'flag', '1',
            'items', jsonb_build_array(
                jsonb_build_object('k1', 'ok1_0', 'k2', 'ok2_0', 'tag', 'p', 'val', 7.5)
            )
        )
    ELSE
        jsonb_build_object(
            'items', jsonb_build_array(
                jsonb_build_object(
                    'k1', 'a' || (((d - 1) * 150 + r) % 20000 + 1),
                    'k2', 'b' || (((d - 1) * 150 + r) % 20000 + 1),
                    'tag', 'p', 'val', 7.5
                )
            )
        )
    END
FROM generate_series(1, 120) d, generate_series(1, 200) r;

VACUUM (FREEZE, ANALYZE) ents, maps, facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    time_slice = '1 day',
    paths = 'doc.flag astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = basic
);

-- Control: non-lookup granule preagg on the exact same 120-part base index.
CREATE INDEX preagg_plain ON facts USING sift_preagg (entity_id, ts)
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'k1',
    measures = 'avg(val), count(val), per_fact',
    element_enum = tag,
    granularity = granule
) WHERE deleted_at IS NULL;

-- Target: list_lookup + bypass granule preagg on the exact same 120-part base index.
CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL bypass doc.flag',
    granularity = granule
) WHERE deleted_at IS NULL;

-- Case 1: Single-row mapping change touching at most 1 part out of 120 under 256kB budget.
UPDATE maps SET out_k1 = 'ok1_single' WHERE id = 1;

SET maintenance_work_mem = '256kB';

DO $$
DECLARE
    st text;
    passes int := 0;
    zero_row_more_passes int := 0;
    rescanned bigint;
    total_rescanned bigint := 0;
    plain_st text;
BEGIN
    SELECT status INTO plain_st FROM sift.maintain('preagg_plain');
    IF plain_st <> 'done' THEN
        RAISE EXCEPTION 'control preagg_plain expected done in 1 pass, got %', plain_st;
    END IF;

    FOR i IN 1..8 LOOP
        PERFORM sift.stats_reset();
        SELECT status INTO st FROM sift.maintain('preagg_day');
        SELECT COALESCE(value, 0) INTO rescanned
        FROM sift.stats(local => true)
        WHERE name = 'base_rows_rescanned';
        passes := i;
        total_rescanned := total_rescanned + COALESCE(rescanned, 0);
        IF st = 'more' AND COALESCE(rescanned, 0) = 0 THEN
            zero_row_more_passes := zero_row_more_passes + 1;
        END IF;
        EXIT WHEN st = 'done';
    END LOOP;

    IF st <> 'done' OR passes > 2 OR zero_row_more_passes > 0 THEN
        RAISE EXCEPTION 'single_row_map_update trapped: status=%, passes=%, zero_row_more_passes=%, total_rescanned=%',
            st, passes, zero_row_more_passes, total_rescanned;
    END IF;
END $$;

-- Case 2: Multi-row mapping change (1,500 rows) under 256kB budget.
UPDATE maps SET out_k1 = 'ok1_batch' WHERE id <= 1500;

DO $$
DECLARE
    st text;
    passes int := 0;
    zero_row_more_passes int := 0;
    tiny_more_passes int := 0;
    rescanned bigint;
    total_rescanned bigint := 0;
BEGIN
    FOR i IN 1..8 LOOP
        PERFORM sift.stats_reset();
        SELECT status INTO st FROM sift.maintain('preagg_day');
        SELECT COALESCE(value, 0) INTO rescanned
        FROM sift.stats(local => true)
        WHERE name = 'base_rows_rescanned';
        passes := i;
        total_rescanned := total_rescanned + COALESCE(rescanned, 0);
        IF st = 'more' AND COALESCE(rescanned, 0) = 0 THEN
            zero_row_more_passes := zero_row_more_passes + 1;
        END IF;
        IF st = 'more' AND COALESCE(rescanned, 0) <= 200 THEN
            tiny_more_passes := tiny_more_passes + 1;
        END IF;
        EXIT WHEN st = 'done';
    END LOOP;

    IF st <> 'done' OR passes > 2 OR zero_row_more_passes > 0 OR tiny_more_passes > 0 THEN
        RAISE EXCEPTION 'batch_map_update trapped: status=%, passes=%, zero_row_more_passes=%, tiny_more_passes=%, total_rescanned=%',
            st, passes, zero_row_more_passes, tiny_more_passes, total_rescanned;
    END IF;
END $$;

-- Parity verification vs sift-off.
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT
    CASE WHEN jsonb_exists(f.doc, 'flag') THEN it.k1 ELSE m.out_k1 END AS out_k1,
    count(*) AS cnt,
    round(sum(it.val)::numeric, 4) AS sval
FROM facts f
JOIN ents e ON e.id = f.entity_id
CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, k2 text, tag text, val float8)
LEFT JOIN maps m ON NOT jsonb_exists(f.doc, 'flag')
    AND m.kind = e.kind AND m.k1 = it.k1 AND m.k2 = it.k2
    AND COALESCE(m.flags, '{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
WHERE f.deleted_at IS NULL
  AND (jsonb_exists(f.doc, 'flag') OR m.out_k1 IS NOT NULL)
GROUP BY 1
ORDER BY 1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT
    CASE WHEN jsonb_exists(f.doc, 'flag') THEN it.k1 ELSE m.out_k1 END AS out_k1,
    count(*) AS cnt,
    round(sum(it.val)::numeric, 4) AS sval
FROM facts f
JOIN ents e ON e.id = f.entity_id
CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, k2 text, tag text, val float8)
LEFT JOIN maps m ON NOT jsonb_exists(f.doc, 'flag')
    AND m.kind = e.kind AND m.k1 = it.k1 AND m.k2 = it.k2
    AND COALESCE(m.flags, '{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
WHERE f.deleted_at IS NULL
  AND (jsonb_exists(f.doc, 'flag') OR m.out_k1 IS NOT NULL)
GROUP BY 1
ORDER BY 1;

DO $$
DECLARE
    diffs bigint;
BEGIN
    SELECT count(*) INTO diffs FROM (
        (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
        UNION ALL
        (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
    ) d;
    IF diffs <> 0 THEN
        RAISE EXCEPTION 'PARITY MISMATCH: % differing rows', diffs;
    END IF;
END $$;
COMMIT;

SELECT 'ok';

DROP TABLE facts, maps, ents;
DROP EXTENSION pg_sift;
