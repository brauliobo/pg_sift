-- Verify that granularity = 'part' list_lookup preaggs carry clean granules
-- zero-copy across base compaction (both full-part carry and sliced sub-range
-- carry after a single-granule update), with full sift.check and query parity.
\set ON_ERROR_STOP on
\pset pager off
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE SCHEMA list_lookup_part_carry;
SET search_path = list_lookup_part_carry, public;

CREATE TABLE ents (id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE dims (
    id int PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    c1 text,
    c2 text
);
CREATE UNIQUE INDEX dims_key_idx ON dims (kind, k1, k2);

CREATE TABLE facts (
    id int PRIMARY KEY,
    ent_id int NOT NULL,
    ts date NOT NULL,
    doc jsonb NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);

INSERT INTO ents SELECT g, 'a' FROM generate_series(1, 16) g;
INSERT INTO dims SELECT g, 'a', 'k' || g, 'u', 'x' || g, 'y' FROM generate_series(1, 16) g;

-- Batch 1: 8 granules (65,536 rows), ent_id 1..8
INSERT INTO facts
SELECT g,
       1 + (g - 1) / 8192,
       date '2024-01-01' + (g % 60),
       jsonb_build_object(
           'items',
           jsonb_build_array(
               jsonb_build_object('k1', 'k' || (1 + (g - 1) / 8192), 'k2', 'u', 'tag', 'p', 'val', (g % 10)::float8)
           )
       ),
       NULL
FROM generate_series(1, 65536) g; -- 8 granules (8192 rows each) for multi-part list-lookup carry

VACUUM (FREEZE, ANALYZE) facts, ents, dims;

CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = 'id');
CREATE INDEX dims_col ON dims USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, ts, doc, deleted_at)
    WITH (key_order = 'ent_id, ts',
          paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
          preagg = 'off');
SELECT sift.merge('col_idx', true) \g /dev/null

CREATE INDEX preagg_a ON facts USING sift_preagg (ent_id, ts)
    WITH (base = col_idx, unnest = 'doc.items', dims = 'c1, c2',
          measures = 'avg(val), count(val), per_fact', element_enum = 'tag',
          list_lookup = 'ent_id -> ents(id, kind) | dims(kind, k1=k1, k2=k2) -> (c1, c2) where c1 is not null bypass doc.fixed',
          granularity = 'part', refresh = 'manual')
    WHERE deleted_at IS NULL;

-- Batch 2: 2 disjoint granules (16,384 rows, ent_id 9..10)
INSERT INTO facts
SELECT 100000 + g,
       9 + (g - 1) / 8192,
       date '2024-01-01' + (g % 60),
       jsonb_build_object(
           'items',
           jsonb_build_array(
               jsonb_build_object('k1', 'k' || (9 + (g - 1) / 8192), 'k2', 'u', 'tag', 'p', 'val', (g % 10)::float8)
           )
       ),
       NULL
FROM generate_series(1, 16384) g;

VACUUM (FREEZE) facts;
SELECT sift.promote('col_idx') \g /dev/null
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('preagg_a') \g /dev/null

-- Case 1: 100% clean base compaction (zero deletes, zero lookup changes).
CREATE TEMP TABLE base_parts AS
SELECT part_gen, bytes, granules FROM sift.parts('preagg_a');

SELECT sift.merge('col_idx', true) \g /dev/null

DO $$
DECLARE
    rows_copied     bigint;
    rows_carried    bigint;
    decoded_gran    bigint;
    preserved_gens  int;
    new_part_bytes  bigint;
    check_errs      bigint;
    bad_parity      bigint;
BEGIN
    PERFORM sift.maintain('preagg_a');

    SELECT coalesce(sum(total) FILTER (WHERE resource_id = 'rows.copied'), 0)::bigint,
           coalesce(sum(total) FILTER (WHERE resource_id = 'rows.carried'), 0)::bigint,
           coalesce(sum(total) FILTER (WHERE resource_id = 'granules.decoded'), 0)::bigint
      INTO rows_copied, rows_carried, decoded_gran
      FROM sift.resource_usage()
     WHERE source = 'last' AND scope = 'aggregate';

    SELECT count(*)::int INTO preserved_gens
      FROM sift.parts('preagg_a') p
      JOIN base_parts b ON b.part_gen = p.part_gen;

    SELECT coalesce(sum(p.bytes), 0)::bigint INTO new_part_bytes
      FROM sift.parts('preagg_a') p
     WHERE NOT EXISTS (SELECT 1 FROM base_parts b WHERE b.part_gen = p.part_gen);

    SELECT count(*) INTO check_errs FROM sift.check('preagg_a', true);
    IF check_errs <> 0 THEN
        RAISE EXCEPTION 'case1: sift.check(preagg_a, true) returned % problems', check_errs;
    END IF;

    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    CREATE TEMP TABLE ref_out ON COMMIT DROP AS
    SELECT f.ent_id, f.ts,
           CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE d.c1 END AS c1,
           CASE WHEN f.doc ? 'fixed' THEN it.k2 ELSE d.c2 END AS c2,
           count(it.val) AS n
    FROM facts f
    JOIN ents e ON e.id = f.ent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, k2 text, tag text, val float8)
    LEFT JOIN dims d ON NOT (f.doc ? 'fixed')
                    AND d.kind = e.kind AND d.k1 = it.k1 AND d.k2 = it.k2 AND d.c1 IS NOT NULL
    WHERE f.deleted_at IS NULL
      AND (CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE d.c1 END) IS NOT NULL
    GROUP BY 1, 2, 3, 4;

    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    PERFORM set_config('enable_nestloop', 'off', true);
    PERFORM set_config('enable_indexscan', 'off', true);
    PERFORM set_config('enable_bitmapscan', 'off', true);
    CREATE TEMP TABLE sift_out ON COMMIT DROP AS
    SELECT f.ent_id, f.ts,
           CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE d.c1 END AS c1,
           CASE WHEN f.doc ? 'fixed' THEN it.k2 ELSE d.c2 END AS c2,
           count(it.val) AS n
    FROM facts f
    JOIN ents e ON e.id = f.ent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, k2 text, tag text, val float8)
    LEFT JOIN dims d ON NOT (f.doc ? 'fixed')
                    AND d.kind = e.kind AND d.k1 = it.k1 AND d.k2 = it.k2 AND d.c1 IS NOT NULL
    WHERE f.deleted_at IS NULL
      AND (CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE d.c1 END) IS NOT NULL
    GROUP BY 1, 2, 3, 4;

    SELECT count(*) INTO bad_parity FROM (
        (SELECT * FROM ref_out EXCEPT ALL SELECT * FROM sift_out)
        UNION ALL
        (SELECT * FROM sift_out EXCEPT ALL SELECT * FROM ref_out)
    ) diff;
    IF bad_parity <> 0 THEN
        RAISE EXCEPTION 'case1: parity mismatch: % rows', bad_parity;
    END IF;

    IF rows_copied <> 0 OR rows_carried < 81920 OR decoded_gran <> 0 OR preserved_gens < 2 OR new_part_bytes <> 0 THEN
        RAISE EXCEPTION 'case1: expected zero-copy carry: rows_copied=%, rows_carried=%, decoded_gran=%, preserved_gens=%, new_part_bytes=%',
            rows_copied, rows_carried, decoded_gran, preserved_gens, new_part_bytes;
    END IF;
END $$;

-- Case 2: 1 dirty granule (ent_id = 1) + 1 new batch (ent_id = 11), then base compaction.
-- Granules 1..7 of the original 8-granule payload must be carried zero-copy as a payload slice.
DROP TABLE base_parts;
CREATE TEMP TABLE base_parts AS
SELECT part_gen, bytes, granules FROM sift.parts('preagg_a');

UPDATE facts SET doc = jsonb_set(doc, '{items,0,val}', '99'::jsonb) WHERE id = 1;
INSERT INTO facts
SELECT 200000 + g,
       11,
       date '2024-01-01' + (g % 60),
       jsonb_build_object(
           'items',
           jsonb_build_array(
               jsonb_build_object('k1', 'k11', 'k2', 'u', 'tag', 'p', 'val', (g % 10)::float8)
           )
       ),
       NULL
FROM generate_series(1, 8192) g;

VACUUM (FREEZE) facts;
SELECT sift.promote('col_idx') \g /dev/null
SELECT sift.merge('col_idx', true) \g /dev/null

DO $$
DECLARE
    rows_copied     bigint;
    rows_carried    bigint;
    preserved_gens  int;
    check_errs      bigint;
    bad_parity      bigint;
BEGIN
    PERFORM sift.maintain('preagg_a');

    SELECT coalesce(sum(total) FILTER (WHERE resource_id = 'rows.copied'), 0)::bigint,
           coalesce(sum(total) FILTER (WHERE resource_id = 'rows.carried'), 0)::bigint
      INTO rows_copied, rows_carried
      FROM sift.resource_usage()
     WHERE source = 'last' AND scope = 'aggregate';

    SELECT count(*)::int INTO preserved_gens
      FROM sift.parts('preagg_a') p
      JOIN base_parts b ON b.part_gen = p.part_gen;

    SELECT count(*) INTO check_errs FROM sift.check('preagg_a', true);
    IF check_errs <> 0 THEN
        RAISE EXCEPTION 'case2: sift.check(preagg_a, true) returned % problems', check_errs;
    END IF;

    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    CREATE TEMP TABLE ref_out ON COMMIT DROP AS
    SELECT f.ent_id, f.ts,
           CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE d.c1 END AS c1,
           CASE WHEN f.doc ? 'fixed' THEN it.k2 ELSE d.c2 END AS c2,
           count(it.val) AS n,
           round(avg(it.val)::numeric, 6) AS avg_v
    FROM facts f
    JOIN ents e ON e.id = f.ent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, k2 text, tag text, val float8)
    LEFT JOIN dims d ON NOT (f.doc ? 'fixed')
                    AND d.kind = e.kind AND d.k1 = it.k1 AND d.k2 = it.k2 AND d.c1 IS NOT NULL
    WHERE f.deleted_at IS NULL
      AND (CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE d.c1 END) IS NOT NULL
    GROUP BY 1, 2, 3, 4;

    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    PERFORM set_config('enable_nestloop', 'off', true);
    PERFORM set_config('enable_indexscan', 'off', true);
    PERFORM set_config('enable_bitmapscan', 'off', true);
    CREATE TEMP TABLE sift_out ON COMMIT DROP AS
    SELECT f.ent_id, f.ts,
           CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE d.c1 END AS c1,
           CASE WHEN f.doc ? 'fixed' THEN it.k2 ELSE d.c2 END AS c2,
           count(it.val) AS n,
           round(avg(it.val)::numeric, 6) AS avg_v
    FROM facts f
    JOIN ents e ON e.id = f.ent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, k2 text, tag text, val float8)
    LEFT JOIN dims d ON NOT (f.doc ? 'fixed')
                    AND d.kind = e.kind AND d.k1 = it.k1 AND d.k2 = it.k2 AND d.c1 IS NOT NULL
    WHERE f.deleted_at IS NULL
      AND (CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE d.c1 END) IS NOT NULL
    GROUP BY 1, 2, 3, 4;

    SELECT count(*) INTO bad_parity FROM (
        (SELECT * FROM ref_out EXCEPT ALL SELECT * FROM sift_out)
        UNION ALL
        (SELECT * FROM sift_out EXCEPT ALL SELECT * FROM ref_out)
    ) diff;
    IF bad_parity <> 0 THEN
        RAISE EXCEPTION 'case2: parity mismatch: % rows', bad_parity;
    END IF;

    IF rows_copied <> 0 OR rows_carried < 73728 OR preserved_gens < 2 THEN
        RAISE EXCEPTION 'case2: expected sliced zero-copy carry: rows_copied=%, rows_carried=%, preserved_gens=%',
            rows_copied, rows_carried, preserved_gens;
    END IF;
END $$;

DROP SCHEMA list_lookup_part_carry CASCADE;
DROP EXTENSION pg_sift;
