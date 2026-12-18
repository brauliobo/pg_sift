\pset format unaligned
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.async_maintenance = off;

CREATE TEMP TABLE pd_units (id int PRIMARY KEY, rev text NOT NULL);
CREATE TEMP TABLE pd_rules (
    id int PRIMARY KEY, rev text, k1 text, k2 text, grp text, sub text,
    UNIQUE (rev, k1, k2)
);
CREATE TEMP TABLE pd_permits (id int PRIMARY KEY);
CREATE TEMP TABLE pd_rows (
    seq int PRIMARY KEY, unit int NOT NULL, day date NOT NULL, lane int NOT NULL, body jsonb NOT NULL
);

INSERT INTO pd_units SELECT i, 'r' || (i % 2) FROM generate_series(1, 128) i;
INSERT INTO pd_rules VALUES
    (1, 'r0', 'w1', 'p1', 'g0', 's1'),
    (2, 'r0', 'w2', 'p2', 'g0', 's1'),
    (3, 'r0', 'w3', 'p3', NULL, 's3'),
    (4, 'r1', 'w1', 'p1', 'g1', 's1'),
    (5, 'r1', 'w2', 'p2', 'g1', 's2'),
    (6, 'r1', 'w3', 'p3', 'g1', 's2');
INSERT INTO pd_permits VALUES (1), (2), (3), (4);

CREATE INDEX pd_units_log ON pd_units USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX pd_rules_log ON pd_rules USING sift_col (id) WITH (track_changes = 'id');
VACUUM (FREEZE, ANALYZE) pd_units, pd_rules, pd_permits;

CREATE TEMP TABLE pd_obs (
    scale int, mode text, mismatch int, outputs int,
    touched int, considered int, scanned int, stored int, spills int
);

CREATE FUNCTION pg_temp.pd_query(explicit_key bool) RETURNS text LANGUAGE sql AS $$
SELECT format($q$
    WITH scope AS MATERIALIZED (
        SELECT id, rev FROM pd_units WHERE id = 1 AND id IN (SELECT id FROM pd_permits)
    ), events AS NOT MATERIALIZED (
        SELECT r.seq, r.unit, r.body, u.rev, 1 AS arm
        FROM pd_rows r JOIN scope u ON u.id = r.unit
        WHERE %s r.day BETWEEN DATE '2012-01-05' AND DATE '2012-01-05'
        UNION ALL
        SELECT r.seq, r.unit, r.body, u.rev, 2 AS arm
        FROM pd_rows r JOIN scope u ON u.id = r.unit
        WHERE %s r.day BETWEEN DATE '2011-12-21' AND DATE '2011-12-21'
    ), decoded AS NOT MATERIALIZED (
        SELECT e.seq, e.unit, e.arm, t.val,
               CASE WHEN e.body ? 'raw' THEN t.w ELSE m.grp END AS grp,
               CASE WHEN e.body ? 'raw' THEN t.p ELSE m.sub END AS sub
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.body -> 'items') t(w text, p text, val float8)
        LEFT JOIN LATERAL (
            SELECT grp, sub FROM pd_rules m
            WHERE m.rev = e.rev AND m.k1 = t.w AND m.k2 = t.p
              AND m.grp IS NOT NULL AND NOT (e.body ? 'raw')
            LIMIT 1
        ) m ON true
    ), strata AS (
        SELECT seq, unit, arm, grp, sub, avg(val) AS v, count(*) AS n
        FROM decoded WHERE grp IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT seq, unit, arm, grp, NULL::text, avg(val), count(*)
        FROM decoded WHERE grp IS NOT NULL GROUP BY 1, 2, 3, 4
        UNION ALL
        SELECT seq, unit, arm, NULL::text, NULL::text, avg(val), count(*)
        FROM decoded GROUP BY 1, 2, 3
    )
    SELECT arm, grp, sub, round(avg(v)::numeric, 6) AS mean, sum(n) AS samples, count(*) AS rows
    FROM strata GROUP BY 1, 2, 3
$q$,
    CASE WHEN explicit_key THEN 'r.unit = 1 AND' ELSE '' END,
    CASE WHEN explicit_key THEN 'r.unit = 1 AND' ELSE '' END)
$$;

CREATE FUNCTION pg_temp.pd_measure(scale int, src text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    q text;
    mode text;
    plan jsonb;
    n jsonb;
    g jsonb;
    mismatch int;
    outputs int;
BEGIN
    FOREACH mode IN ARRAY ARRAY['scope', 'explicit'] LOOP
        q := pg_temp.pd_query(mode = 'explicit');
        PERFORM set_config('sift.enable_agg', 'off', true);
        PERFORM set_config('sift.enable_scan', 'off', true);
        EXECUTE 'CREATE TEMP TABLE pd_oracle AS ' || q;
        PERFORM set_config('sift.enable_agg', 'on', true);
        PERFORM set_config('sift.enable_scan', 'on', true);
        EXECUTE 'CREATE TEMP TABLE pd_cand AS ' || q;
        SELECT count(*) INTO mismatch FROM (
            (TABLE pd_cand EXCEPT ALL TABLE pd_oracle)
            UNION ALL
            (TABLE pd_oracle EXCEPT ALL TABLE pd_cand)
        ) d;
        SELECT count(*) INTO outputs FROM pd_cand;
        DROP TABLE pd_cand, pd_oracle;
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
                CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
                ') ' || q INTO plan;
        plan := plan -> 0;
        SELECT v INTO n
        FROM jsonb_path_query(plan, '$.Plan.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")') v
        LIMIT 1;
        g := n #> '{Sift,Granules}';
        INSERT INTO pd_obs VALUES (
            scale, src || '/' || mode, mismatch, outputs,
            (plan #>> '{Plan,Shared Hit Blocks}')::int + (plan #>> '{Plan,Shared Read Blocks}')::int
                + (plan #>> '{Plan,Local Hit Blocks}')::int + (plan #>> '{Plan,Local Read Blocks}')::int,
            (g ->> 'Considered')::int,
            (g ->> 'Scanned')::int,
            (g ->> 'Answered From Stored Aggregates')::int,
            (plan #>> '{Plan,Temp Written Blocks}')::int
        );
    END LOOP;
END $$;

CREATE FUNCTION pg_temp.pd_populate(target int) RETURNS void LANGUAGE sql AS $$
INSERT INTO pd_rows
SELECT i, 1 + i / 2048, DATE '2011-12-20' + i % 32, 1,
       '{"items":[{"w":"w1","p":"p1","val":5},{"w":"w2","p":"p2","val":6}]}'::jsonb
FROM generate_series((SELECT count(*)::int FROM pd_rows), target * 2048 - 1) i;
$$;

CREATE FUNCTION pg_temp.pd_build_col() RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    CREATE INDEX pd_rows_col ON pd_rows USING sift_col (seq, unit, day, lane, body)
    WITH (key_order = 'unit, day',
          paths = 'body.raw astext, body.items[]{w astext, p astext, val float8}',
          preagg = 'off', track_changes = 'seq');
END $$;

CREATE FUNCTION pg_temp.pd_build_preagg() RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    CREATE INDEX pd_rows_day ON pd_rows USING sift_preagg (unit, day)
    WITH (base = 'pd_rows_col', unnest = 'body.items', dims = 'grp, sub',
          measures = 'avg(val), count(val), per_fact', granularity = 'part', refresh = 'manual',
          list_lookup = 'unit -> pd_units(id, rev) | pd_rules(rev, k1=w, k2=p) -> (grp, sub) where grp IS NOT NULL bypass body.raw');
END $$;

SELECT pg_temp.pd_populate(4);
VACUUM (FREEZE, ANALYZE) pd_rows;
SELECT pg_temp.pd_build_col();
SELECT pg_temp.pd_measure(4, 'raw');
SELECT pg_temp.pd_build_preagg();
SELECT pg_temp.pd_measure(4, 'daily');

DROP INDEX pd_rows_day, pd_rows_col;
SELECT pg_temp.pd_populate(64);
VACUUM (FREEZE, ANALYZE) pd_rows;
SELECT pg_temp.pd_build_col();
SELECT pg_temp.pd_measure(64, 'raw');
SELECT pg_temp.pd_build_preagg();
SELECT pg_temp.pd_measure(64, 'daily');

-- Parity, execution path, and bounded buffer growth across 16x unrelated history.
SELECT count(*) = 8
    AND bool_and(mismatch = 0 AND outputs = 8 AND spills = 0
                 AND (current_setting('server_version_num')::int < 180000 OR considered IS NOT NULL))
    AND bool_and(CASE WHEN mode LIKE 'raw/%' THEN scanned = 1 AND stored = 0 ELSE scanned = 0 AND stored = 3 END)
    AS parity_and_granules_ok
FROM pd_obs;

SELECT bool_and(b.touched <= a.touched + 64 AND b.scanned + b.stored = a.scanned + a.stored)
    AS bounded_work_ok
FROM pd_obs a
JOIN pd_obs b USING (mode)
WHERE a.scale = 4 AND b.scale = 64;

-- First DML on a lookup table clears the empty-journal flag and preserves parity.
UPDATE pd_rules SET grp = 'g9' WHERE id = 4;
SELECT pg_temp.pd_measure(64, 'daily_after_update');
DROP INDEX pd_rows_day;
SELECT pg_temp.pd_measure(64, 'raw_after_update');

SELECT count(*) = 4 AND bool_and(mismatch = 0 AND outputs = 10) AS post_update_parity_ok
FROM pd_obs
WHERE mode LIKE '%_after_update/%';
