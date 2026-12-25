-- Folding a col_delta group update into a base granule whose shredded JSONB
-- array group initially has 0 total elements must allocate the NULL element
-- leaf arrays (isnull, tag, int, float8, text) instead of skipping resize.
CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;

CREATE TABLE t_fold_empty (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    dt date NOT NULL,
    doc1 jsonb,
    doc2 jsonb
);

-- Base granule has 0 total elements in both shredded array groups.
INSERT INTO t_fold_empty
SELECT g, (g % 10) + 1, DATE '2025-01-01',
       CASE WHEN g % 5 = 0 THEN NULL ELSE '[]'::jsonb END,
       '{"items":[]}'::jsonb
FROM generate_series(1, 200) g;

VACUUM FREEZE t_fold_empty;

CREATE INDEX t_fold_empty_col ON t_fold_empty
    USING sift_col (id, k1, dt, doc1, doc2)
    WITH (key_order = 'k1, dt',
          paths = 'doc1[]{t text, n int, v float8, p astext}, doc2.items[]{k1 text, n int, val float8}');

-- Populate int, float8, text, astext, JSON null, type-mismatch tags, and
-- omitted keys via col_delta, plus deletes so compaction folds into base.
UPDATE t_fold_empty
SET doc1 = CASE
        WHEN id <= 10 THEN jsonb_build_array(
            jsonb_build_object('t', 'hello_' || id, 'n', id * 10, 'v', id * 1.5, 'p', id::text),
            jsonb_build_object('t', 'world_' || id, 'n', -id, 'v', 0.25, 'p', 'str')
        )
        WHEN id <= 20 THEN '[{"t": null, "n": null, "v": null, "p": null}, {"t": true, "n": "bad", "v": false, "p": 42}]'::jsonb
        ELSE '[{"t": "only_t"}]'::jsonb
    END,
    doc2 = jsonb_build_object('items', jsonb_build_array(
        jsonb_build_object('k1', 'k' || id, 'n', id, 'val', id * 2.5)
    ))
WHERE id <= 30;
DELETE FROM t_fold_empty WHERE id BETWEEN 31 AND 60;

-- Fold col_delta into base part.
SELECT status FROM sift.maintain('t_fold_empty_col');
VACUUM t_fold_empty;
SELECT status FROM sift.maintain('t_fold_empty_col');

-- Integrity check + bidirectional parity check across all leaf kinds and tags.
DO $$
DECLARE
    nprob bigint;
    diff_cnt bigint;
BEGIN
    SELECT count(*) INTO nprob FROM sift.check('t_fold_empty_col', true);
    IF nprob <> 0 THEN
        RAISE EXCEPTION 'sift.check reported % problems after first fold', nprob;
    END IF;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    CREATE TEMP TABLE _on1 ON COMMIT DROP AS
        SELECT id, doc1, doc2 FROM t_fold_empty ORDER BY id;
    CREATE TEMP TABLE _on1_elem ON COMMIT DROP AS
        SELECT t.id, e->>'t' AS t, e->>'n' AS n, e->>'v' AS v, e->>'p' AS p,
               jsonb_typeof(e->'t') AS tt, jsonb_typeof(e->'n') AS nt, jsonb_typeof(e->'v') AS vt
        FROM t_fold_empty t, LATERAL jsonb_array_elements(t.doc1) e
        ORDER BY t.id, e::text;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE _off1 ON COMMIT DROP AS
        SELECT id, doc1, doc2 FROM t_fold_empty ORDER BY id;
    CREATE TEMP TABLE _off1_elem ON COMMIT DROP AS
        SELECT t.id, e->>'t' AS t, e->>'n' AS n, e->>'v' AS v, e->>'p' AS p,
               jsonb_typeof(e->'t') AS tt, jsonb_typeof(e->'n') AS nt, jsonb_typeof(e->'v') AS vt
        FROM t_fold_empty t, LATERAL jsonb_array_elements(t.doc1) e
        ORDER BY t.id, e::text;
    RESET sift.enable_agg;
    RESET sift.enable_col_scan;

    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _on1 EXCEPT ALL TABLE _off1)
        UNION ALL
        (TABLE _off1 EXCEPT ALL TABLE _on1)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'row parity mismatch after first fold: %', diff_cnt;
    END IF;

    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _on1_elem EXCEPT ALL TABLE _off1_elem)
        UNION ALL
        (TABLE _off1_elem EXCEPT ALL TABLE _on1_elem)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'elem parity mismatch after first fold: %', diff_cnt;
    END IF;
END $$;

-- Second cycle: shrink populated rows back to empty, populate new rows, fold again.
UPDATE t_fold_empty SET doc1 = '[]'::jsonb, doc2 = '{"items":[]}'::jsonb WHERE id <= 30;
UPDATE t_fold_empty
SET doc1 = '[{"t":"round2","n":77,"v":3.25,"p":"99"}]'::jsonb,
    doc2 = '{"items":[{"k1":"r2","n":88,"val":4.5}]}'::jsonb
WHERE id BETWEEN 61 AND 80;
DELETE FROM t_fold_empty WHERE id BETWEEN 81 AND 110;

SELECT status FROM sift.maintain('t_fold_empty_col');
VACUUM t_fold_empty;
SELECT status FROM sift.maintain('t_fold_empty_col');

SELECT count(*) AS check_problems FROM sift.check('t_fold_empty_col', true);

SET sift.enable_agg = on;
SET sift.enable_col_scan = on;
SELECT count(*) AS n_rows,
       count(*) FILTER (WHERE jsonb_array_length(doc1) > 0) AS n_nonempty_doc1,
       count(*) FILTER (WHERE jsonb_array_length(doc2->'items') > 0) AS n_nonempty_doc2
FROM t_fold_empty;

SELECT count(*) AS elem_rows, sum((e->>'n')::int) AS sum_n, sum((e->>'v')::float8) AS sum_v
FROM t_fold_empty t, LATERAL jsonb_array_elements(t.doc1) e;

DROP TABLE t_fold_empty CASCADE;
DROP EXTENSION pg_sift CASCADE;
