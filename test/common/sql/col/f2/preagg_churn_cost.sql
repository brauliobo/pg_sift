\ir derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.agg_force = on;
SET maintenance_work_mem = '2MB';

CREATE FUNCTION pg_temp.churn_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    same boolean;
BEGIN
    EXECUTE 'CREATE TEMP TABLE actual ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    EXECUTE 'CREATE TEMP TABLE expected ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_agg = on;
    SELECT NOT EXISTS ((TABLE actual EXCEPT ALL TABLE expected) UNION ALL
                       (TABLE expected EXCEPT ALL TABLE actual)) INTO same;
    RETURN same;
END $$;

CREATE FUNCTION pg_temp.extrema_gate(n int, stage text, q text)
RETURNS TABLE (rows int, phase text, rows_rescanned int, stored_granules int, delta_granules int, parity bool)
LANGUAGE plpgsql AS $$
DECLARE
    line text;
BEGIN
    rows := n;
    phase := stage;
    rows_rescanned := 0;
    stored_granules := 0;
    delta_granules := 0;
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
        rows_rescanned := rows_rescanned + 64 * coalesce(substring(line from '(\d+) scanned')::int, 0);
        stored_granules := stored_granules + coalesce(substring(line from '(\d+) answered from stored aggregates')::int, 0);
        delta_granules := delta_granules + coalesce(substring(line from '(\d+) corrected for dead rows')::int, 0);
    END LOOP;
    parity := pg_temp.churn_parity(q);
    RETURN NEXT;
END $$;

SELECT $$SELECT dim, min(v) AS min_i, max(v) AS max_i, min(f) AS min_f, max(f) AS max_f, sum(v), count(*)
FROM events GROUP BY dim$$ AS extrema_query \gset
SELECT 256 AS n \gset
\ir preagg_churn_extrema.sql
SELECT 512 AS n \gset
\ir preagg_churn_extrema.sql

SELECT $$SELECT label, min(amount), max(amount), sum(amount), count(*) FROM events GROUP BY label$$ AS merge_query \gset
SELECT 4096 AS n, 5 AS keys \gset
\ir preagg_churn_merge.sql
SELECT 8192 AS n, 9 AS keys \gset
\ir preagg_churn_merge.sql

SET sift.test_limits = 'f2_granule_rows=64';
RESET sift.agg_force;
CREATE TABLE tenants (id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE category_map (id int PRIMARY KEY, kind text, raw_key text, category text);
CREATE INDEX tenants_journal ON tenants USING sift_col (id, kind) WITH (track_changes = 'id');
CREATE INDEX category_journal ON category_map USING sift_col (id, kind) WITH (track_changes = 'id');
CREATE INDEX category_key ON category_map (kind, raw_key);
INSERT INTO tenants VALUES (1, 'a'), (2, 'b');
INSERT INTO category_map VALUES (1, 'a', 'x', 'first'), (2, 'b', 'x', 'second');
SELECT $$tenant_id -> tenants(id, kind) | category_map(kind, raw_key=key) -> (category)
  where category IS NOT NULL bypass doc.mapped$$ AS lookup \gset
SELECT $$WITH mapped AS NOT MATERIALIZED (
  SELECT e.id, e.tenant_id, m.category, m.score
  FROM events e JOIN tenants t ON t.id = e.tenant_id
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(e.doc, 'mapped') THEN it.key ELSE cm.category END AS category, it.score
    FROM LATERAL (
      SELECT key, score FROM jsonb_to_recordset(e.doc->'items') r(key text, score float8) WHERE score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT category FROM category_map
      WHERE kind = t.kind AND raw_key = it.key AND category IS NOT NULL AND NOT jsonb_exists(e.doc, 'mapped')
      LIMIT 1
    ) cm ON true
  ) m ON true
  WHERE m.category IS NOT NULL
)
SELECT tenant_id, category, count(DISTINCT id) AS n, round(avg(score)::numeric, 6) AS score
FROM (SELECT id, tenant_id, category, avg(score) AS score FROM mapped GROUP BY 1, 2, 3) f
GROUP BY 1, 2$$ AS lookup_q \gset
SELECT 256 AS n \gset
\ir preagg_churn_lookup.sql
SELECT 512 AS n \gset
\ir preagg_churn_lookup.sql
DROP TABLE category_map, tenants;
