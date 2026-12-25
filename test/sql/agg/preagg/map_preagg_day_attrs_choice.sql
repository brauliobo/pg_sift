\set ON_ERROR_STOP on
SET client_min_messages=warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance=off;
SET sift.explain_refusals=on;
SET jit=off;
SET max_parallel_workers_per_gather=0;
SET max_parallel_maintenance_workers=0;
SET work_mem='64MB';
SET maintenance_work_mem='96MB';

CREATE TEMP TABLE ents(
    ent_id int PRIMARY KEY,
    tag int NOT NULL
);
INSERT INTO ents SELECT i, i % 4 FROM generate_series(0, 15) i;
VACUUM (FREEZE, ANALYZE) ents;

CREATE TEMP TABLE facts(
    id int PRIMARY KEY,
    ent_id int NOT NULL,
    d date NOT NULL,
    tag int NOT NULL,
    doc jsonb NOT NULL
);
INSERT INTO facts
SELECT i,
       i % 16,
       date '2025-01-01' + ((i / 16) % 60),
       (i % 16) % 4,
       jsonb_build_object('k1', (i % 9) + 1, 'k2', (i % 7) + 1)
FROM generate_series(0, 16383) i;
VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX facts_col ON facts USING sift_col(id, ent_id, d, tag, doc)
WITH (key_order='ent_id,d', paths='doc.* float8', preagg='off');

CREATE INDEX preagg_day ON facts USING sift_preagg(ent_id, d)
WITH (base='facts_col', unnest='doc.*', granularity=granule,
      measures='avg(value), count(value), count(distinct id)');

CREATE INDEX preagg_attrs ON facts USING sift_preagg(ent_id, d, tag)
WITH (base='facts_col', unnest='doc.*', granularity=granule,
      measures='avg(value), count(value), count(distinct id)');

CREATE PROCEDURE pg_temp.check_map_choice(label text, expected_idx text, q text)
LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    c jsonb;
    src text;
BEGIN
    SET LOCAL sift.enable_agg=off;
    SET LOCAL sift.enable_scan=off;
    SET LOCAL sift.enable_col_scan=off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE exp_res AS ' || q INTO j;
    IF jsonb_path_exists(j, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name"=="facts_col")') THEN
        RAISE EXCEPTION '%: reference plan was accelerated', label;
    END IF;

    SET LOCAL sift.enable_agg=on;
    SET LOCAL sift.enable_scan=on;
    SET LOCAL sift.enable_col_scan=on;
    IF current_setting('server_version_num')::int >= 180000 THEN
        EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON, SIFT) CREATE TEMP TABLE got_res AS ' || q INTO j;
    ELSE
        EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got_res AS ' || q INTO j;
    END IF;
    IF NOT EXISTS(TABLE exp_res) OR
       EXISTS((TABLE exp_res EXCEPT ALL TABLE got_res) UNION ALL (TABLE got_res EXCEPT ALL TABLE exp_res)) THEN
        RAISE EXCEPTION '%: result mismatch against normal plan', label;
    END IF;

    p := j #> '{0,Plan}';
    c := p #> '{Sift,Derived Coverage}';
    src := coalesce(c ->> 'Planned Source', 'base');
    IF src IS DISTINCT FROM expected_idx THEN
        RAISE EXCEPTION '%: expected preagg %, got % (reason=%)',
            label, expected_idx, src, c ->> 'Fallback Reason';
    END IF;

    DROP TABLE exp_res, got_res;
END $$;

-- Day-grain map preagg with full coverage and lookup join on ents.
CALL pg_temp.check_map_choice(
    'day_grain',
    'preagg_day',
    $q$
    SELECT f.d,
           m.key AS k,
           round(avg(m.value::float8)::numeric, 6) AS avg_val,
           count(DISTINCT f.id) AS cnt_id
    FROM facts f
    JOIN ents e ON e.ent_id = f.ent_id
    CROSS JOIN LATERAL jsonb_each_text(f.doc) m
    WHERE e.tag = 1
      AND f.d BETWEEN date '2025-01-01' AND date '2025-01-30'
    GROUP BY 1, 2
    ORDER BY 1, 2
    $q$
);

-- Attrs-keyed map preagg with full coverage and lookup join on ents.
CALL pg_temp.check_map_choice(
    'attrs_keyed',
    'preagg_attrs',
    $q$
    SELECT f.tag,
           m.key AS k,
           round(avg(m.value::float8)::numeric, 6) AS avg_val,
           count(DISTINCT f.id) AS cnt_id
    FROM facts f
    JOIN ents e ON e.ent_id = f.ent_id
    CROSS JOIN LATERAL jsonb_each_text(f.doc) m
    WHERE e.tag = 1
      AND f.d BETWEEN date '2025-01-01' AND date '2025-01-30'
    GROUP BY 1, 2
    ORDER BY 1, 2
    $q$
);

SELECT 'ok' AS status;
DROP TABLE ents, facts CASCADE;
DROP EXTENSION pg_sift;
