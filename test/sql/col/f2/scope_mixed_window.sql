-- Windows that start and end inside a month: stored whole months are added to edges read from rows.
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE smw_teams (team int NOT NULL, member_id int NOT NULL, removed_at timestamp);
CREATE UNIQUE INDEX smw_teams_live ON smw_teams (team, member_id) WHERE removed_at IS NULL;
CREATE TABLE smw_owners (owner_id int NOT NULL, member_id int NOT NULL, removed_at timestamp);
CREATE UNIQUE INDEX smw_owners_live ON smw_owners (owner_id, member_id) WHERE removed_at IS NULL;
CREATE TABLE smw_facts (id int PRIMARY KEY, member_id int NOT NULL, dt date NOT NULL, dim int NOT NULL,
    kind text, color text, area text, amount float8 NOT NULL, removed_at timestamp, metrics jsonb NOT NULL);

CREATE TABLE smw_labels (dim int NOT NULL, raw_key text NOT NULL, category text, sub text);
INSERT INTO smw_labels SELECT d, 'k' || k, 'k' || k, 's' || (k % 2) FROM generate_series(1, 4) d, generate_series(0, 3) k;

INSERT INTO smw_owners SELECT 1, m, NULL FROM generate_series(1, 40) m;
INSERT INTO smw_owners SELECT 2 + m % 5, m, NULL FROM generate_series(1, 48) m;
INSERT INTO smw_teams SELECT 1, m, NULL FROM generate_series(1, 16) m;
INSERT INTO smw_teams SELECT 2 + m % 7, m, NULL FROM generate_series(1, 48) m;

-- 48 members, January to May of two years, 24 rows per member and month on both sides of the 7th.
INSERT INTO smw_facts
SELECT row_number() OVER (ORDER BY m, y, mo, d), m, make_date(y, mo, 1 + d), 1 + d % 4,
    'a' || d % 4, 'b' || m % 3, 'c' || m % 7, 1 + (m + d) % 10, NULL,
    jsonb_build_object('k0', d % 10, 'k1', (d + 1) % 10, 'k2', (d + 2) % 10, 'k3', (d + 3) % 10)
FROM generate_series(1, 48) m, unnest(ARRAY[2023, 2024]) y, generate_series(1, 5) mo, generate_series(0, 23) d
ORDER BY 2, 3;

VACUUM (FREEZE, ANALYZE) smw_teams, smw_owners, smw_labels, smw_facts;
CREATE INDEX smw_col ON smw_facts USING sift_col (id, member_id, dt, dim, kind, color, area, amount, removed_at, metrics)
    WITH (key_order = 'member_id, dt', paths = 'metrics.* float8', preagg = basic);
CREATE INDEX smw_owner_scope ON smw_facts USING sift_scope (member_id, dt) WITH (
    base = smw_col, pairs = 'smw_owners(member_id, owner_id) using smw_owners_live',
    dims = 'dim, kind, color, area', measures = 'dim, amount, metrics.*: [6.0, 8.0]') WHERE removed_at IS NULL;
CREATE INDEX smw_team_scope ON smw_facts USING sift_scope (member_id, dt) WITH (
    base = smw_col, pairs = 'smw_teams(member_id, team) using smw_teams_live',
    dims = 'dim, kind, color, area', measures = 'dim, amount, metrics.*: [6.0, 8.0]') WHERE removed_at IS NULL;
ANALYZE smw_teams, smw_owners, smw_labels, smw_facts;
SELECT entity_month_raw_bytes > 0 AS owner_has_months FROM sift.scope_section_sizes('smw_owner_scope');
SELECT entity_month_raw_bytes > 0 AS team_has_months FROM sift.scope_section_sizes('smw_team_scope');

CREATE FUNCTION pg_temp.smw_check(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    d1 int;
    d2 int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE smw_want AS ' || q;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE smw_got AS ' || q INTO j;
    SELECT count(*) INTO d1 FROM (TABLE smw_want EXCEPT ALL TABLE smw_got) x;
    SELECT count(*) INTO d2 FROM (TABLE smw_got EXCEPT ALL TABLE smw_want) x;
    DROP TABLE smw_want, smw_got;
    IF d1 <> 0 OR d2 <> 0 THEN
        RETURN format('DIFF=%s/%s', d1, d2);
    END IF;
    IF NOT jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary" || exists(@."Scope Route"))') THEN
        RETURN 'NO_SCOPE';
    END IF;
    RETURN 'ok';
END $$;

-- The rows of the owner's members, narrowed to the team's with two scopes, in the current and previous period.
CREATE FUNCTION pg_temp.smw_rows(two_scopes boolean, first date, months int, period text) RETURNS text LANGUAGE sql AS $$
    SELECT format($q$SELECT f.id, f.member_id, f.dim, f.amount, f.metrics, %L::text AS period
        FROM smw_facts f
        WHERE f.removed_at IS NULL AND f.dt >= %L::date AND f.dt < %L::date
            AND f.member_id IN (SELECT member_id FROM smw_owners WHERE removed_at IS NULL AND owner_id = 1)$q$,
        period, first, (first + make_interval(months => months))::date)
        || CASE WHEN two_scopes
            THEN ' AND f.member_id IN (SELECT member_id FROM smw_teams WHERE removed_at IS NULL AND team = 1)' ELSE '' END
$$;

CREATE FUNCTION pg_temp.smw_query(map boolean, two_scopes boolean, whole_months int) RETURNS text LANGUAGE sql AS $$
    SELECT 'WITH selected AS NOT MATERIALIZED ('
        || pg_temp.smw_rows(two_scopes, DATE '2024-01-07', whole_months + 1, 'current') || ' UNION ALL '
        || pg_temp.smw_rows(two_scopes, DATE '2023-01-07', whole_months + 1, 'previous') || ') '
        || CASE WHEN map THEN $m$
SELECT f.period, coalesce(l.category, r.key), l.sub, round(avg((r.value #>> '{}')::float8)::numeric, 6),
    count(DISTINCT f.id) AS ids, count(DISTINCT f.member_id) AS members,
    count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8) AS high,
    count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 <= 6) AS low
FROM selected f CROSS JOIN LATERAL jsonb_each(f.metrics) r(key, value)
LEFT JOIN smw_labels l ON l.dim = f.dim AND l.raw_key = r.key
GROUP BY 1, 2, 3$m$ ELSE $s$
SELECT f.period, f.dim, round(avg(f.amount)::numeric, 6), count(DISTINCT f.id) AS ids,
    count(DISTINCT f.member_id) AS members
FROM selected f
GROUP BY 1, 2$s$ END
$$;

SELECT map, two_scopes, whole_months, pg_temp.smw_check(pg_temp.smw_query(map, two_scopes, whole_months))
FROM unnest(ARRAY[false, true]) map, unnest(ARRAY[false, true]) two_scopes, unnest(ARRAY[1, 3]) whole_months
ORDER BY 1, 2, 3;

DROP TABLE smw_teams, smw_owners, smw_labels, smw_facts;
DROP EXTENSION pg_sift;
