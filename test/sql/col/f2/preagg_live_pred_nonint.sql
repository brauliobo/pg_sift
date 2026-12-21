-- Partial sift_preagg live overlay with non-INT (text, float8) predicates.
-- Deleting 1 row per granule must keep all 4 stored preagg granules answered
-- via the live delta overlay instead of falling back to unsupported_predicate.
SET client_min_messages = warning;
DROP SCHEMA IF EXISTS t_pa_pred_nonint CASCADE;
CREATE SCHEMA t_pa_pred_nonint;
SET search_path TO t_pa_pred_nonint, public;

CREATE TABLE items (
    id bigserial PRIMARY KEY,
    grp int NOT NULL,
    tag text NOT NULL,
    wt float8 NOT NULL,
    dim text NOT NULL,
    amt int NOT NULL
);

INSERT INTO items (grp, tag, wt, dim, amt)
SELECT (g % 50) + 1,
       CASE WHEN g % 10 = 0 THEN 'b' ELSE 'a' END,
       CASE WHEN g % 10 = 0 THEN 0.5 ELSE 1.5 END,
       'd' || ((g % 8) + 1),
       (g % 100) + 1
FROM generate_series(1, 32768) g;

CREATE INDEX idx_items_col ON items USING sift_col (grp, tag, wt, dim, amt);
CREATE INDEX idx_items_pa_txt ON items USING sift_preagg (grp, dim, amt)
  WHERE tag = 'a';
CREATE INDEX idx_items_pa_f8 ON items USING sift_preagg (grp, dim, amt)
  WHERE wt = 1.5;
ANALYZE items;

-- Helper: check parity and preagg work counters for a given WHERE clause.
CREATE FUNCTION check_pa(label text, where_sql text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    q text := format('SELECT grp, count(*) AS cnt, sum(amt) AS tot FROM items WHERE %s GROUP BY grp', where_sql);
    diff_cnt int;
    plan_txt text := '';
    rec record;
    scanned_g int;
    preagg_g int;
    fb text;
BEGIN
    EXECUTE 'CREATE TEMP TABLE _pa_sift ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _pa_ref ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _pa_sift EXCEPT ALL SELECT * FROM _pa_ref)
        UNION ALL
        (SELECT * FROM _pa_ref EXCEPT ALL SELECT * FROM _pa_sift)
    ) d;
    DROP TABLE _pa_sift;
    DROP TABLE _pa_ref;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION '%: parity diff %', label, diff_cnt;
    END IF;

    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || q LOOP
        plan_txt := plan_txt || rec."QUERY PLAN" || E'\n';
    END LOOP;
    IF plan_txt !~ 'Custom Scan \(Sift Aggregate\)' THEN
        RAISE EXCEPTION '%: expected Sift Aggregate node:%', label, E'\n' || plan_txt;
    END IF;
    scanned_g := COALESCE((regexp_match(plan_txt, 'Granules: ([0-9]+) scanned'))[1]::int, -1);
    preagg_g := COALESCE((regexp_match(plan_txt, '([0-9]+) answered from stored aggregates'))[1]::int, 0);
    fb := COALESCE((regexp_match(plan_txt, 'fallback reason: ([a-z0-9_]+)'))[1], 'none');
    IF preagg_g <> 4 OR scanned_g <> 0 OR fb <> 'none' THEN
        RAISE EXCEPTION '%: preagg=% scanned=% fallback=%', label, preagg_g, scanned_g, fb;
    END IF;
    RETURN format('%s: ok (preagg=%s scanned=%s fallback=%s)', label, preagg_g, scanned_g, fb);
END $$;

BEGIN;
SELECT check_pa('txt_before', $$tag = 'a'$$);
SELECT check_pa('f8_before', $$wt = 1.5$$);
COMMIT;

DELETE FROM items WHERE id IN (1, 8193, 16385, 24577);

BEGIN;
SELECT check_pa('txt_after', $$tag = 'a'$$);
SELECT check_pa('f8_after', $$wt = 1.5$$);
COMMIT;

DROP SCHEMA t_pa_pred_nonint CASCADE;
