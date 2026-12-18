\set ECHO none
-- Shared cold setup of the stored-rollup tests: 2,048 facts in 512-row granules, one shredded item
-- per fact and a monthly granule sift_preagg over (k1, k2), queried by a three-arm rollup.
-- The pg_temp functions plan the rollup afresh on every call (EXECUTE):
--   rollup_parity()  the rounded, ordered rollup against sift.enable_agg = off (check_parity);
--   rollup_reset()   resets the read statistics and checks that they read zero;
--   rollup_reuse()   drains the unordered, unrounded rollup: one stored binding opened and reused
--                    by the two other arms;
--   rollup_scan()    EXPLAIN ANALYZE of the ordered, unrounded rollup, kept in the caller's temp table
--                    rollup_plan (j text): Two-Level Aggregate, three stored arms, one traversal, four
--                    granule reads and eight shared payload hits.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TEMP TABLE rollup_facts (
    id         int4 PRIMARY KEY,
    bucket_id  int4 NOT NULL,
    event_date date NOT NULL,
    items      jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array'),
    deleted_at timestamptz
);

INSERT INTO rollup_facts
SELECT g,
       (g % 4) + 1,
       DATE '2025-01-01' + (g % 90),
       jsonb_build_array(
           jsonb_build_object('k1', 'a' || ((g % 4) + 1), 'k2', 'b' || ((g % 3) + 1), 'val', ((g % 10) + 1)::float8)
       ),
       NULL
FROM generate_series(1, 2048) g;

CREATE INDEX rollup_facts_col ON rollup_facts USING sift_col (id, bucket_id, event_date, items, deleted_at)
    WITH (
        key_order = 'bucket_id, event_date',
        paths = 'items[]{k1 astext, k2 astext, val float8}',
        preagg = 'off'
    );

CREATE INDEX rollup_facts_preagg ON rollup_facts
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'rollup_facts_col',
        unnest      = 'items',
        dims        = 'k1, k2',
        measures    = 'avg(val), count(val), per_fact',
        granularity = 'granule'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE rollup_facts;

\i test/common/sql/agg/parity_default.sql
\set ECHO none

CREATE FUNCTION pg_temp.rollup_query(outer_select text) RETURNS text LANGUAGE sql IMMUTABLE AS $f$
SELECT $q$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'all'::text AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM rollup_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 5, 6
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM rollup_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 5, 6
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, it.k2 AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM rollup_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 4, 5, 6
    )
$q$ || outer_select
$f$;

CREATE FUNCTION pg_temp.rollup_stat(k text) RETURNS bigint LANGUAGE sql AS $$
    SELECT value FROM sift._test_read_stats() WHERE key = k
$$;

CREATE FUNCTION pg_temp.rollup_reset(OUT stats_reset bool, OUT stats_cleared bool) LANGUAGE sql AS $$
    SELECT (SELECT count(*) > 0 FROM sift._test_read_stats(true)),
           (SELECT bool_and(pg_temp.rollup_stat(k) = 0)
            FROM unnest(ARRAY['preagg_stored_opens', 'preagg_stored_reuses', 'preagg_source_traversals',
                              'preagg_gran_reads', 'preagg_payload_cache_hits']) k)
$$;

CREATE FUNCTION pg_temp.rollup_reuse(OUT single_stored_open bool, OUT two_arm_reuses bool) LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    FOR r IN EXECUTE pg_temp.rollup_query(
        'SELECT dt, c1, c2, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS cnt FROM per_fact GROUP BY 1, 2, 3')
    LOOP NULL; END LOOP;
    single_stored_open := pg_temp.rollup_stat('preagg_stored_opens') = 1;
    two_arm_reuses := pg_temp.rollup_stat('preagg_stored_reuses') = 2;
END $$;

CREATE FUNCTION pg_temp.rollup_scan(OUT uses_two_level bool, OUT three_stored_arms bool, OUT single_traversal bool,
                                    OUT one_read_per_granule bool, OUT shared_payload_hits bool) LANGUAGE plpgsql AS $$
DECLARE j text;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || pg_temp.rollup_query(
        'SELECT dt, c1, c2, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS cnt FROM per_fact '
        'GROUP BY 1, 2, 3 ORDER BY 1, 2, 3 NULLS FIRST') INTO j;
    DELETE FROM rollup_plan;
    INSERT INTO rollup_plan VALUES (j);
    SELECT p.j ~ 'Sift Two-Level Aggregate', p.j ~ '"Stored Preaggregate Arms": 3',
           pg_temp.rollup_stat('preagg_source_traversals') = 1, pg_temp.rollup_stat('preagg_gran_reads') = 4,
           pg_temp.rollup_stat('preagg_payload_cache_hits') = 8
    INTO uses_two_level, three_stored_arms, single_traversal, one_read_per_granule, shared_payload_hits
    FROM rollup_plan p;
END $$;

CREATE FUNCTION pg_temp.rollup_parity() RETURNS text LANGUAGE sql AS $$
    SELECT pg_temp.check_parity(pg_temp.rollup_query(
        'SELECT dt, c1, c2, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt FROM per_fact '
        'GROUP BY 1, 2, 3 ORDER BY 1, 2, 3 NULLS FIRST'))
$$;
\set ECHO all
