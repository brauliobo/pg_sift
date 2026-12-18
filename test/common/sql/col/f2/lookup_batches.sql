CREATE FUNCTION pg_temp.refresh(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
    LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
CREATE TABLE entities(id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE links(id int PRIMARY KEY, kind text, tag text, code text, label text, band text, active boolean);
CREATE INDEX entity_log ON entities USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX mapping_log ON links USING sift_col(id) WITH (track_changes = 'id');
CREATE UNIQUE INDEX by_kind ON links(kind, tag, code);
INSERT INTO entities SELECT i, 'e' || i FROM generate_series(1, :n + 1) i;
INSERT INTO links
SELECT i * 100 + j, 'e' || i, 't' || j, 'a', 'v' || j, 'b' || i, true
FROM generate_series(1, :n + 1) i, generate_series(0, :width - 1) j;
CREATE TABLE facts(id int PRIMARY KEY, entity int NOT NULL, day date, doc jsonb NOT NULL);
INSERT INTO facts
SELECT (i - 1) * 128 + j, i, DATE '2025-01-01' + (i - 1), jsonb_build_object('items', jsonb_build_array(
    jsonb_build_object('tag', 't' || j % w, 'code', 'a', 'flag', CASE WHEN j % 2 = 0 THEN 'x' ELSE 'y' END,
                       'score', j % 10),
    jsonb_build_object('tag', 't' || (j + 1) % w, 'code', 'a', 'flag', 'x', 'score', j % 7)))
    || CASE WHEN j % 13 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, :n) i, generate_series(1, 128) j,
     LATERAL (SELECT CASE WHEN i = 1 THEN 16 ELSE :width END w) v;
VACUUM (FREEZE, ANALYZE) facts, entities, links;
CREATE INDEX facts_col ON facts USING sift_col(day, entity, id, doc)
    WITH (key_order = 'entity, day', time_slice = :'slice', preagg = 'off',
          paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, score float8}');
CREATE INDEX totals ON facts USING sift_preagg(entity)
    WITH (unnest = 'doc.items', dims = 'label, band', element_enum = 'flag',
          measures = 'avg(score), count(score), buckets(score, 6, 8), per_fact',
          granularity = 'granule', refresh = 'manual',
          list_lookup = 'entity -> entities(id, kind) | links(kind, tag=tag, code=code) -> (label, band)
                         where active AND label IS NOT NULL bypass doc.fixed');
SELECT $$WITH items AS NOT MATERIALIZED (
 SELECT f.id,f.entity,m.tag,m.code,m.score
 FROM facts f JOIN entities e ON e.id=f.entity
 JOIN LATERAL (
 SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN i.tag ELSE l.label END AS tag,
 CASE WHEN jsonb_exists(f.doc,'fixed') THEN i.code ELSE l.band END AS code,i.score
 FROM LATERAL (SELECT tag,code,flag,score FROM jsonb_to_recordset(f.doc->'items')
 AS t(tag text,code text,flag text,score float8) WHERE t.score IS NOT NULL) i
 LEFT JOIN LATERAL (SELECT label,band FROM links
 WHERE active AND label IS NOT NULL AND links.kind=e.kind AND links.tag=i.tag AND links.code=i.code
 AND NOT jsonb_exists(f.doc,'fixed') LIMIT 1) l ON true) m ON true
 WHERE m.tag IS NOT NULL)
 SELECT a.entity,a.tag,a.code,round(avg(a.score)::numeric,6),count(DISTINCT a.id) FROM
 (SELECT id,entity,tag,code,avg(score) AS score FROM items GROUP BY 1,2,3,4) a GROUP BY 1,2,3$$ q \gset
