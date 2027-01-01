\set ECHO none
\pset format unaligned
\pset tuples_only on
\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';
CREATE TABLE members (id int PRIMARY KEY, region text NOT NULL);
CREATE TABLE teams (team int NOT NULL, member_id int NOT NULL, removed_at timestamp);
CREATE TABLE owners (owner_id int NOT NULL, member_id int NOT NULL, removed_at timestamp);
CREATE UNIQUE INDEX teams_live ON teams(team, member_id) WHERE removed_at IS NULL;
CREATE UNIQUE INDEX owners_live ON owners(owner_id, member_id) WHERE removed_at IS NULL;
CREATE TABLE labels (dim int NOT NULL, raw_key text NOT NULL, category text, sub text);
CREATE TABLE facts (id int PRIMARY KEY, member_id int NOT NULL, dt date NOT NULL, dim int NOT NULL,
    kind text, color text, area text, amount float8 NOT NULL, removed_at timestamp, metrics jsonb NOT NULL);
INSERT INTO members SELECT m, 'r' || m%4 FROM generate_series(1, 96) m;
-- Pair lists far longer than the summary's members: the plans below depend on what the member mask costs
INSERT INTO owners SELECT 1+(m-1)%78, m, NULL FROM generate_series(1, 234000) m;
-- The team pairs are as long, for the second summary
INSERT INTO teams SELECT 1+(m-1)%981, m, NULL FROM generate_series(1, 234000) m;
INSERT INTO owners SELECT 1,m,NULL FROM generate_series(1,96) m ON CONFLICT DO NOTHING;
INSERT INTO teams SELECT 1,m,NULL FROM generate_series(1,16) m ON CONFLICT DO NOTHING;
INSERT INTO labels SELECT d,'k'||k,'k'||k,'s'||(k%2) FROM generate_series(1,4) d,generate_series(0,7) k;
INSERT INTO facts
SELECT (m-1)*864+mo*24+d,m,(date '2022-01-01'+make_interval(months=>mo,days=>6+4*((d-1)%4)))::date,
    1+d%4,'a'||(d%4),'b'||(m%3),'c'||(m%7),d,NULL,
    jsonb_build_object('k0',d%10,'k1',(d+1)%10,'k2',(d+2)%10,'k3',(d+3)%10,
                       'k4',(d+4)%10,'k5',(d+5)%10,'k6',(d+6)%10,'k7',(d+7)%10)
FROM generate_series(1,96) m,generate_series(0,35) mo, generate_series(1,24) d
ORDER BY 1;
VACUUM (FREEZE, ANALYZE) members, teams, owners, labels, facts;
CREATE INDEX facts_col ON facts USING sift_col (id, member_id, dt, dim, kind, color, area, amount, removed_at, metrics)
    WITH (key_order='member_id, dt', paths='metrics.* float8', preagg=basic);
CREATE INDEX day_totals ON facts USING sift_preagg (member_id, dt, dim)
    WITH (base=facts_col, unnest='metrics.*', granularity=granule,
          measures='avg(value), count(distinct id), count(distinct member_id), buckets(value, 6.0, 8.0), per_fact')
    WHERE removed_at IS NULL;
CREATE INDEX owner_summary ON facts USING sift_scope (member_id, dt) WITH (
    base=facts_col, pairs='owners(member_id, owner_id) using owners_live',
    dims='dim, kind, color, area', measures='dim, amount, metrics.*: [6.0, 8.0]') WHERE removed_at IS NULL;
CREATE INDEX team_summary ON facts USING sift_scope (member_id, dt) WITH (
    base=facts_col, pairs='teams(member_id, team) using teams_live',
    dims='dim, kind, color, area', measures='dim, amount, metrics.*: [6.0, 8.0]') WHERE removed_at IS NULL;
ANALYZE members, teams, owners, labels, facts;

CREATE FUNCTION pg_temp.member_plan(lo text, hi text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
BEGIN
    EXECUTE format($q$EXPLAIN (SIFT, ANALYZE, TIMING OFF, FORMAT JSON)
WITH targets AS MATERIALIZED (
    SELECT * FROM members
    WHERE id IN (SELECT member_id FROM teams WHERE removed_at IS NULL AND team = 1)
      AND id IN (SELECT member_id FROM owners WHERE removed_at IS NULL AND owner_id = 1)
), selected AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dt, f.dim, f.metrics, 'current'::text AS period
    FROM facts f JOIN targets t ON t.id = f.member_id
    WHERE f.removed_at IS NULL AND f.dt >= DATE '2024-01-%1$s' AND f.dt < DATE '2024-%2$s'
    UNION ALL
    SELECT f.id, f.member_id, f.dt, f.dim, f.metrics, 'previous'::text AS period
    FROM facts f JOIN targets t ON t.id = f.member_id
    WHERE f.removed_at IS NULL AND f.dt >= DATE '2023-01-%1$s' AND f.dt < DATE '2023-%2$s'
)
SELECT f.period, date_trunc('month', f.dt::timestamp), coalesce(l.category, r.key), l.sub, avg((r.value #>> '{}')::float8),
    count(DISTINCT f.id), count(DISTINCT f.member_id),
    count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8),
    count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 <= 6)
FROM selected f CROSS JOIN LATERAL jsonb_each(f.metrics) r(key,value)
LEFT JOIN labels l ON l.dim=f.dim AND l.raw_key=r.key
GROUP BY 1,2,3,4
$q$,lo,hi) INTO p;
    RETURN p->0->'Plan';
END $$;

SELECT current_setting('server_version_num')::int >= 180000 AS pg18 \gset
\if :pg18
SELECT 'short', p->>'Custom Plan Provider'
FROM pg_temp.member_plan('07', '01-09') p;
SELECT 'mixed', p->>'Custom Plan Provider',
       (p #>> '{Sift,Granules,Answered From Stored Aggregates}')::int > 0
FROM pg_temp.member_plan('07', '04-07') p;
SELECT 'whole', p->>'Custom Plan Provider', p->>'Scope Source',
       p #>> '{Scope Summary Work,L1 Mask Scans}'
FROM pg_temp.member_plan('01', '02-01') p;
\endif

DROP TABLE facts, owners, teams, labels, members;
DROP EXTENSION pg_sift_test, pg_sift;
