-- Multi-column key-tuple intersection across strict fact-filtering joins before zone projection.
SET client_min_messages = warning;
LOAD 'pg_sift';
SET work_mem = '32MB';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;
CREATE TEMP TABLE pulses(seq int PRIMARY KEY, port int, board int, lane int, volts jsonb);
CREATE TEMP TABLE taps(board int, lane int);
CREATE TEMP TABLE buses(board int, lane int);
CREATE TEMP TABLE hubs(board int, lane int);
INSERT INTO pulses
SELECT i, i%8192, (i%8192)/256, i%32, jsonb_build_object('a', i%17, 'b', i%13, 'c', i%7)
FROM generate_series(0,65535) i; -- 65536 rows span 8 default 8192-row granules so multi-column tuple intersection proves zone pruning skips non-matching granules.
INSERT INTO taps SELECT i,i FROM generate_series(0,31) i;
INSERT INTO taps VALUES (0,0),(1,1),(NULL,1),(2,NULL);
INSERT INTO buses SELECT i,(i+1)%32 FROM generate_series(0,31) i;
INSERT INTO buses VALUES (0,1),(NULL,1),(2,NULL);
INSERT INTO hubs TABLE buses;
INSERT INTO hubs VALUES (0,0),(0,0),(1,1);
CREATE INDEX pulse_col ON pulses USING sift_col(seq,port,board,lane,volts)
WITH (key_order = 'port', paths = 'volts.* float8', preagg = 'off');
VACUUM (FREEZE, ANALYZE) pulses, taps, buses, hubs;
CREATE TEMP TABLE work (
    bank text, kind text, folded boolean, accelerated int, scanned int, probes bigint,
    writes bigint, labels int, hits bigint, distinct_hits bigint, matches boolean
);
DO $$
DECLARE
    bank text;
    kind text;
    folded boolean;
    inputs text;
    joins text;
    cond text;
    q text;
    j jsonb;
    node jsonb;
    n int;
BEGIN
    FOREACH bank IN ARRAY ARRAY['buses','hubs'] LOOP
        FOREACH kind IN ARRAY ARRAY['semi','inner','left'] LOOP
            FOREACH folded IN ARRAY ARRAY[false,true] LOOP
                inputs := CASE WHEN folded THEN format(
                    'WITH linked AS MATERIALIZED (SELECT t.board,t.lane FROM taps t %s JOIN %I b USING(board,lane))',
                    CASE WHEN kind = 'left' THEN 'LEFT' ELSE 'INNER' END, bank) ELSE '' END;
                joins := CASE WHEN kind = 'semi' THEN ''
                              WHEN folded THEN 'JOIN linked USING(board,lane)'
                              ELSE format('JOIN taps t USING(board,lane) %s JOIN %I b USING(board,lane)',
                                   CASE WHEN kind = 'left' THEN 'LEFT' ELSE 'INNER' END, bank) END;
                cond := CASE WHEN kind <> 'semi' THEN ''
                             WHEN folded THEN 'WHERE (p.board,p.lane) IN (SELECT board,lane FROM linked)'
                             ELSE format('WHERE (p.board,p.lane) IN (SELECT board,lane FROM taps)
                                          AND (p.board,p.lane) IN (SELECT board,lane FROM %I)', bank) END;
                q := format($q$
                    %s SELECT k, count(*) AS hits, count(DISTINCT seq) AS distinct_hits,
                              sum((v#>>'{}')::float8) AS energy
                    FROM pulses p %s CROSS JOIN LATERAL jsonb_each(volts) j(k,v)
                    %s GROUP BY 1$q$, inputs, joins, cond);
                IF NOT folded THEN
                    SET LOCAL sift.enable_agg = off;
                    SET LOCAL sift.enable_scan = off;
                    SET LOCAL sift.enable_col_scan = off;
                    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE wanted AS ' || q INTO j;
                    IF jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift" || @."Index Name" == "pulse_col")') THEN
                        RAISE EXCEPTION 'Expected native reference';
                    END IF;
                    SET LOCAL sift.enable_agg = on;
                    SET LOCAL sift.enable_scan = on;
                    SET LOCAL sift.enable_col_scan = on;
                END IF;
                EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, BUFFERS, FORMAT JSON, TIMING OFF) '
                        || 'CREATE TEMP TABLE actual AS ' || q INTO j;
                SELECT count(*), jsonb_agg(x)->0 INTO n,node
                FROM jsonb_path_query(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" > 0)') x;
                INSERT INTO work SELECT bank,kind,folded,n,(node#>>'{Sift,Granules,Scanned}')::int,
                    (node#>>'{Sift,Unnest Work,Dimension Probes}')::bigint,
                    (j#>>'{0,Plan,Temp Written Blocks}')::bigint, count(*), sum(hits), sum(distinct_hits),
                    NOT EXISTS ((TABLE wanted EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE wanted))
                FROM actual;
                DROP TABLE actual;
            END LOOP;
            DROP TABLE wanted;
        END LOOP;
    END LOOP;
END $$;
DO $$
BEGIN
    IF (SELECT count(*) FROM work) <> 12 OR EXISTS (
        SELECT FROM work WHERE NOT matches OR writes IS DISTINCT FROM 0
        OR ((NOT folded OR kind = 'semi') AND accelerated <> 1)
        OR (bank = 'hubs' AND kind = 'semi' AND (coalesce(scanned,0) < 1 OR coalesce(probes,0) < 1))
        OR (folded AND kind = 'semi' AND CASE bank WHEN 'buses' THEN scanned > 0 ELSE scanned > 4 END)
        OR CASE WHEN kind = 'left' THEN labels <> 3 OR distinct_hits <> 6144
                    OR hits <> CASE bank WHEN 'buses' THEN 6528 ELSE 6912 END
                WHEN bank = 'buses' THEN labels <> 0
                ELSE labels <> 3 OR distinct_hits <> 384 OR hits <> CASE kind WHEN 'semi' THEN 384 ELSE 1152 END END
    ) THEN
        RAISE EXCEPTION 'Check native parity, live aggregate work, duplicate fanout and preserved rows';
    END IF;
    IF EXISTS (SELECT FROM work WHERE NOT folded AND kind <> 'left'
        AND CASE bank WHEN 'buses' THEN coalesce(scanned,0) > 0 OR coalesce(probes,0) > 0
                      ELSE scanned IS NULL OR scanned > 4 OR probes IS NULL OR probes > 24576 END) THEN
        RAISE EXCEPTION 'Use common key tuples to bound fact work before expansion';
    END IF;
END $$;
-- Permuted join key order (lane, board) vs (board, lane) still intersects and bounds fact work.
DO $$
DECLARE
    j jsonb;
    node jsonb;
    scanned int;
BEGIN
    EXECUTE $q$
        EXPLAIN (ANALYZE, VERBOSE, FORMAT JSON, TIMING OFF)
        SELECT k, count(*) AS hits, count(DISTINCT seq) AS distinct_hits
        FROM pulses p
        JOIN taps t ON p.lane = t.lane AND p.board = t.board
        JOIN hubs h ON p.board = h.board AND p.lane = h.lane
        CROSS JOIN LATERAL jsonb_each(volts) j(k,v)
        GROUP BY 1
    $q$ INTO j;
    SELECT jsonb_agg(x)->0 INTO node
    FROM jsonb_path_query(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" > 0)') x;
    scanned := (node#>>'{Sift,Granules,Scanned}')::int;
    IF scanned IS NULL OR scanned > 4 THEN
        RAISE EXCEPTION 'Expected permuted key tuple intersection to prune granules, got %', scanned;
    END IF;
END $$;
SELECT count(*) AS cases, bool_and(matches) AS parity FROM work;
DROP TABLE work,pulses,taps,buses,hubs;
RESET sift.async_maintenance;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET work_mem;
RESET client_min_messages;
