-- Cross-type date/timestamp bounds in unnest aggregate WHERE clauses:
-- constant date <-> timestamp comparisons are normalized to exact same-type
-- bounds so Sift Aggregate and preagg indexes answer them directly.
-- timestamptz comparisons depend on the session TimeZone (STABLE) and are not
-- folded at plan time so cached plans stay correct across TimeZone changes.

SET sift.test_create_format1 = off;
LOAD 'pg_sift';
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET TimeZone = 'UTC';

CREATE TEMP TABLE ents (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO ents VALUES (1, 'k'), (2, 'k');
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);

CREATE TEMP TABLE maps (
    id int PRIMARY KEY,
    scope_ids int[],
    kind text,
    k1 text,
    k2 text,
    out_k1 text,
    out_k2 text
);
INSERT INTO maps VALUES
    (1, NULL, 'k', 'a', 'x', 'A', 'X'),
    (2, '{}', 'k', 'b', 'y', 'A', 'X');
CREATE UNIQUE INDEX maps_key ON maps (coalesce(scope_ids, '{}'::int[]), kind, k1, k2);
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

CREATE TEMP TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    ts date,
    deleted_at timestamp,
    doc jsonb
);
INSERT INTO facts
SELECT i, 1 + (i % 2), date '2025-01-01' + (i % 55), NULL,
       '{"items":[{"k1":"a","k2":"x","tag":"p","val":4},{"k1":"b","k2":"y","tag":"q","val":8}]}'::jsonb
FROM generate_series(1, 2048) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (key_order = 'entity_id, ts',
          paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
          preagg = 'off');

CREATE INDEX facts_month ON facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
    WITH (base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2', element_enum = tag,
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL bypass doc.fixed',
          granularity = part)
    WHERE deleted_at IS NULL;

CREATE INDEX facts_day ON facts USING sift_preagg (entity_id, ts)
    WITH (base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2', element_enum = tag,
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL bypass doc.fixed',
          granularity = granule)
    WHERE deleted_at IS NULL;

ANALYZE ents;
ANALYZE maps;
ANALYZE facts;

DO $$
DECLARE
    base_q constant text := $q$
        SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
               CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
               avg(x.val) AS av, count(*) AS n
        FROM facts f JOIN ents e ON e.id = f.entity_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
        LEFT JOIN LATERAL (
            SELECT m.out_k1, m.out_k2 FROM maps m
            WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
              AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
            LIMIT 1
        ) r ON true
        WHERE f.deleted_at IS NULL AND %s
        GROUP BY 1, 2
    $q$;
    cases text[][] := ARRAY[
        ARRAY['month_date_plus_interval', 'f.ts >= date ''2025-01-01'' AND f.ts < date ''2025-01-01'' + interval ''1 month''', '1'],
        ARRAY['frac_lt', 'f.ts < timestamp ''2025-01-20 12:00:00''', '1'],
        ARRAY['frac_le', 'f.ts <= timestamp ''2025-01-20 12:00:00''', '1'],
        ARRAY['frac_gt', 'f.ts > timestamp ''2025-01-10 12:00:00''', '1'],
        ARRAY['frac_ge', 'f.ts >= timestamp ''2025-01-10 12:00:00''', '1'],
        ARRAY['frac_range', 'f.ts >= timestamp ''2025-01-10 12:00:00'' AND f.ts < timestamp ''2025-01-20 12:00:00''', '1'],
        ARRAY['inf_ge_neg', 'f.ts >= timestamp ''-infinity''', '1'],
        ARRAY['inf_lt_pos', 'f.ts < timestamp ''infinity''', '1'],
        ARRAY['empty_eq_frac', 'f.ts = timestamp ''2025-01-10 12:00:00''', '0'],
        ARRAY['empty_lt_neg_inf', 'f.ts < timestamp ''-infinity''', '0']
    ];
    i int;
    cname text;
    q text;
    min_ans bigint;
    ref_rows jsonb;
    sift_rows jsonb;
    pj jsonb;
    prov text;
    ans bigint;
    failures text := '';
BEGIN
    FOR i IN 1 .. array_length(cases, 1) LOOP
        cname := cases[i][1];
        q := format(base_q, cases[i][2]);
        min_ans := cases[i][3]::bigint;

        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (%s) t', q) INTO ref_rows;

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (%s) t', q) INTO sift_rows;

        IF ref_rows IS DISTINCT FROM sift_rows THEN
            failures := failures || format(E'\n[%s] parity mismatch: pg=%s sift=%s', cname, ref_rows, sift_rows);
        END IF;

        IF current_setting('server_version_num')::int >= 180000 THEN
            EXECUTE 'EXPLAIN (ANALYZE, SIFT, TIMING OFF, FORMAT JSON) ' || q INTO pj;
            prov := coalesce(pj->0->'Plan'->>'Custom Plan Provider', pj->0->'Plan'->>'Node Type');
            ans := coalesce((pj->0->'Plan'->'Sift'->'Granules'->>'Answered From Stored Aggregates')::bigint, 0);
            IF prov <> 'Sift Aggregate' OR ans < min_ans THEN
                failures := failures || format(
                    E'\n[%s] provider=%s, Answered From Stored Aggregates=%s (expected Sift Aggregate with >= %s)',
                    cname, prov, ans, min_ans);
            END IF;
        END IF;
    END LOOP;

    IF failures <> '' THEN
        RAISE EXCEPTION 'date/timestamp cross-type bound failures:%', failures;
    END IF;
END $$;

-- Prepared statement comparing date column with timestamptz literal under two TimeZone settings.
SET plan_cache_mode = force_generic_plan;
SET TimeZone = 'UTC';
PREPARE q_tz AS
SELECT count(*) AS n
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.ts >= timestamptz '2025-01-10 00:00:00+00'
  AND f.ts <  timestamptz '2025-01-11 00:00:00+00';

EXECUTE q_tz;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SET sift.enable_col_scan = off;
EXECUTE q_tz;

SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.enable_col_scan = on;
SET TimeZone = 'Pacific/Auckland';
EXECUTE q_tz;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SET sift.enable_col_scan = off;
EXECUTE q_tz;

DEALLOCATE q_tz;
RESET plan_cache_mode;
RESET TimeZone;
RESET sift.enable_agg;
RESET sift.enable_scan;
RESET sift.enable_col_scan;
