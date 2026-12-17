\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET TimeZone = 'UTC';

CREATE TABLE grp (item_id int, grp_id int, PRIMARY KEY (item_id, grp_id));
CREATE INDEX grp_journal ON grp USING sift_col (item_id, grp_id) WITH (track_changes = 'ctid');
CREATE TABLE fact (id int PRIMARY KEY, item_id int, ts date, score int, meta jsonb);
INSERT INTO grp SELECT i, 1 + i % 2 FROM generate_series(1, 12) i;
INSERT INTO fact
SELECT i, 1 + i % 12, DATE '2025-01-01' + i % 85, i,
       jsonb_build_object('k1', (i % 25 - 12) + 0.25, 'm' || lpad((i % 32)::text, 2, '0'), i % 13 + 0.5)
       || CASE WHEN i % 3 <> 0 THEN jsonb_build_object('k2', i % 15 + 0.5) ELSE '{}'::jsonb END
       || CASE WHEN i = 1 THEN '{"a0":1.25}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(1, 3600) i;
ANALYZE fact, grp;

CREATE FUNCTION check_scope(q text, source text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE p text; plan text := ''; a text; b text;
BEGIN
    SET LOCAL sift.enable_agg = on;
    FOR p IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
        plan := plan || p;
    END LOOP;
    EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO a;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO b;
    RETURN a IS NOT DISTINCT FROM b AND CASE source
        WHEN 'stored' THEN plan LIKE '%Custom Scan (Sift Scope Summary)%Scope Source: Stored summary%'
        WHEN 'current' THEN plan LIKE '%Custom Scan (Sift Scope Summary)%Scope Source: Stored summary%Summary Coverage: Current%'
        WHEN 'overlay' THEN plan LIKE '%Scope Source: Stored summary%Summary Coverage: Corrected with changes%'
        WHEN 'join' THEN plan LIKE '%Custom Scan (Sift Scope Summary)%Scope Source: Join%'
        ELSE plan NOT LIKE '%Custom Scan (Sift Scope Summary)%' END;
END $$;

\set aggs 'avg((meta->>''k1'')::float8), sum((meta->>''k1'')::float8), min((meta->>''k1'')::float8), max((meta->>''k1'')::float8), count((meta->>''k1'')::float8), sum((meta->>''k2'')::float8), count((meta->>''k2'')::float8), sum(score)'
\set from ' FROM fact JOIN grp USING (item_id) WHERE grp_id = 1'
\set whole 'SELECT ' :aggs :from
\set monthly 'SELECT date_trunc(''month'', ts), ' :aggs :from ' GROUP BY 1'
CREATE INDEX fact_scope ON fact USING sift_col (id, item_id, ts, score, meta)
WITH (key_order = 'item_id, ts', paths = 'meta.* float8', preagg = 'rollup(meta.*)',
      scope = 'grp_id: item_id -> grp(item_id, grp_id)', track_changes = 'ctid');
SELECT check_scope(:'whole', 'stored') AS explicit_whole, check_scope(:'monthly', 'stored') AS explicit_monthly;
SELECT check_scope('SELECT sum((meta->>''a0'')::float8)' || :'from', 'scan') AS rare_key;

INSERT INTO fact VALUES (3601, 2, '2025-02-02', 5, '{"k1":2.25,"k2":3.5}');
DELETE FROM fact WHERE id = 1;
SELECT check_scope(:'whole', 'overlay') AS added_and_deleted;
UPDATE grp SET grp_id = 1 WHERE item_id = 3;
SELECT check_scope(:'whole', 'overlay') AS pair_edit;
INSERT INTO fact SELECT i, 2, DATE '2025-02-02', 5, '{"a0":0.5}'::jsonb FROM generate_series(4001, 4300) i;
SELECT sift._test_f2_slab_flush('fact_scope', part_id, key_lo) AS flushed
FROM sift._test_f2_partitions('fact_scope') WHERE has_slab;
WITH l0 AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('fact_scope', 1, NULL) WHERE level = 0)
SELECT new_gen AS l1_gen FROM l0, sift._test_f2_compact('fact_scope', 1, NULL, l0.ids) \gset
SELECT done AS compacted FROM sift._test_f2_compact('fact_scope', 1, NULL, ARRAY[:l1_gen]::bigint[]);
SELECT sift._test_f2_scope_refresh('fact_scope', true) = 1 AS refreshed;
SELECT sift._test_f2_scope_info('fact_scope', 0) ~ 'refreshes=1/0/0 combined=0 ' AS in_place_rebuild;
SELECT check_scope(:'whole', 'stored') AS refreshed_whole, check_scope(:'monthly', 'stored') AS refreshed_monthly;
SELECT check_scope('SELECT sum((meta->>''a0'')::float8)' || :'from', 'scan') AS bindings_preserved;
DROP INDEX fact_scope;

CREATE INDEX fact_scope ON fact USING sift_col (id, item_id, ts, score, meta)
WITH (key_order = 'item_id, ts', paths = 'auto',
      scope = 'grp_id: item_id -> grp(item_id, grp_id)', track_changes = 'ctid');
SELECT 'paths=auto: meta.* float8' = ANY(reloptions) AS inferred_wildcard FROM pg_class WHERE oid = 'fact_scope'::regclass;
SELECT check_scope(:'whole', 'stored') AS auto_whole, check_scope(:'monthly', 'stored') AS auto_monthly;
SELECT check_scope('SELECT sum((meta->>''a0'')::float8)' || :'from', 'stored') AS rebuilt_bindings;

INSERT INTO fact VALUES (3602, 2, '2025-02-03', 5, '{"k1":"-4.25","k2":7.5}');
SELECT check_scope(:'whole', 'join') AS slab_exception;
VACUUM fact;
SELECT check_scope(:'whole', 'join') AS part_exception;
SELECT check_scope('SELECT sum(score)' || :'from', 'stored') AS plain_measure;

DROP INDEX fact_scope;
DELETE FROM fact WHERE id = 3602;
CREATE INDEX fact_scope ON fact USING sift_col (id, item_id, ts, score, meta)
WITH (key_order = 'item_id, ts', paths = 'meta.* float8', preagg = 'off',
      scope = 'grp_id: item_id -> grp(item_id, grp_id)', track_changes = 'ctid');
SELECT check_scope(:'whole', 'stored') AS dictionary_discovery;

DROP INDEX fact_scope;
CREATE INDEX fact_scope ON fact USING sift_col (id, item_id, ts, score, meta)
WITH (key_order = 'item_id, ts', paths = 'meta.* float4',
      scope = 'grp_id: item_id -> grp(item_id, grp_id)', track_changes = 'ctid');
SELECT check_scope('SELECT avg((meta->>''k1'')::real), count((meta->>''k1'')::real)' || :'from', 'stored') AS float4_map;

DROP TABLE fact, grp;

CREATE TABLE members (entity_id int, group_id int, PRIMARY KEY (entity_id, group_id))
WITH (autovacuum_enabled = false);
CREATE INDEX members_journal ON members USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');
CREATE TABLE sources (id int PRIMARY KEY, name text);
INSERT INTO sources VALUES (1, 'North'), (2, 'South'), (3, NULL);
CREATE TABLE entities (id int PRIMARY KEY, city text);
INSERT INTO entities VALUES (1, 'North'), (2, 'South'), (3, NULL), (4, 'North');
CREATE TABLE events (
    id int PRIMARY KEY, entity_id int NOT NULL, ts date NOT NULL,
    city_id int REFERENCES entities, source_id int REFERENCES sources, lang text, metrics jsonb
) WITH (autovacuum_enabled = false);
INSERT INTO members VALUES (1, 1), (2, 1), (3, 1), (4, 2), (6, 3), (7, 4);
INSERT INTO events
SELECT i, 1 + i % 4, DATE '2025-01-01' + i % 28, 1 + i % 4,
       CASE WHEN i % 5 <> 0 THEN 1 + i % 3 END,
       CASE i % 5 WHEN 0 THEN NULL WHEN 1 THEN 'unknown' WHEN 2 THEN 'en' ELSE 'fr' END,
       jsonb_build_object('score', 5 + i % 6)
       || CASE WHEN i % 3 = 0 THEN '{}'::jsonb ELSE jsonb_build_object('rating', 4 + i % 7) END
FROM generate_series(1, 3600) i;
INSERT INTO events (id, entity_id, ts, lang, metrics) VALUES
    (3701, 6, '2025-01-01', 'low', '{"score":5}'),
    (3702, 6, '2025-01-01', 'empty', '{}'),
    (3703, 7, '2025-01-01', 'empty', '{}');
VACUUM (FREEZE, ANALYZE) events, members, sources, entities;
CREATE INDEX events_scope ON events USING sift_col (id, entity_id, ts, city_id, source_id, lang, metrics)
WITH (key_order = 'entity_id, ts', paths = 'metrics.* float8', buckets = 'metrics.*: [6.0, 8.0]',
      scope = 'group_id: entity_id -> members(entity_id, group_id)', track_changes = 'ctid');

CREATE FUNCTION pg_temp.check_map_dims(coverage text) RETURNS TABLE (label text, ok bool) LANGUAGE sql AS $$
    SELECT label, check_scope(
        format('SELECT %s, m.k, count(*), avg((m.v #>> ''{}'')::float8), count(DISTINCT e.entity_id),
                       count(*) FILTER (WHERE (m.v #>> ''{}'')::float8 >= 8.0),
                       count(*) FILTER (WHERE (m.v #>> ''{}'')::float8 < 6.0)
                FROM events e JOIN members g USING (entity_id) %s CROSS JOIN LATERAL jsonb_each(e.metrics) m(k, v)
                WHERE g.group_id = 1 AND e.ts >= DATE ''2025-01-01'' AND e.ts < DATE ''2025-02-01''
                GROUP BY 1, 2', dim, joins), coverage)
    FROM (VALUES
        ('fact_jsonb', 'jsonb_build_object(''value'', e.lang)', ''),
        ('coalesce_collision', 'jsonb_build_object(''value'', coalesce(e.lang, ''unknown''))', ''),
        ('case_null_collision', 'CASE WHEN e.lang = ''en'' THEN jsonb_build_object(''value'', e.lang) END', ''),
        ('entity_city', 'jsonb_build_object(''value'', en.city)', 'LEFT JOIN entities en ON en.id = e.city_id'),
        ('source_label', 'jsonb_build_object(''id'', s.id, ''name'', s.name)', 'LEFT JOIN sources s ON s.id = e.source_id')
    ) AS dims(label, dim, joins)
    ORDER BY label
$$;

SELECT * FROM pg_temp.check_map_dims('current');
SET work_mem = '64kB';
SELECT check_scope($q$SELECT e.lang, m.k, count(*) FROM events e JOIN members g USING (entity_id)
    CROSS JOIN LATERAL jsonb_each(e.metrics) m(k,v) WHERE g.group_id = 1 GROUP BY 1,2$q$, 'current') AS sparse_map;
RESET work_mem;

SELECT label, check_scope($q$
    SELECT count(*), count(*) FILTER (WHERE (m.v #>> '{}')::float8 >= 8.0),
           sum(CASE WHEN (m.v #>> '{}')::float8 >= 8.0 THEN 1 ELSE 0 END)
    FROM events e JOIN members g USING (entity_id) CROSS JOIN LATERAL jsonb_each(e.metrics) m(k, v)
    WHERE g.group_id = $q$ || group_id || restriction, 'stored') AS ok
FROM (VALUES
    ('unmatched_dim', 1, ' AND e.lang = ''no_such_lang'''),
    ('empty_group', 999, ''),
    ('empty_group_with_dim', 999, ' AND e.lang = ''en'''),
    ('empty_maps', 4, ''),
    ('empty_maps_with_dim', 3, ' AND e.lang = ''empty'''),
    ('unmatched_bin', 3, ''),
    ('unmatched_bin_with_dim', 3, ' AND e.lang = ''low'''),
    ('matched_bin', 1, ' AND e.lang = ''en''')
) AS cases(label, group_id, restriction)
ORDER BY label;

\set map_labels 'SELECT coalesce(e.lang, ''none''), current_setting(''TimeZone'') || '':'' || m.k, count(*) FROM events e JOIN members g USING (entity_id) CROSS JOIN LATERAL jsonb_each(e.metrics) m(k, v) WHERE g.group_id = 1 GROUP BY 1, 2'
SET TimeZone = 'Asia/Tokyo';
PREPARE map_labels AS SELECT string_agg(x::text, '|' ORDER BY x::text) AS labels FROM (:map_labels) x;
EXECUTE map_labels \gset tokyo_
SET TimeZone = 'UTC';
EXECUTE map_labels \gset utc_
DEALLOCATE map_labels;
SET sift.enable_agg = off;
PREPARE pg_map_labels AS SELECT string_agg(x::text, '|' ORDER BY x::text) AS labels FROM (:map_labels) x;
EXECUTE pg_map_labels \gset pg_utc_
SET TimeZone = 'Asia/Tokyo';
EXECUTE pg_map_labels \gset pg_tokyo_
DEALLOCATE pg_map_labels;
RESET sift.enable_agg;
SET TimeZone = 'UTC';
SELECT :'tokyo_labels' = :'pg_tokyo_labels' AS tokyo_labels_match,
       :'utc_labels' = :'pg_utc_labels' AS utc_labels_match;

CREATE FUNCTION pg_temp.check_map_io(q text, setting text, initial text, changed text)
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE results text[] := '{}'; enabled text; result text;
BEGIN
    FOREACH enabled IN ARRAY ARRAY['off', 'on'] LOOP
        PERFORM set_config('sift.enable_agg', enabled, true);
        PERFORM set_config(setting, initial, true);
        EXECUTE 'PREPARE map_io AS SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x';
        EXECUTE 'EXECUTE map_io' INTO result;
        results := array_append(results, result);
        PERFORM set_config(setting, changed, true);
        EXECUTE 'EXECUTE map_io' INTO result;
        results := array_append(results, result);
        DEALLOCATE map_io;
    END LOOP;
    RETURN results[1] IS DISTINCT FROM results[2] AND results[1:2] IS NOT DISTINCT FROM results[3:4];
END $$;

\set map_from ' FROM events e JOIN members g USING (entity_id) CROSS JOIN LATERAL jsonb_each(e.metrics) m(k, v) WHERE g.group_id = 1'
SELECT label, pg_temp.check_map_io(query, setting, initial, changed) AS ok
FROM (VALUES
    ('bytea_where', 'bytea_output', 'hex', 'escape',
        'SELECT count(*)' || :'map_from' || $q$ AND (CASE WHEN m.k = 'score' THEN '\x4142'::bytea ELSE '\x4344'::bytea END)::text = 'AB'$q$),
    ('bytea_array', 'bytea_output', 'hex', 'escape',
        'SELECT count(*)' || :'map_from' || $q$ AND (ARRAY[CASE WHEN m.k = 'score' THEN '\x4142'::bytea END]::text[])[1] = 'AB'$q$),
    ('bytea_output_call', 'bytea_output', 'hex', 'escape',
        'SELECT count(*)' || :'map_from' || $q$ AND textin(byteaout(CASE WHEN m.k = 'score' THEN '\x4142'::bytea END)) = 'AB'$q$),
    ('bytea_group', 'bytea_output', 'hex', 'escape',
        $q$SELECT (CASE WHEN m.k IS NOT NULL THEN '\x4142'::bytea END)::text || ':' || m.k, count(*)$q$
        || :'map_from' || ' GROUP BY 1'),
    ('float_where', 'extra_float_digits', '1', '-5',
        'SELECT count(*)' || :'map_from' || $q$ AND (CASE WHEN m.k = 'score' THEN 1.2345678901234567::float8 END)::text = '1.23456789'$q$),
    ('float_group', 'extra_float_digits', '1', '-5',
        $q$SELECT (CASE WHEN m.k IS NOT NULL THEN 1.2345678901234567::float8 END)::text || ':' || m.k, count(*)$q$
        || :'map_from' || ' GROUP BY 1')
) AS cases(label, setting, initial, changed, query)
ORDER BY label;

SELECT check_scope('SELECT count(*)' || :'map_from' ||
           $q$ AND (CASE WHEN m.k = 'score' THEN 1 ELSE 2 END)::text = '1'$q$, 'stored') AS int_text_where,
       check_scope($q$SELECT (CASE WHEN m.k = 'score' THEN 1 ELSE 2 END)::text::varchar, count(*)$q$
           || :'map_from' || ' GROUP BY 1', 'stored') AS int_text_group;

SELECT check_scope($q$
    SELECT jsonb_build_object(e.lang, 'value'), m.k, count(*)
    FROM events e JOIN members g USING (entity_id) CROSS JOIN LATERAL jsonb_each(e.metrics) m(k, v)
    WHERE g.group_id = 1 AND e.lang IS NOT NULL
    GROUP BY 1, 2
$q$, 'scan') AS raising_label_refused;

DELETE FROM events WHERE id BETWEEN 1 AND 20 OR (entity_id = 1 AND lang = 'en');
UPDATE events SET lang = 'unknown', source_id = NULL, metrics = '{"score":9,"rating":4}' WHERE id BETWEEN 21 AND 40;
INSERT INTO events VALUES
    (3601, 4, '2025-01-03', 4, 1, NULL, '{"score":5,"rating":8}'),
    (3602, 5, '2025-01-03', 1, NULL, 'fr', '{"rating":8}');
INSERT INTO members VALUES (4, 1), (5, 1);
SELECT * FROM pg_temp.check_map_dims('overlay');

DROP FUNCTION pg_temp.check_map_dims(text);
DROP FUNCTION check_scope(text, text);
DROP TABLE events, members, sources, entities;
SELECT count(*) = 1 AND bool_and(backend_visits > 0) AS visited FROM sift._test_phases()
WHERE phase_id = 'agg.scope.map' AND unit = 'count' AND resource_id IN ('scope_map_dim_emit.visits');
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
