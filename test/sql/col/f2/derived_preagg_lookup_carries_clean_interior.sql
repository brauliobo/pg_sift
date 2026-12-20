-- Regression test: list_lookup preagg refresh carries clean interior granules
-- zero-copy instead of stretching the rewrite span across the entire payload.
-- Covers both serial (max_parallel_maintenance_workers = 0) and parallel-worker
-- refresh paths.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET client_min_messages = warning;

CREATE TABLE lci_ents(id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE lci_maps(
    id int PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text
);
CREATE UNIQUE INDEX lci_maps_key_idx ON lci_maps(kind, k1, k2);
CREATE TABLE lci_facts(
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    doc jsonb NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);

-- 16 entities x 8,192 rows = 131,072 rows = 16 granules in one L2 part after merge.
-- Only entity 1 (granule 0) and entity 16 (granule 15) reference k_shared;
-- entities 2..15 (granules 1..14, 114,688 rows) use disjoint keys k2..k15.
INSERT INTO lci_ents SELECT g, 'a' FROM generate_series(1, 16) g;
INSERT INTO lci_maps SELECT g, 'a', 'k' || g, 'u', 'x' || g, 'y' FROM generate_series(1, 16) g;
INSERT INTO lci_maps VALUES (100, 'a', 'k_shared', 'u', 'x_shared_init', 'y');

-- size: needs 16 full 8,192-row granules so 14 clean interior granules lie between stale granules 0 and 15
INSERT INTO lci_facts
SELECT g + 1,
       1 + g / 8192,
       date '2024-01-01' + (g % 30),
       jsonb_build_object(
           'items',
           jsonb_build_array(
               jsonb_build_object(
                   'k1', CASE WHEN (1 + g / 8192) IN (1, 16) AND (g % 8192) = 0
                              THEN 'k_shared'
                              ELSE 'k' || (1 + g / 8192) END,
                   'k2', 'u',
                   'tag', 'p',
                   'val', (g % 9)::float8
               )
           )
       ),
       NULL
FROM generate_series(0, 131071) g; -- size: 16 full 8,192-row granules so 14 clean interior granules lie between stale granules 0 and 15

VACUUM (FREEZE, ANALYZE) lci_facts, lci_ents, lci_maps;

CREATE INDEX lci_ej ON lci_ents USING sift_col(id, kind) WITH (track_changes = 'id');
CREATE INDEX lci_mj ON lci_maps USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX lci_fc ON lci_facts USING sift_col(id, entity_id, ts, doc, deleted_at)
    WITH (key_order = 'entity_id, ts',
          paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
          preagg = 'basic');
SELECT sift.merge('lci_fc', true) \g /dev/null

CREATE INDEX lci_pa ON lci_facts USING sift_preagg(entity_id, ts)
    WITH (base = lci_fc, unnest = 'doc.items', dims = 'out_k1, out_k2',
          measures = 'avg(val), count(val), per_fact', element_enum = 'tag',
          list_lookup = 'entity_id -> lci_ents(id, kind) | lci_maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 is not null bypass doc.fixed',
          granularity = 'granule')
    WHERE deleted_at IS NULL;

CREATE TEMP TABLE lci_baseline AS
SELECT sum(bytes)::bigint AS full_payload_bytes
FROM sift.parts('lci_pa');

CREATE FUNCTION pg_temp.lci_check(label text) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    full_bytes   bigint;
    written      bigint;
    decoded_gran bigint;
    bad_parity   bigint;
BEGIN
    SELECT full_payload_bytes INTO full_bytes FROM lci_baseline;
    SELECT coalesce(sum(total) FILTER (WHERE resource_id = 'payload.bytes.written'), 0)::bigint,
           coalesce(sum(total) FILTER (WHERE resource_id = 'granules.decoded'), 0)::bigint
      INTO written, decoded_gran
      FROM sift.resource_usage()
     WHERE source = 'last' AND scope = 'aggregate';

    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    CREATE TEMP TABLE lci_ref_out ON COMMIT DROP AS
    SELECT f.entity_id, f.ts,
           CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE m.out_k1 END AS out_k1,
           CASE WHEN f.doc ? 'fixed' THEN it.k2 ELSE m.out_k2 END AS out_k2,
           count(it.val) AS n
    FROM lci_facts f
    JOIN lci_ents e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, k2 text, tag text, val float8)
    LEFT JOIN lci_maps m ON NOT (f.doc ? 'fixed')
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
    CREATE TEMP TABLE lci_sift_out ON COMMIT DROP AS
    SELECT f.entity_id, f.ts,
           CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE m.out_k1 END AS out_k1,
           CASE WHEN f.doc ? 'fixed' THEN it.k2 ELSE m.out_k2 END AS out_k2,
           count(it.val) AS n
    FROM lci_facts f
    JOIN lci_ents e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, k2 text, tag text, val float8)
    LEFT JOIN lci_maps m ON NOT (f.doc ? 'fixed')
                        AND m.kind = e.kind AND m.k1 = it.k1 AND m.k2 = it.k2 AND m.out_k1 IS NOT NULL
    WHERE f.deleted_at IS NULL
      AND (CASE WHEN f.doc ? 'fixed' THEN it.k1 ELSE m.out_k1 END) IS NOT NULL
    GROUP BY 1, 2, 3, 4;

    SELECT count(*) INTO bad_parity FROM (
        (SELECT * FROM lci_ref_out EXCEPT ALL SELECT * FROM lci_sift_out)
        UNION ALL
        (SELECT * FROM lci_sift_out EXCEPT ALL SELECT * FROM lci_ref_out)
    ) d;

    IF bad_parity <> 0 THEN
        RAISE EXCEPTION '%: parity mismatch: % differing rows', label, bad_parity;
    END IF;
    IF decoded_gran > 2 THEN
        RAISE EXCEPTION '%: decoded too many granules: % (expected <= 2)', label, decoded_gran;
    END IF;
    IF written > (full_bytes / 2) THEN
        RAISE EXCEPTION '%: payload.bytes.written=% exceeds 50%% of full_payload_bytes=%',
            label, written, full_bytes;
    END IF;
    RETURN 'ok';
END $$;

-- 1. Serial refresh: remap k_shared (only granules 0 and 15 are stale).
SET max_parallel_maintenance_workers = 0;
UPDATE lci_maps SET out_k1 = 'x_shared_a' WHERE id = 100;
SELECT sift.stats_reset() \g /dev/null
SELECT status FROM sift.maintain('lci_pa');
SELECT 'serial_carry', pg_temp.lci_check('serial_carry');

-- 2. Parallel-worker refresh: requires lookup header and WHERE serialized to workers.
SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
UPDATE lci_maps SET out_k1 = 'x_shared_b' WHERE id = 100;
SELECT sift.stats_reset() \g /dev/null
SELECT status FROM sift.maintain('lci_pa');
SELECT 'parallel_carry', pg_temp.lci_check('parallel_carry');

DROP TABLE lci_facts, lci_maps, lci_ents;
DROP EXTENSION pg_sift;
