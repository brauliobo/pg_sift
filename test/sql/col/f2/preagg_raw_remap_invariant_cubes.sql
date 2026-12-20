-- Lookup-invariant cubes in a list_lookup preagg are carried over unchanged
-- from the source preagg during SEC_LOOKUP_RAW_CUBE remap instead of being
-- rebuilt from the raw cube.
--
-- Covers:
--   1. Shared (entity_id, ts) cell on a 1-to-1 rename (granularity='granule'):
--      must remap with granules.decoded = 0, rows.done = 0 and exact parity.
--   2. Same shared (entity_id, ts) rename on granularity='part':
--      must also emit SEC_LOOKUP_RAW_CUBE and remap with 0 decoded rows.
--   3. Many-to-one mapping change under per_fact: exact parity vs sift-off.
--   4. Lookup change flipping WHERE out_k1 IS NOT NULL membership: exact parity.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET client_min_messages = warning;

DROP TABLE IF EXISTS facts, ents, maps CASCADE;
CREATE TABLE ents(id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE maps(
    id int PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text
);
CREATE UNIQUE INDEX maps_key_idx ON maps(kind, k1, k2);
CREATE TABLE facts(
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    doc jsonb NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);

INSERT INTO ents SELECT g, 'a' FROM generate_series(1, 4) g;
INSERT INTO maps SELECT g, 'a', 'k' || g, 'u', 'x' || g, 'y' || g FROM generate_series(1, 4) g;

INSERT INTO facts
SELECT g + 1,
       1 + g / 8192,
       date '2024-01-01' + ((g / 2) % 10),
       jsonb_build_object(
           'items',
           jsonb_build_array(
               jsonb_build_object(
                   'k1', CASE WHEN g < 8192
                              THEN (CASE WHEN g % 2 = 0 THEN 'k1' ELSE 'k2' END)
                              ELSE 'k' || (1 + g / 8192) END,
                   'k2', 'u',
                   'tag', 'p',
                   'val', (g % 9)::float8
               )
           )
       ),
       NULL
FROM generate_series(0, 32767) g;

VACUUM (FREEZE, ANALYZE) facts, ents, maps;

CREATE INDEX ej ON ents USING sift_col(id, kind) WITH (track_changes = 'id');
CREATE INDEX mj ON maps USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX fc ON facts USING sift_col(id, entity_id, ts, doc, deleted_at)
    WITH (key_order = 'entity_id, ts',
          paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
          preagg = 'basic');

CREATE INDEX fl_gran ON facts USING sift_preagg(entity_id, ts)
    WITH (base = fc, unnest = 'doc.items', dims = 'out_k1, out_k2',
          measures = 'avg(val), count(val), per_fact', element_enum = 'tag',
          list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 is not null bypass doc.fixed',
          granularity = 'granule')
    WHERE deleted_at IS NULL;

CREATE INDEX fl_part ON facts USING sift_preagg(entity_id, ts)
    WITH (base = fc, unnest = 'doc.items', dims = 'out_k1, out_k2',
          measures = 'avg(val), count(val), per_fact', element_enum = 'tag',
          list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 is not null bypass doc.fixed',
          granularity = 'part')
    WHERE deleted_at IS NULL;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(label text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    bad_parity bigint;
BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    CREATE TEMP TABLE ref_out ON COMMIT DROP AS
    SELECT f.entity_id, f.ts,
           CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE m.out_k1 END AS out_k1,
           CASE WHEN f.doc ? 'fixed' THEN it.k2 ELSE m.out_k2 END AS out_k2,
           count(it.val) AS n
    FROM facts f
    JOIN ents e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, k2 text, tag text, val float8)
    LEFT JOIN maps m ON NOT (f.doc ? 'fixed')
                     AND m.kind = e.kind AND m.k1 = it.k1 AND m.k2 = it.k2 AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
      AND (CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE m.out_k1 END) IS NOT NULL
    GROUP BY 1, 2, 3, 4;

    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    PERFORM set_config('enable_nestloop', 'off', true);
    PERFORM set_config('enable_indexscan', 'off', true);
    PERFORM set_config('enable_bitmapscan', 'off', true);
    CREATE TEMP TABLE sift_out ON COMMIT DROP AS
    SELECT f.entity_id, f.ts,
           CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE m.out_k1 END AS out_k1,
           CASE WHEN f.doc ? 'fixed' THEN it.k2 ELSE m.out_k2 END AS out_k2,
           count(it.val) AS n
    FROM facts f
    JOIN ents e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, k2 text, tag text, val float8)
    LEFT JOIN maps m ON NOT (f.doc ? 'fixed')
                     AND m.kind = e.kind AND m.k1 = it.k1 AND m.k2 = it.k2 AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
      AND (CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE m.out_k1 END) IS NOT NULL
    GROUP BY 1, 2, 3, 4;

    SELECT count(*) INTO bad_parity FROM (
        (SELECT * FROM ref_out EXCEPT ALL SELECT * FROM sift_out)
        UNION ALL
        (SELECT * FROM sift_out EXCEPT ALL SELECT * FROM ref_out)
    ) d;
    DROP TABLE ref_out, sift_out;
    IF bad_parity <> 0 THEN
        RAISE EXCEPTION '%: parity mismatch: % differing rows', label, bad_parity;
    END IF;
END $$;

-- Case 1 & 2: 1-to-1 rename when k1 and k2 share (entity_id, ts)
UPDATE maps SET out_k1 = 'x1_renamed' WHERE id = 1;

SELECT sift.stats_reset();
SELECT status FROM sift.maintain('fl_gran');
SELECT coalesce(sum(total) FILTER (WHERE resource_id = 'granules.decoded'), 0)::bigint AS gran_decoded,
       coalesce(sum(total) FILTER (WHERE resource_id = 'rows.done'), 0)::bigint AS gran_rows
  FROM sift.resource_usage()
 WHERE source = 'last' AND scope = 'aggregate';
SELECT pg_temp.check_parity('gran_rename');

SELECT sift.stats_reset();
SELECT status FROM sift.maintain('fl_part');
SELECT coalesce(sum(total) FILTER (WHERE resource_id = 'granules.decoded'), 0)::bigint AS part_decoded,
       coalesce(sum(total) FILTER (WHERE resource_id = 'rows.done'), 0)::bigint AS part_rows
  FROM sift.resource_usage()
 WHERE source = 'last' AND scope = 'aggregate';
SELECT pg_temp.check_parity('part_rename');

-- Case 3: many-to-one mapping under per_fact
UPDATE maps SET out_k1 = 'x1_renamed', out_k2 = 'y1' WHERE id = 2;
SELECT status FROM sift.maintain('fl_gran');
SELECT status FROM sift.maintain('fl_part');
SELECT pg_temp.check_parity('many_to_one');

-- Case 4: lookup change flipping filter membership (non-NULL -> NULL -> non-NULL)
UPDATE maps SET out_k1 = NULL WHERE id = 1;
SELECT status FROM sift.maintain('fl_gran');
SELECT status FROM sift.maintain('fl_part');
SELECT pg_temp.check_parity('filter_to_null');

UPDATE maps SET out_k1 = 'x1_restored' WHERE id = 1;
SELECT status FROM sift.maintain('fl_gran');
SELECT status FROM sift.maintain('fl_part');
SELECT pg_temp.check_parity('filter_from_null');

DROP TABLE facts, ents, maps CASCADE;
DROP EXTENSION pg_sift;
