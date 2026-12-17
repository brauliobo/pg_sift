SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';
SET default_statistics_target = 512;
SET random_page_cost = 4;
SET seq_page_cost = 1;

CREATE SCHEMA adaptive_key_route_wrappers;
SET search_path = adaptive_key_route_wrappers, public;

CREATE UNLOGGED TABLE nodes (id int PRIMARY KEY, band int, axis int, label text);
INSERT INTO nodes SELECT i, i % 64, i % 9, md5(i::text) FROM generate_series(1, 8192) i;

CREATE UNLOGGED TABLE edges (grp int, node_id int, retired int, PRIMARY KEY (grp, node_id));
INSERT INTO edges SELECT 2 + i % 255, i, NULL FROM generate_series(1, 8192) i WHERE i % 32 <> 1;
INSERT INTO edges SELECT 1, i, NULL FROM generate_series(1, 8192, 32) i;

CREATE UNLOGGED TABLE grants (viewer int, grp int, node_id int, retired int);
INSERT INTO grants SELECT i, CASE WHEN i = 4 THEN 1 ELSE i END, NULL, NULL
    FROM generate_series(1, 256) i WHERE i <> 2;
INSERT INTO grants VALUES (4, NULL, 129, NULL), (2, NULL, 129, NULL), (3, NULL, 129, 1);

CREATE INDEX g_access ON grants (viewer, grp) WHERE retired IS NULL;
CREATE INDEX e_pairs ON edges (grp, node_id) WHERE retired IS NULL;

CREATE UNLOGGED TABLE events (id int PRIMARY KEY, node_id int, tag int, stamp date, val int, retired int);
INSERT INTO events
SELECT i,
       CASE WHEN i < 32768 THEN 1 + (i % 256) * 32 ELSE 1 + i % 8192 END,
       i % 5,
       DATE '2012-01-01' + i % 731,
       i % 17,
       CASE WHEN i % 31 = 0 THEN 1 END
-- 65536 rows (8 granules) so one-pass columnar scan sits between 1-key probe cost and 256-key probe cost.
FROM generate_series(0, 65535) i;

CREATE INDEX event_scan ON events (node_id, tag, stamp) WHERE retired IS NULL;
VACUUM (FREEZE, ANALYZE) nodes, edges, grants, events;

CREATE INDEX events_col ON events USING sift_col (id, node_id, tag, stamp, val, retired)
    WITH (key_order = 'node_id,stamp', preagg = 'off');

CREATE TEMP TABLE wrapper_checks (
    ord int PRIMARY KEY,
    variant text,
    routed boolean,
    has_sift boolean,
    fact_loops int,
    touches int,
    rows_out int,
    diff int
);

CREATE PROCEDURE probe_wrapper(p_ord int, p_variant text, p_select_prefix text, p_suffix text)
LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        WITH chosen AS MATERIALIZED (
            SELECT n.*, jsonb_build_object('id', n.id, 'name', n.label) AS ref
            FROM nodes n
            WHERE id IN (SELECT node_id FROM edges WHERE retired IS NULL AND grp = 1)
              AND id IN (
                  SELECT node_id FROM grants
                  WHERE viewer = 1 AND retired IS NULL AND node_id IS NOT NULL
                  UNION
                  SELECT e.node_id FROM grants g JOIN edges e USING (grp)
                  WHERE viewer = 1 AND g.retired IS NULL AND e.retired IS NULL
              )
        ), windows AS NOT MATERIALIZED (
            SELECT 1 AS arm, f.node_id, n.axis, f.val
            FROM events f JOIN chosen n ON n.id = f.node_id
            WHERE f.retired IS NULL AND stamp BETWEEN DATE '2012-02-15' AND DATE '2012-03-15'
            UNION ALL
            SELECT 2 AS arm, f.node_id, n.axis, f.val
            FROM events f JOIN chosen n ON n.id = f.node_id
            WHERE f.retired IS NULL AND stamp BETWEEN DATE '2013-02-15' AND DATE '2013-03-15'
        )
        SELECT %s arm, axis, count(*) AS n, count(DISTINCT node_id) AS nodes, sum(val) AS total
        FROM windows GROUP BY 1, 2 %s$q$, p_select_prefix, p_suffix);
    j jsonb;
    p jsonb;
    d int;
    loops int;
    touches int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || q INTO j;
    IF jsonb_path_exists(j, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name" == "events_col")') THEN
        RAISE EXCEPTION 'reference accelerated for %', p_variant;
    END IF;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS ' || q INTO j;
    SELECT count(*) INTO d FROM (
        (TABLE wanted EXCEPT ALL TABLE got)
        UNION ALL
        (TABLE got EXCEPT ALL TABLE wanted)
    ) x;
    p := j#>'{0,Plan}';
    SELECT coalesce(sum((item->>'Actual Loops')::int), 0) INTO loops
    FROM jsonb_path_query(p, 'strict $.** ? (@."Relation Name" == "events")') item;
    touches := coalesce((p->>'Shared Hit Blocks')::int, 0) +
               coalesce((p->>'Shared Read Blocks')::int, 0);

    INSERT INTO wrapper_checks
    VALUES (
        p_ord,
        p_variant,
        (p::text LIKE '%_sift_key_route%'),
        jsonb_path_exists(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")'),
        loops,
        touches,
        (SELECT count(*) FROM got),
        d
    );
    DROP TABLE wanted, got;
END $$;

CALL probe_wrapper(1, 'baseline', '', '');
CALL probe_wrapper(2, 'order_key', '', 'ORDER BY arm, axis');
CALL probe_wrapper(3, 'limit_100', '', 'LIMIT 100');
CALL probe_wrapper(4, 'offset_1', '', 'ORDER BY arm, axis OFFSET 1');
CALL probe_wrapper(5, 'order_agg', '', 'ORDER BY total DESC, arm, axis');
CALL probe_wrapper(6, 'order_agg_limit', '', 'ORDER BY total DESC, arm, axis LIMIT 5');
CALL probe_wrapper(7, 'distinct', 'DISTINCT', '');
CALL probe_wrapper(8, 'distinct_on', 'DISTINCT ON (arm)', 'ORDER BY arm, axis');

SELECT c.variant,
       c.routed,
       c.has_sift,
       c.fact_loops,
       (c.touches <= b.touches * 2) AS touches_ok,
       c.rows_out,
       c.diff
FROM wrapper_checks c
CROSS JOIN (SELECT touches FROM wrapper_checks WHERE variant = 'baseline') b
ORDER BY c.ord;

DROP TABLE wrapper_checks;
DROP SCHEMA adaptive_key_route_wrappers CASCADE;

RESET search_path;
RESET seq_page_cost;
RESET random_page_cost;
RESET default_statistics_target;
RESET maintenance_work_mem;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET sift.async_maintenance;
RESET client_min_messages;
