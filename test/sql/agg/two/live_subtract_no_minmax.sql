-- Two-level preagg live subtraction must derive read masks from the query's
-- aggregates instead of hardcoding .minmax = ~0. Deleting each granule's
-- unique min row must keep all 8 granules on the stored cube when the query
-- computes only COUNT(*) and AVG(...).

CREATE SCHEMA pa_live_sub_nomm;
SET search_path TO pa_live_sub_nomm, public;

CREATE TABLE facts (
    id bigserial PRIMARY KEY,
    ent_id int NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO facts (ent_id, doc)
SELECT (g % 20) + 1,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('k1', 'a', 'val', g::float8),
           jsonb_build_object('k1', 'b', 'val', (g + 100000)::float8)
       ))
FROM generate_series(1, 32768) g;
VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX idx_facts_col ON facts USING sift_col (id, ent_id, doc)
  WITH (paths = 'doc.items[]{k1 text, val float8}', preagg = 'off');

CREATE INDEX idx_facts_pa ON facts USING sift_preagg (ent_id)
  WITH (unnest = 'doc.items', dims = 'k1', measures = 'avg(val), per_fact', granularity = 'granule', refresh = 'manual');
ANALYZE facts;

-- Delete 1 row per granule: each row holds the unique min val of its cell.
DELETE FROM facts WHERE id IN (SELECT g * 4096 + 1 FROM generate_series(0, 7) g);

-- Bidirectional parity check against heap reference (sift.enable_agg = off).
DO $$
DECLARE
    diff_cnt int;
BEGIN
    CREATE TEMP TABLE res_sift ON COMMIT DROP AS
    SELECT k1, count(*) AS cnt, round(avg(avg_val)::numeric, 6) AS mean_val
    FROM (
        SELECT f.id, r.k1, avg(r.val) AS avg_val
        FROM facts f, LATERAL jsonb_to_recordset(f.doc->'items') r(k1 text, val float8)
        GROUP BY f.id, r.k1
    ) s
    GROUP BY k1;

    PERFORM set_config('sift.enable_agg', 'off', true);

    CREATE TEMP TABLE res_ref ON COMMIT DROP AS
    SELECT k1, count(*) AS cnt, round(avg(avg_val)::numeric, 6) AS mean_val
    FROM (
        SELECT f.id, r.k1, avg(r.val) AS avg_val
        FROM facts f, LATERAL jsonb_to_recordset(f.doc->'items') r(k1 text, val float8)
        GROUP BY f.id, r.k1
    ) s
    GROUP BY k1;

    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_ref)
        UNION ALL
        (SELECT * FROM res_ref EXCEPT ALL SELECT * FROM res_sift)
    ) d;

    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'PARITY FAILURE: % mismatched rows', diff_cnt;
    END IF;
END $$;

-- All 8 granules must stay on the stored preagg cube with 0 intermediate groups.
DO $$
DECLARE
    plan_txt text := '';
    rec record;
    preagg_g int;
    inter_g  int;
BEGIN
    FOR rec IN
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS)
                 SELECT k1, count(*) AS cnt, avg(avg_val) AS mean_val
                 FROM (
                     SELECT f.id, r.k1, avg(r.val) AS avg_val
                     FROM facts f, LATERAL jsonb_to_recordset(f.doc->''items'') r(k1 text, val float8)
                     GROUP BY f.id, r.k1
                 ) s
                 GROUP BY k1'
    LOOP
        plan_txt := plan_txt || rec."QUERY PLAN" || E'\n';
    END LOOP;

    IF plan_txt !~ 'Custom Scan \(Sift Two-Level Aggregate\)' THEN
        RAISE EXCEPTION 'Expected Sift Two-Level Aggregate node, got:%', E'\n' || plan_txt;
    END IF;

    preagg_g := COALESCE((regexp_match(plan_txt, 'Pre-Aggregated Granules: ([0-9]+)'))[1]::int, 0);
    inter_g  := COALESCE((regexp_match(plan_txt, 'Intermediate Groups: ([0-9]+)'))[1]::int, -1);

    IF preagg_g <> 8 OR inter_g <> 0 THEN
        RAISE EXCEPTION 'Expected Pre-Aggregated Granules=8 and Intermediate Groups=0, got preagg=% inter=%',
            preagg_g, inter_g;
    END IF;
END $$;

DROP SCHEMA pa_live_sub_nomm CASCADE;
