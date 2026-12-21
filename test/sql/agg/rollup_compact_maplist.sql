SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET jit = off;
SET sift.format_version = '2.4';

-- Synthetic telemetry fixture: devices, channels, band_map, device_weights, ticks.
CREATE TABLE rc_devices (
    device_id int PRIMARY KEY,
    dtype text NOT NULL
);
CREATE INDEX rc_devices_j ON rc_devices USING sift_col (device_id)
    WITH (track_changes = 'device_id');

CREATE TABLE rc_channels (
    channel int NOT NULL,
    pin text NOT NULL,
    label text NOT NULL,
    PRIMARY KEY (channel, pin)
);

CREATE TABLE rc_band_map (
    id int PRIMARY KEY,
    dtype text NOT NULL,
    raw_band text NOT NULL,
    raw_sub text NOT NULL,
    band text,
    subband text,
    scope_ids int[]
);
CREATE INDEX rc_band_map_j ON rc_band_map USING sift_col (id)
    WITH (track_changes = 'id');
CREATE INDEX rc_band_map_k ON rc_band_map (dtype, raw_band, raw_sub);

CREATE TABLE rc_weights (
    device_id int NOT NULL,
    cluster text NOT NULL,
    weight int NOT NULL,
    PRIMARY KEY (device_id, cluster)
);

CREATE TABLE rc_ticks (
    seq int PRIMARY KEY,
    device_id int NOT NULL,
    tick date NOT NULL,
    channel int NOT NULL,
    zone int NOT NULL,
    tier text NOT NULL,
    rack int NOT NULL,
    samples jsonb NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO rc_devices
SELECT i, CASE WHEN i % 2 = 0 THEN 't0' ELSE 't1' END
FROM generate_series(1, 16) i;

INSERT INTO rc_channels VALUES
    (0, 'p0', 'in'), (0, 'p1', 'out'),
    (1, 'p0', 'out'), (1, 'p1', 'in');

-- Many-to-one mapping: (t0, r0, s0) and (t0, r1, s1) both map to ('alpha', 'hi').
-- Row 7 tests excluded scope_ids; row 8 tests NULL mapped band.
INSERT INTO rc_band_map VALUES
    (1, 't0', 'r0', 's0', 'alpha', 'hi', NULL),
    (2, 't0', 'r1', 's1', 'alpha', 'hi', '{}'),
    (3, 't0', 'r2', 's2', 'beta',  'lo', '{}'),
    (4, 't1', 'r0', 's0', 'alpha', 'lo', '{}'),
    (5, 't1', 'r1', 's1', 'gamma', 'hi', '{}'),
    (6, 't1', 'r2', 's2', 'gamma', 'lo', '{}'),
    (7, 't0', 'r0', 's0', 'skip',  'no', '{99}'),
    (8, 't0', 'r3', 's3', NULL,    'no', '{}');

INSERT INTO rc_weights
SELECT i, CASE WHEN i <= 8 THEN 'c0' ELSE 'c1' END, 1 + (i % 3)
FROM generate_series(1, 16) i;

INSERT INTO rc_ticks
SELECT i,
       1 + (i % 8),
       DATE '2026-01-01' + ((i / 8) % 16),
       (i / 128) % 2,
       (i / 256) % 4,
       't' || ((i / 1024) % 4),
       (i * 5) % 4,
       jsonb_build_object(
           'p0', (i % 40)::float8,
           'p1', CASE WHEN i % 7 <> 0 THEN ((i * 7) % 40)::float8 END
       ),
       (CASE WHEN i % 9 = 0 THEN '{"mapped":true}'::jsonb ELSE '{}'::jsonb END) ||
       jsonb_build_object('bands', jsonb_build_array(
           jsonb_build_object('raw_band', 'r' || (i % 3), 'raw_sub', 's' || (i % 3),
                              'pol', CASE WHEN i % 3 = 0 THEN 'pos' WHEN i % 3 = 1 THEN 'neg' ELSE 'neu' END,
                              'level', (5 + (i % 35))::float8),
           jsonb_build_object('raw_band', 'r' || ((i + 1) % 3), 'raw_sub', 's' || ((i + 1) % 3),
                              'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                              'level', CASE WHEN i % 11 = 0 THEN NULL ELSE (8 + ((i * 3) % 30))::float8 END),
           jsonb_build_object('raw_band', 'r3', 'raw_sub', 's3',
                              'pol', 'neu', 'level', (12 + (i % 10))::float8)
       ))
FROM generate_series(1, 4096) i;

VACUUM (FREEZE, ANALYZE) rc_devices, rc_channels, rc_band_map, rc_weights, rc_ticks;

CREATE INDEX rc_ticks_col ON rc_ticks USING sift_col
    (seq, device_id, tick, channel, zone, tier, rack, samples, doc)
WITH (
    key_order = 'device_id, tick',
    paths = 'samples.* float8, doc.mapped astext, doc.bands[]{raw_band astext, raw_sub astext, pol astext, level float8}',
    preagg = 'off',
    track_changes = 'seq'
);

-- =========================================================================
-- Case C1: Independent vs shared map layouts & combinatorial cell bounds
-- =========================================================================
SELECT count(DISTINCT (device_id, tick, channel, pin)) < count(DISTINCT (device_id, tick, channel, pin, zone)) AS zone_grows,
       count(DISTINCT (device_id, tick, channel, pin)) < count(DISTINCT (device_id, tick, channel, pin, tier)) AS tier_grows,
       count(DISTINCT (device_id, tick, channel, pin, zone)) < count(DISTINCT (device_id, tick, channel, pin, zone, tier)) AS wide_explodes_zone,
       count(DISTINCT (device_id, tick, channel, pin, tier)) < count(DISTINCT (device_id, tick, channel, pin, zone, tier)) AS wide_explodes_tier
FROM rc_ticks CROSS JOIN LATERAL jsonb_object_keys(samples) pin;

CREATE INDEX rc_map_base ON rc_ticks USING sift_preagg (device_id, tick, channel)
    WITH (base = 'rc_ticks_col', unnest = 'samples.*', measures = 'avg(value)', granularity = 'granule');
CREATE INDEX rc_map_zone ON rc_ticks USING sift_preagg (device_id, tick, channel, zone)
    WITH (base = 'rc_ticks_col', unnest = 'samples.*', measures = 'avg(value)', granularity = 'granule');
CREATE INDEX rc_map_tier ON rc_ticks USING sift_preagg (device_id, tick, channel, tier)
    WITH (base = 'rc_ticks_col', unnest = 'samples.*', measures = 'avg(value)', granularity = 'granule');
CREATE INDEX rc_map_wide ON rc_ticks USING sift_preagg (device_id, tick, channel, zone, tier)
    WITH (base = 'rc_ticks_col', unnest = 'samples.*', measures = 'avg(value)', granularity = 'granule');

-- Negative control: grouping_sets is rejected when combined with unnest.
DO $$
DECLARE
    msg text;
BEGIN
    CREATE INDEX rc_map_bad_gs ON rc_ticks USING sift_preagg (device_id, tick, channel, zone)
        WITH (base = 'rc_ticks_col', unnest = 'samples.*', measures = 'avg(value)',
              grouping_sets = '(device_id, tick, channel), (device_id, tick, channel, zone)');
    RAISE EXCEPTION 'expected grouping_sets + unnest to fail';
EXCEPTION WHEN OTHERS THEN
    GET STACKED DIAGNOSTICS msg = MESSAGE_TEXT;
    IF msg NOT LIKE '%unsupported sift_preagg index definition%' THEN
        RAISE EXCEPTION 'unexpected error: %', msg;
    END IF;
END $$;

CREATE FUNCTION pg_temp.part_bytes(idx regclass) RETURNS bigint LANGUAGE sql AS $$
    SELECT coalesce(sum(bytes), 0)::bigint FROM sift.parts(idx)
$$;

-- A wide cell holds one row, so its measures cost less than those of a zone or tier cell: the shared layout is bounded
-- by the two independent layouts it replaces, not by either one alone.
SELECT pg_temp.part_bytes('rc_map_base') > 0
   AND pg_temp.part_bytes('rc_map_base') < pg_temp.part_bytes('rc_map_zone')
   AND pg_temp.part_bytes('rc_map_base') < pg_temp.part_bytes('rc_map_tier')
   AND pg_temp.part_bytes('rc_map_wide') < pg_temp.part_bytes('rc_map_zone') + pg_temp.part_bytes('rc_map_tier') AS map_layout_size_bounds;

CREATE FUNCTION pg_temp.probe_map(attr text, expected_idx text)
RETURNS TABLE (axis text, idx text, stored_ok boolean, scanned_ok boolean, parity boolean)
LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        SELECT t.%I, c.label, count((s.value #>> '{}')::float8) AS n,
               round(avg((s.value #>> '{}')::float8)::numeric, 6) AS reading
        FROM rc_ticks t
        CROSS JOIN LATERAL jsonb_each(t.samples) s
        LEFT JOIN rc_channels c ON c.channel = t.channel AND c.pin = s.key
        WHERE t.tick BETWEEN DATE '2026-01-03' AND DATE '2026-01-14'
        GROUP BY 1, 2
    $q$, attr);
    j jsonb;
    node jsonb;
    st int;
    sc int;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF) ' || q INTO j;
    node := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    IF node IS NULL THEN RAISE EXCEPTION 'no aggregate plan for %', attr; END IF;
    axis := attr;
    idx := node->>'Derived Index';
    st := coalesce((node #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0);
    sc := coalesce((node #>> '{Sift,Granules,Scanned}')::int, 0);
    stored_ok := CASE WHEN expected_idx IS NULL THEN st = 0 ELSE st > 0 END;
    scanned_ok := CASE WHEN expected_idx IS NULL THEN sc > 0 ELSE sc = 0 END;
    EXECUTE 'CREATE TEMP TABLE obs_map AS ' || q;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL enable_seqscan = on;
    EXECUTE 'CREATE TEMP TABLE ref_map AS ' || q;
    SELECT NOT EXISTS (
        (TABLE obs_map EXCEPT ALL TABLE ref_map)
        UNION ALL
        (TABLE ref_map EXCEPT ALL TABLE obs_map)
    ) AND EXISTS (TABLE ref_map) INTO parity;
    DROP TABLE obs_map, ref_map;
    IF NOT parity OR NOT stored_ok OR NOT scanned_ok
       OR (expected_idx IS NOT NULL AND idx IS DISTINCT FROM expected_idx)
       OR (expected_idx IS NULL AND idx IS NOT NULL) THEN
        RAISE EXCEPTION 'probe_map % failed: idx=% (want %), st=%, sc=%, parity=%',
            attr, idx, expected_idx, st, sc, parity;
    END IF;
    RETURN NEXT;
END $$;

-- The shared layout holds more cells than the window has rows, so both axes read raw.
BEGIN;
DROP INDEX rc_map_base, rc_map_zone, rc_map_tier;
SELECT * FROM pg_temp.probe_map('zone', NULL);
SELECT * FROM pg_temp.probe_map('tier', NULL);
ROLLBACK;

-- With split layout (base + zone + tier): each axis routes to its narrow cube; rack is negative control.
DROP INDEX rc_map_wide;
SELECT * FROM pg_temp.probe_map('device_id', 'rc_map_base');
SELECT * FROM pg_temp.probe_map('tier', 'rc_map_tier');
SELECT * FROM pg_temp.probe_map('rack', NULL);
-- Test zone cube alone in a subtransaction (overlapping base cube hides integer grouping keys).
DROP INDEX rc_map_tier;
BEGIN;
DROP INDEX rc_map_base;
SELECT * FROM pg_temp.probe_map('zone', 'rc_map_zone');
ROLLBACK;
DROP INDEX rc_map_zone;

-- =========================================================================
-- Case C2: Omitted vs present state on map cubes (redundant vs optional)
-- =========================================================================
CREATE INDEX rc_map_redund ON rc_ticks USING sift_preagg (device_id, tick, channel)
    WITH (base = 'rc_ticks_col', unnest = 'samples.*',
          measures = 'avg(value), sum(value), count(value), min(value), max(value), count(distinct device_id), per_fact',
          granularity = 'granule');
CREATE INDEX rc_map_bkt ON rc_ticks USING sift_preagg (device_id, tick, channel)
    WITH (base = 'rc_ticks_col', unnest = 'samples.*',
          measures = 'avg(value), buckets(value, 10, 30)', granularity = 'granule');
CREATE INDEX rc_map_dist ON rc_ticks USING sift_preagg (device_id, tick, channel)
    WITH (base = 'rc_ticks_col', unnest = 'samples.*',
          measures = 'avg(value), count(distinct seq)', granularity = 'granule');
CREATE INDEX rc_map_allopt ON rc_ticks USING sift_preagg (device_id, tick, channel)
    WITH (base = 'rc_ticks_col', unnest = 'samples.*',
          measures = 'avg(value), count(distinct seq), buckets(value, 10, 30)', granularity = 'granule');

SELECT pg_temp.part_bytes('rc_map_redund') = pg_temp.part_bytes('rc_map_base') AS map_redundant_zero_delta,
       pg_temp.part_bytes('rc_map_bkt') > pg_temp.part_bytes('rc_map_base') AS map_buckets_adds_bytes,
       pg_temp.part_bytes('rc_map_dist') > pg_temp.part_bytes('rc_map_base') AS map_distinct_adds_bytes,
       pg_temp.part_bytes('rc_map_allopt') > pg_temp.part_bytes('rc_map_dist')
           AND pg_temp.part_bytes('rc_map_allopt') > pg_temp.part_bytes('rc_map_bkt') AS map_allopt_strictly_largest;

DROP INDEX rc_map_redund, rc_map_bkt, rc_map_dist, rc_map_allopt;

-- =========================================================================
-- Case C3 & C4: Single paired-list cube serving pair + single-key + overall
-- arms, plus omitted vs present state on lookup-list cubes
-- =========================================================================
SELECT $$doc.bands: device_id -> rc_devices(device_id, dtype) | rc_band_map(dtype, raw_band=raw_band, raw_sub=raw_sub) -> (band, subband) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND band IS NOT NULL bypass doc.mapped$$ AS lk \gset

CREATE INDEX rc_list_single ON rc_ticks USING sift_preagg (device_id, tick)
    WITH (base = 'rc_ticks_col', unnest = 'doc.bands[]', list_lookup = :'lk',
          dims = 'band', measures = 'avg(level), per_fact', granularity = 'granule');
-- Build pair and redund in one REPEATABLE READ transaction so both stamp the
-- same snapshot xmin in SiftDerivedListHdr (otherwise a 1-XID header diff can
-- shift compressed SEC_DERIVED_LIST size across an 8-byte alignment boundary).
BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE INDEX rc_list_pair ON rc_ticks USING sift_preagg (device_id, tick)
    WITH (base = 'rc_ticks_col', unnest = 'doc.bands[]', list_lookup = :'lk',
          dims = 'band, subband', measures = 'avg(level), per_fact', granularity = 'granule');
CREATE INDEX rc_list_redund ON rc_ticks USING sift_preagg (device_id, tick)
    WITH (base = 'rc_ticks_col', unnest = 'doc.bands[]', list_lookup = :'lk',
          dims = 'band, subband',
          measures = 'avg(level), sum(level), count(level), min(level), max(level), per_fact',
          granularity = 'granule');
COMMIT;
CREATE INDEX rc_list_bkt ON rc_ticks USING sift_preagg (device_id, tick)
    WITH (base = 'rc_ticks_col', unnest = 'doc.bands[]', list_lookup = :'lk',
          dims = 'band, subband', measures = 'avg(level), buckets(level, 10, 30), per_fact',
          granularity = 'granule');
CREATE INDEX rc_list_enum ON rc_ticks USING sift_preagg (device_id, tick)
    WITH (base = 'rc_ticks_col', unnest = 'doc.bands[]', list_lookup = :'lk',
          dims = 'band, subband', element_enum = 'pol',
          measures = 'avg(level), per_fact', granularity = 'granule');
CREATE INDEX rc_list_bkt_enum ON rc_ticks USING sift_preagg (device_id, tick)
    WITH (base = 'rc_ticks_col', unnest = 'doc.bands[]', list_lookup = :'lk',
          dims = 'band, subband', element_enum = 'pol',
          measures = 'avg(level), buckets(level, 10, 30), per_fact',
          granularity = 'granule');
CREATE INDEX rc_list_dist ON rc_ticks USING sift_preagg (device_id, tick)
    WITH (base = 'rc_ticks_col', unnest = 'doc.bands[]', list_lookup = :'lk',
          dims = 'band, subband',
          measures = 'avg(level), count(distinct seq), per_fact',
          granularity = 'granule');
CREATE INDEX rc_list_dist_bkt ON rc_ticks USING sift_preagg (device_id, tick)
    WITH (base = 'rc_ticks_col', unnest = 'doc.bands[]', list_lookup = :'lk',
          dims = 'band, subband',
          measures = 'avg(level), count(distinct seq), buckets(level, 10, 30), per_fact',
          granularity = 'granule');

SELECT pg_temp.part_bytes('rc_list_pair') < pg_temp.part_bytes('rc_list_pair') + pg_temp.part_bytes('rc_list_single')
           AND pg_relation_size('rc_list_pair') < pg_relation_size('rc_list_pair') + pg_relation_size('rc_list_single')
           AS pair_alone_saves_single_index,
       pg_temp.part_bytes('rc_list_redund') = pg_temp.part_bytes('rc_list_pair') AS list_redundant_zero_delta,
       pg_temp.part_bytes('rc_list_bkt') > pg_temp.part_bytes('rc_list_pair') AS list_buckets_adds_bytes,
       pg_temp.part_bytes('rc_list_enum') > pg_temp.part_bytes('rc_list_pair') AS list_enum_adds_bytes,
       pg_temp.part_bytes('rc_list_bkt_enum') > pg_temp.part_bytes('rc_list_bkt')
           AND pg_temp.part_bytes('rc_list_bkt_enum') > pg_temp.part_bytes('rc_list_enum') AS list_bkt_enum_largest,
       pg_temp.part_bytes('rc_list_dist_bkt') > pg_temp.part_bytes('rc_list_dist') AS list_dist_bkt_grows_dist;

-- Drop all list indexes except the minimal paired-list cube rc_list_pair.
DROP INDEX rc_list_single, rc_list_redund, rc_list_bkt, rc_list_enum, rc_list_bkt_enum, rc_list_dist, rc_list_dist_bkt;

CREATE FUNCTION pg_temp.probe_list(with_buckets boolean, expect_stored_arms int)
RETURNS TABLE (mode text, stored_arms int, streamed_arms int, preagg_grans int, inter_groups int, parity boolean)
LANGUAGE plpgsql AS $$
DECLARE
    extra_sel text := CASE WHEN with_buckets THEN
        ', count(DISTINCT a.seq) FILTER (WHERE a.level < 10) AS lo, count(DISTINCT a.seq) FILTER (WHERE a.level >= 30) AS hi'
        ELSE '' END;
    q text := format($q$
        WITH periods AS (
            SELECT * FROM (VALUES
                ('p1', daterange('2026-01-01', '2026-01-08', '[]')),
                ('p2', daterange('2026-01-09', '2026-01-16', '[]'))
            ) p(period, rng)
        ),
        base_ticks AS NOT MATERIALIZED (
            SELECT t.seq, t.device_id, p.period AS bperiod, d.dtype, t.doc
            FROM rc_ticks t
            JOIN periods p ON t.tick <@ p.rng
            JOIN rc_devices d ON d.device_id = t.device_id
            WHERE t.tick BETWEEN DATE '2026-01-01' AND DATE '2026-01-16'
        ),
        mapped_bands AS NOT MATERIALIZED (
            SELECT bt.seq, bt.device_id, bt.bperiod, mi.band, mi.subband, mi.level
            FROM base_ticks bt
            JOIN LATERAL (
                SELECT CASE WHEN jsonb_exists(bt.doc, 'mapped') THEN it.raw_band ELSE rm.band END AS band,
                       CASE WHEN jsonb_exists(bt.doc, 'mapped') THEN it.raw_sub ELSE rm.subband END AS subband,
                       it.level
                FROM LATERAL (
                    SELECT raw_band, raw_sub, level
                    FROM jsonb_to_recordset(bt.doc -> 'bands') AS it(raw_band text, raw_sub text, pol text, level float8)
                    WHERE level IS NOT NULL
                ) it
                LEFT JOIN LATERAL (
                    SELECT band, subband
                    FROM rc_band_map m
                    WHERE COALESCE(m.scope_ids, '{}'::int[]) = '{}'::int[]
                      AND m.band IS NOT NULL
                      AND m.dtype = bt.dtype
                      AND m.raw_band = it.raw_band
                      AND m.raw_sub = it.raw_sub
                      AND NOT jsonb_exists(bt.doc, 'mapped')
                    LIMIT 1
                ) rm ON true
            ) mi ON true
        ),
        arms AS (
            SELECT seq, device_id, bperiod, band, subband, avg(level) AS level
            FROM mapped_bands WHERE band IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT seq, device_id, bperiod, band, NULL::text, avg(level)
            FROM mapped_bands WHERE band IS NOT NULL GROUP BY 1, 2, 3, 4
            UNION ALL
            SELECT seq, device_id, bperiod, NULL::text, NULL::text, avg(level)
            FROM mapped_bands GROUP BY 1, 2, 3
        )
        SELECT a.band, a.subband, p.period,
               count(DISTINCT a.seq) AS n_ticks,
               round(avg(a.level)::numeric, 6) AS avg_level%s
        FROM periods p LEFT JOIN arms a ON a.bperiod = p.period
        GROUP BY 1, 2, 3
        ORDER BY 1, 2, 3
    $q$, extra_sel);
    j jsonb;
    node jsonb;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF) ' || q INTO j;
    node := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    IF node IS NULL THEN RAISE EXCEPTION 'no two-level plan'; END IF;
    mode := CASE WHEN with_buckets THEN 'buckets_neg' ELSE 'minimal_3arm' END;
    stored_arms := coalesce((node->>'Stored Preaggregate Arms')::int, 0);
    streamed_arms := coalesce((node->>'Streamed Arms')::int, 0);
    preagg_grans := coalesce((node->>'Pre-Aggregated Granules')::int, 0);
    inter_groups := coalesce((node->>'Intermediate Groups')::int, 0);
    EXECUTE 'CREATE TEMP TABLE obs_list AS ' || q;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL enable_seqscan = on;
    EXECUTE 'CREATE TEMP TABLE ref_list AS ' || q;
    SELECT NOT EXISTS (
        (TABLE obs_list EXCEPT ALL TABLE ref_list)
        UNION ALL
        (TABLE ref_list EXCEPT ALL TABLE obs_list)
    ) AND EXISTS (TABLE ref_list) INTO parity;
    DROP TABLE obs_list, ref_list;
    IF NOT parity OR stored_arms <> expect_stored_arms
       OR (expect_stored_arms = 3 AND (preagg_grans = 0 OR inter_groups > 32 OR streamed_arms <> 0)) THEN
        RAISE EXCEPTION 'probe_list % failed: stored=% (want %), streamed=%, grans=%, inter=%, parity=%',
            mode, stored_arms, expect_stored_arms, streamed_arms, preagg_grans, inter_groups, parity;
    END IF;
    RETURN NEXT;
END $$;

-- Single paired-list cube serves all 3 arms (pair, single-key, overall) with 0 intermediate groups.
SELECT mode, stored_arms, streamed_arms, preagg_grans > 0 AS used_preagg, inter_groups = 0 AS zero_inter, parity
FROM pg_temp.probe_list(false, 3);

-- Negative control: bucketed filter query on minimal cube (no buckets) falls back cleanly with exact parity.
SELECT mode, stored_arms, parity
FROM pg_temp.probe_list(true, 0);

-- =========================================================================
-- Case C5: Live changes (INSERT/UPDATE/DELETE on ticks + band_map) & weighted aggregates
-- =========================================================================
INSERT INTO rc_ticks VALUES (
    5000, 1, DATE '2026-01-12', 0, 1, 't1', 0,
    '{"p0": 25.0, "p1": 35.0}'::jsonb,
    '{"bands":[{"raw_band":"r0","raw_sub":"s0","pol":"pos","level":18.0},{"raw_band":"r1","raw_sub":"s1","pol":"neg","level":22.0}]}'::jsonb
);
UPDATE rc_ticks SET samples = '{"p0": 11.0, "p1": 29.0}'::jsonb WHERE seq = 10;
DELETE FROM rc_ticks WHERE seq IN (20, 21);
UPDATE rc_band_map SET subband = 'hi2' WHERE id = 2;

-- Live parity BEFORE maintain: lookup-independent arm stays stored after 56f2534438, two lookup arms stream.
SELECT 'live_before_maintain' AS phase, parity
FROM pg_temp.probe_list(false, 1);

VACUUM (FREEZE, ANALYZE) rc_ticks, rc_band_map;
SELECT NOT busy AS maintained_col FROM sift.maintain('rc_ticks_col');
SELECT NOT busy AS maintained_map FROM sift.maintain('rc_map_base');
SELECT NOT busy AS maintained_list FROM sift.maintain('rc_list_pair');

-- After maintain, all 3 arms return to stored preagg with bounded delta work and exact parity.
SELECT 'live_after_maintain' AS phase, stored_arms, inter_groups <= 32 AS bounded_inter, parity
FROM pg_temp.probe_list(false, 3);

-- Weighted aggregate over map cube (device_weights multiplicity) with exact native PG parity.
DO $$
DECLARE
    q text := $q$
        WITH states AS MATERIALIZED (
            SELECT t.device_id, c.label,
                   sum((s.value #>> '{}')::float8) AS v_sum,
                   count((s.value #>> '{}')::float8) AS v_cnt
            FROM rc_ticks t
            CROSS JOIN LATERAL jsonb_each(t.samples) s
            LEFT JOIN rc_channels c ON c.channel = t.channel AND c.pin = s.key
            WHERE t.tick BETWEEN DATE '2026-01-03' AND DATE '2026-01-14'
            GROUP BY t.device_id, c.label
        )
        SELECT w.cluster, st.label,
               round((sum(st.v_sum * w.weight) / nullif(sum(st.v_cnt * w.weight), 0))::numeric, 6) AS w_avg,
               sum(st.v_cnt * w.weight) AS w_cnt
        FROM states st
        JOIN rc_weights w USING (device_id)
        GROUP BY w.cluster, st.label
        ORDER BY 1, 2
    $q$;
    j jsonb;
    node jsonb;
    ok boolean;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF) ' || q INTO j;
    node := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    IF node IS NULL OR node->>'Derived Index' IS DISTINCT FROM 'rc_map_base'
       OR coalesce((node #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0) < 2
       OR coalesce((node #>> '{Sift,Granules,Scanned}')::int, 0) > 1 THEN
        RAISE EXCEPTION 'weighted aggregate did not use rc_map_base cleanly: %', node;
    END IF;
    EXECUTE 'CREATE TEMP TABLE obs_w AS ' || q;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL enable_seqscan = on;
    EXECUTE 'CREATE TEMP TABLE ref_w AS ' || q;
    SELECT NOT EXISTS (
        (TABLE obs_w EXCEPT ALL TABLE ref_w)
        UNION ALL
        (TABLE ref_w EXCEPT ALL TABLE obs_w)
    ) AND EXISTS (TABLE ref_w) INTO ok;
    DROP TABLE obs_w, ref_w;
    IF NOT ok THEN RAISE EXCEPTION 'weighted aggregate parity mismatch'; END IF;
END $$;
SELECT true AS weighted_map_parity_ok;

DROP FUNCTION pg_temp.part_bytes(regclass), pg_temp.probe_map(text, text), pg_temp.probe_list(boolean, int);
DROP TABLE rc_ticks, rc_weights, rc_band_map, rc_channels, rc_devices;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET sift.format_version;
RESET jit;
RESET sift.async_maintenance;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
