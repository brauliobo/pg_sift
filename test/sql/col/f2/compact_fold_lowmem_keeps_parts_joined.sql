\set ON_ERROR_STOP on
\pset pager off

-- RED test: Under tight maintenance_work_mem (1MB), compacting a sift_col
-- index with multiple L2 parts + col_delta (s->folding == true && src_ngens > 1)
-- skips BOTH the incremental join_slots path in src/col/f2/compact/compact.c:136
-- (`if (!keep_single && !s->folding && ...)`) AND the deferred single-part join
-- in src/col/f2/compact/compact.c:640 (`if (sink.folding && sink.src_ngens == 1)`).
-- This shatters 3 L2 parts into dozens/hundreds of tiny ~1k-row L2 parts, and
-- because plan_join() schedules them with action=SIFT_COMPACT_JOIN_ONLY while
-- join_parts() rejects incompatible per-part dicts/codecs and write_outputs()
-- returns `*nout = 0; return true;` (compact.c:581), subsequent
-- sift.maintain() calls (even at 64MB maintenance_work_mem) write 0 bytes,
-- return status='done', and leave maint_due='merge' and the shattered L2 parts
-- permanently stuck.
-- Expected: after churn + maintain (and at 64MB), l2_parts stays compact (<= 8),
-- maint_due is NULL, and bidirectional EXCEPT ALL parity holds.
-- Fails today (l2_parts explodes > 50 and maint_due stays 'merge' even at 64MB).

BEGIN;
DROP TABLE IF EXISTS facts_shat CASCADE;

CREATE TABLE facts_shat (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    src_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    region text,
    m jsonb,
    doc jsonb
);

INSERT INTO facts_shat (id, entity_id, src_id, ts, region, m, doc)
SELECT g,
       ((g - 1) % 200) + 1,
       ((g - 1) % 6) + 1,
       DATE '2024-01-01' + ((g - 1) % 700),
       CASE WHEN g % 4 = 0 THEN 'US' WHEN g % 4 = 1 THEN 'BR' WHEN g % 4 = 2 THEN 'DE' ELSE 'FR' END,
       jsonb_build_object('overall', (g % 10) + 1.0, 'clean', ((g * 3) % 10) + 1.0),
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'k1_' || (g % 20), 'k2', 'k2_' || (g % 5), 'tag', 'p', 'val', (g % 10) + 1.0),
               jsonb_build_object('k1', 'k1_' || ((g + 3) % 20), 'k2', 'k2_' || ((g + 1) % 5), 'tag', 'q', 'val', ((g + 2) % 10) + 1.0)
           )
       )
FROM generate_series(1, 50000) g;

SET LOCAL maintenance_work_mem = '1MB';
SET LOCAL max_parallel_maintenance_workers = 0;

CREATE INDEX facts_shat_col ON facts_shat USING sift_col (id, entity_id, src_id, ts, deleted_at, region, m, doc)
    WITH (
        key_order = 'entity_id, ts',
        paths = 'm.* float8, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
        preagg = 'basic'
    );
COMMIT;

-- Mixed churn creating col_delta + deletes + new inserts across multiple parts
INSERT INTO facts_shat (id, entity_id, src_id, ts, region, m, doc)
SELECT 100000 + g, ((g - 1) % 200) + 1, 1, DATE '2025-12-01' + (g % 28), 'US',
       '{"overall": 9.0, "clean": 8.0}'::jsonb,
       '{"items": [{"k1": "k1_0", "k2": "k2_0", "tag": "p", "val": 9.0}]}'::jsonb
FROM generate_series(1, 4000) g;
UPDATE facts_shat SET m = jsonb_set(m, '{overall}', '5.5'::jsonb) WHERE id % 40 = 0;
DELETE FROM facts_shat WHERE id % 50 = 0;

-- Run maintain under tight maintenance_work_mem = 1MB
SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = 0;
SELECT busy, dead_rows, promoted, merged, blocks_after < blocks_before AS shrank, status FROM sift.maintain('facts_shat_col');

-- Raise maintenance_work_mem back to 64MB and run maintain twice to try to clear maint_due
SET maintenance_work_mem = '64MB';
VACUUM facts_shat;
SELECT busy, dead_rows, promoted, merged, blocks_after <= blocks_before AS shrank_or_same, status FROM sift.maintain('facts_shat_col');
SELECT busy, dead_rows, promoted, merged, blocks_after <= blocks_before AS shrank_or_same, status FROM sift.maintain('facts_shat_col');

-- Verify bidirectional parity first
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT src_id, region, count(*)::bigint AS cnt, round(sum((m->>'overall')::float8)::numeric, 4) AS s
FROM facts_shat WHERE deleted_at IS NULL GROUP BY 1, 2;

SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT src_id, region, count(*)::bigint AS cnt, round(sum((m->>'overall')::float8)::numeric, 4) AS s
FROM facts_shat WHERE deleted_at IS NULL GROUP BY 1, 2;

DO $$
DECLARE d int;
BEGIN
    SELECT count(*) INTO d FROM ((TABLE res_on EXCEPT ALL TABLE res_off) UNION ALL (TABLE res_off EXCEPT ALL TABLE res_on)) x;
    IF d <> 0 THEN RAISE EXCEPTION 'parity mismatch: % rows', d; END IF;
END $$;
COMMIT;

-- Assert L2 parts did not shatter and maint_due is not stuck on 'merge'
DO $$
DECLARE
    st record;
BEGIN
    SELECT l1_parts, l2_parts, maint_due, size_bytes, data_bytes
    INTO st
    FROM sift.status('facts_shat_col');

    IF st.l2_parts > 8 OR st.maint_due IS NOT NULL THEN
        RAISE EXCEPTION 'multi-part col_delta fold shattered L2 and stuck maint_due: l1_parts=%, l2_parts=%, maint_due=%, size_bytes=%, data_bytes=%',
            st.l1_parts, st.l2_parts, st.maint_due, st.size_bytes, st.data_bytes;
    END IF;
END $$;

DROP TABLE facts_shat CASCADE;
