-- Verify planner and executor select the matching calendar map preagg for both DATE and TIMESTAMP.
\set ON_ERROR_STOP on
SET client_min_messages = warning;

DROP SCHEMA IF EXISTS map_preagg_ts_cal CASCADE;
CREATE SCHEMA map_preagg_ts_cal;
SET search_path = map_preagg_ts_cal, public;

CREATE TABLE facts (
    id int PRIMARY KEY,
    ent_id int NOT NULL,
    dt date NOT NULL,
    ts timestamp NOT NULL,
    doc jsonb NOT NULL
);
INSERT INTO facts
SELECT g,
       (g % 20) + 1,
       DATE '2025-01-01' + (g % 90),
       TIMESTAMP '2025-01-01 00:00:00' + ((g % 90) || ' days')::interval,
       jsonb_build_object('m', jsonb_build_object('a' || ((g % 10) + 1), (g % 100)::int))
FROM generate_series(1, 12000) g;

CREATE INDEX idx_col ON facts USING sift_col (ent_id, dt, ts, doc)
  WITH (paths = 'doc.m.* int4');
ANALYZE facts;

CREATE INDEX pa_map_dt ON facts USING sift_preagg (ent_id, date_trunc('month', dt::timestamp))
  WITH (base = 'idx_col', unnest = 'doc.m.*', measures = 'sum(value), count(value)', granularity = 'granule');
SELECT * FROM sift.maintain('map_preagg_ts_cal.pa_map_dt') \g /dev/null

CREATE INDEX pa_map_ts ON facts USING sift_preagg (ent_id, date_trunc('month', ts))
  WITH (base = 'idx_col', unnest = 'doc.m.*', measures = 'sum(value), count(value)', granularity = 'granule');
SELECT * FROM sift.maintain('map_preagg_ts_cal.pa_map_ts') \g /dev/null

-- Bidirectional EXCEPT ALL parity for both DATE and TIMESTAMP queries against PG baseline
CREATE TEMP TABLE res_dt_sift AS
SELECT date_trunc('month', f.dt::timestamp) AS m, e.key, sum((e.value)::int) AS s
FROM map_preagg_ts_cal.facts f, LATERAL jsonb_each_text(f.doc->'m') e
WHERE f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-03-01'
GROUP BY 1, 2;

CREATE TEMP TABLE res_ts_sift AS
SELECT date_trunc('month', f.ts) AS m, e.key, sum((e.value)::int) AS s
FROM map_preagg_ts_cal.facts f, LATERAL jsonb_each_text(f.doc->'m') e
WHERE f.ts >= TIMESTAMP '2025-01-01' AND f.ts < TIMESTAMP '2025-03-01'
GROUP BY 1, 2;

SET sift.enable_agg = off;
CREATE TEMP TABLE res_dt_pg AS
SELECT date_trunc('month', f.dt::timestamp) AS m, e.key, sum((e.value)::int) AS s
FROM map_preagg_ts_cal.facts f, LATERAL jsonb_each_text(f.doc->'m') e
WHERE f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-03-01'
GROUP BY 1, 2;

CREATE TEMP TABLE res_ts_pg AS
SELECT date_trunc('month', f.ts) AS m, e.key, sum((e.value)::int) AS s
FROM map_preagg_ts_cal.facts f, LATERAL jsonb_each_text(f.doc->'m') e
WHERE f.ts >= TIMESTAMP '2025-01-01' AND f.ts < TIMESTAMP '2025-03-01'
GROUP BY 1, 2;
RESET sift.enable_agg;

SELECT
    (SELECT count(*) FROM (SELECT * FROM res_dt_sift EXCEPT ALL SELECT * FROM res_dt_pg) x) AS dt_extra,
    (SELECT count(*) FROM (SELECT * FROM res_dt_pg   EXCEPT ALL SELECT * FROM res_dt_sift) x) AS dt_missing,
    (SELECT count(*) FROM (SELECT * FROM res_ts_sift EXCEPT ALL SELECT * FROM res_ts_pg) x) AS ts_extra,
    (SELECT count(*) FROM (SELECT * FROM res_ts_pg   EXCEPT ALL SELECT * FROM res_ts_sift) x) AS ts_missing;

-- Planner and executor must select the matching preagg for BOTH DATE and TIMESTAMP
DO $$
DECLARE
    line text;
    plan_dt text := '';
    plan_ts text := '';
BEGIN
    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR line IN EXECUTE
            'EXPLAIN (ANALYZE, SIFT) SELECT date_trunc(''month'', f.dt::timestamp), e.key, sum((e.value)::int) FROM map_preagg_ts_cal.facts f, LATERAL jsonb_each_text(f.doc->''m'') e WHERE f.dt >= DATE ''2025-01-01'' AND f.dt < DATE ''2025-03-01'' GROUP BY 1, 2'
        LOOP
            plan_dt := plan_dt || line || E'\n';
        END LOOP;

        FOR line IN EXECUTE
            'EXPLAIN (ANALYZE, SIFT) SELECT date_trunc(''month'', f.ts), e.key, sum((e.value)::int) FROM map_preagg_ts_cal.facts f, LATERAL jsonb_each_text(f.doc->''m'') e WHERE f.ts >= TIMESTAMP ''2025-01-01'' AND f.ts < TIMESTAMP ''2025-03-01'' GROUP BY 1, 2'
        LOOP
            plan_ts := plan_ts || line || E'\n';
        END LOOP;

        IF plan_dt NOT LIKE '%planned source: pa_map_dt, actual source: pa_map_dt%' THEN
            RAISE EXCEPTION 'DATE query did not match planned==actual==pa_map_dt:% %', E'\n', plan_dt;
        END IF;
        IF plan_ts NOT LIKE '%planned source: pa_map_ts, actual source: pa_map_ts%' THEN
            RAISE EXCEPTION 'TIMESTAMP query did not match planned==actual==pa_map_ts:% %', E'\n', plan_ts;
        END IF;
        RAISE NOTICE 'ok: dt and ts match planned==actual';
    END IF;
END $$;

DROP SCHEMA map_preagg_ts_cal CASCADE;
