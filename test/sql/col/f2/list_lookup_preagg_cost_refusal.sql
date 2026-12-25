-- list_lookup sift_preagg shares the partial-predicate gate (slug 'predicate')
-- and price_matched_cube pricing with map sift_preagg.

\set ON_ERROR_STOP on
SET client_min_messages = warning;

DROP SCHEMA IF EXISTS list_lookup_preagg_cost_refusal CASCADE;
CREATE SCHEMA list_lookup_preagg_cost_refusal;
SET search_path = list_lookup_preagg_cost_refusal, public;

CREATE TABLE ents (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO ents SELECT g, 'k' || ((g % 5) + 1) FROM generate_series(1, 50) g;
CREATE INDEX idx_ents_col ON ents USING sift_col (id, kind);
ANALYZE ents;

CREATE TABLE dims (id serial PRIMARY KEY, kind text NOT NULL, k1 text NOT NULL, mapped text NOT NULL);
INSERT INTO dims (kind, k1, mapped)
SELECT 'k' || k, 'a' || j, 'm' || (j % 4)
FROM generate_series(1, 5) k, generate_series(1, 10) j;
CREATE INDEX idx_dims_col ON dims USING sift_col (id, kind, k1, mapped);
ANALYZE dims;

CREATE TABLE facts (
    id int PRIMARY KEY,
    ent_id int NOT NULL,
    tag int NOT NULL,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT g,
       (g % 50) + 1,
       g % 3,
       jsonb_build_object(
           'm', jsonb_build_object('a' || ((g % 10) + 1), (g % 100)::int),
           'items', jsonb_build_array(jsonb_build_object('k1', 'a' || ((g % 10) + 1), 'val', (g % 100)::int))
       )
FROM generate_series(1, 12000) g;
CREATE INDEX idx_facts_col ON facts USING sift_col (ent_id, tag, doc)
  WITH (paths = 'doc.m.* int4, doc.items[]{k1 text, val int4}');
ANALYZE facts;

CREATE INDEX pa_map ON facts USING sift_preagg (ent_id)
  WITH (base = 'idx_facts_col', unnest = 'doc.m.*', measures = 'sum(value), count(value)', granularity = 'granule')
  WHERE tag = 1;
SELECT count(*) FROM sift.maintain('list_lookup_preagg_cost_refusal.pa_map');

CREATE INDEX pa_list ON facts USING sift_preagg (ent_id)
  WITH (base = 'idx_facts_col', unnest = 'doc.items',
        dims = 'mapped', measures = 'sum(val), count(val), per_fact',
        list_lookup = 'ent_id -> list_lookup_preagg_cost_refusal.ents(id, kind) | list_lookup_preagg_cost_refusal.dims(kind, k1=k1) -> (mapped)',
        granularity = 'granule')
  WHERE tag = 1;
SELECT count(*) FROM sift.maintain('list_lookup_preagg_cost_refusal.pa_list');

-- Bidirectional EXCEPT ALL parity for both paths against plain PostgreSQL
CREATE TEMP TABLE res_map_sift AS
SELECT e.key, sum((e.value)::int) AS s
FROM list_lookup_preagg_cost_refusal.facts f, LATERAL jsonb_each_text(f.doc->'m') e
WHERE f.tag = 1
GROUP BY e.key;

CREATE TEMP TABLE res_list_sift AS
SELECT d.mapped, count(*) AS c
FROM list_lookup_preagg_cost_refusal.facts f
JOIN list_lookup_preagg_cost_refusal.ents en ON en.id = f.ent_id
CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, val int)
JOIN list_lookup_preagg_cost_refusal.dims d ON d.kind = en.kind AND d.k1 = it.k1
WHERE f.tag = 1
GROUP BY d.mapped;

SET sift.enable_agg = off;
CREATE TEMP TABLE res_map_pg AS
SELECT e.key, sum((e.value)::int) AS s
FROM list_lookup_preagg_cost_refusal.facts f, LATERAL jsonb_each_text(f.doc->'m') e
WHERE f.tag = 1
GROUP BY e.key;

CREATE TEMP TABLE res_list_pg AS
SELECT d.mapped, count(*) AS c
FROM list_lookup_preagg_cost_refusal.facts f
JOIN list_lookup_preagg_cost_refusal.ents en ON en.id = f.ent_id
CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, val int)
JOIN list_lookup_preagg_cost_refusal.dims d ON d.kind = en.kind AND d.k1 = it.k1
WHERE f.tag = 1
GROUP BY d.mapped;
RESET sift.enable_agg;

DO $$
DECLARE
    d1 int; d2 int; d3 int; d4 int;
BEGIN
    SELECT count(*) INTO d1 FROM (SELECT * FROM res_map_sift  EXCEPT ALL SELECT * FROM res_map_pg) x;
    SELECT count(*) INTO d2 FROM (SELECT * FROM res_map_pg    EXCEPT ALL SELECT * FROM res_map_sift) x;
    SELECT count(*) INTO d3 FROM (SELECT * FROM res_list_sift EXCEPT ALL SELECT * FROM res_list_pg) x;
    SELECT count(*) INTO d4 FROM (SELECT * FROM res_list_pg   EXCEPT ALL SELECT * FROM res_list_sift) x;
    IF d1 <> 0 OR d2 <> 0 OR d3 <> 0 OR d4 <> 0 THEN
        RAISE EXCEPTION 'PARITY FAILURE: map=(%,%), list=(%,%)', d1, d2, d3, d4;
    END IF;
END $$;

-- Shared predicate refusal slug and real cube pricing on both paths
DO $body$
DECLARE
    map_slug text;
    list_slug text;
    map_scan double precision;
    map_norm double precision;
    list_scan double precision;
    list_norm double precision;
BEGIN
    SELECT slug INTO map_slug
    FROM sift.explain_why($$
        SELECT e.key, sum((e.value)::int)
        FROM list_lookup_preagg_cost_refusal.facts f, LATERAL jsonb_each_text(f.doc->'m') e
        WHERE f.tag = 2
        GROUP BY e.key
    $$)
    WHERE arm = 'sift_preagg' AND candidate_index = 'pa_map';

    SELECT slug INTO list_slug
    FROM sift.explain_why($$
        SELECT d.mapped, count(*)
        FROM list_lookup_preagg_cost_refusal.facts f
        JOIN list_lookup_preagg_cost_refusal.ents en ON en.id = f.ent_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, val int)
        JOIN list_lookup_preagg_cost_refusal.dims d ON d.kind = en.kind AND d.k1 = it.k1
        WHERE f.tag = 2
        GROUP BY d.mapped
    $$)
    WHERE arm = 'sift_preagg' AND candidate_index = 'pa_list';

    SELECT scan_cost, normal_cost INTO map_scan, map_norm
    FROM sift.explain_why($$
        SELECT e.key, sum((e.value)::int)
        FROM list_lookup_preagg_cost_refusal.facts f, LATERAL jsonb_each_text(f.doc->'m') e
        WHERE f.tag = 1
        GROUP BY e.key
    $$)
    WHERE arm = 'sift_preagg' AND candidate_index = 'pa_map';

    SELECT scan_cost, normal_cost INTO list_scan, list_norm
    FROM sift.explain_why($$
        SELECT d.mapped, count(*)
        FROM list_lookup_preagg_cost_refusal.facts f
        JOIN list_lookup_preagg_cost_refusal.ents en ON en.id = f.ent_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(k1 text, val int)
        JOIN list_lookup_preagg_cost_refusal.dims d ON d.kind = en.kind AND d.k1 = it.k1
        WHERE f.tag = 1
        GROUP BY d.mapped
    $$)
    WHERE arm = 'sift_preagg' AND candidate_index = 'pa_list';

    IF map_slug IS DISTINCT FROM 'predicate' OR NOT (map_scan < map_norm) THEN
        RAISE EXCEPTION 'map mismatch: slug=%, scan=%, norm=%', map_slug, map_scan, map_norm;
    END IF;
    IF list_slug IS DISTINCT FROM 'predicate' OR NOT (list_scan < list_norm) THEN
        RAISE EXCEPTION 'list mismatch: slug=%, scan=%, norm=%', list_slug, list_scan, list_norm;
    END IF;
END $body$;

DROP TABLE res_map_sift, res_list_sift, res_map_pg, res_list_pg;
DROP SCHEMA list_lookup_preagg_cost_refusal CASCADE;
