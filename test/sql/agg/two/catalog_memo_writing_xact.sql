-- The catalog memos of a statement (trigger state of a journal, journals and legs of a scope, lookup map specs) are kept in a
-- transaction that holds an XID: a three-arm two-level aggregate reads no more catalog blocks there than without an XID.
-- The transaction's own DDL, a rolled-back savepoint and a rolled-back transaction are still seen by the next statement.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA two_memo_xid;
SET search_path = two_memo_xid, public;

CREATE TABLE entities(id int PRIMARY KEY, region text NOT NULL, kind text NOT NULL);
INSERT INTO entities SELECT i, 'r' || (i % 4), 'k' || (i % 3) FROM generate_series(1, 32) i;

CREATE TABLE members(group_id int NOT NULL, entity_id int NOT NULL, PRIMARY KEY (group_id, entity_id));
INSERT INTO members SELECT 1, i FROM generate_series(1, 12) i;

CREATE TABLE rules(id int PRIMARY KEY, kind text NOT NULL, tag text NOT NULL, code text NOT NULL, label text, band text);
INSERT INTO rules
SELECT row_number() OVER (), k, t, c, 'L_' || t, 'B_' || c
FROM unnest(ARRAY['k0', 'k1', 'k2']) k
CROSS JOIN unnest(ARRAY['t1', 't2', 't3', 't4']) t
CROSS JOIN unnest(ARRAY['c1', 'c2']) c;
CREATE UNIQUE INDEX rules_lookup ON rules(kind, tag, code);

CREATE TABLE facts(id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb NOT NULL);
INSERT INTO facts
SELECT i, 1 + ((i - 1) / 1024), date '2025-01-01' + ((i * 7) % 180),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('tag', 't' || (1 + (i % 4)), 'code', 'c' || (1 + (i % 2)), 'val', (1 + (i % 9))::float8),
         jsonb_build_object('tag', 't' || (1 + ((i + 1) % 4)), 'code', 'c' || (1 + ((i + 1) % 2)), 'val', (1 + ((i + 3) % 9))::float8)))
       || CASE WHEN i % 4096 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) entities, members, rules, facts;

CREATE INDEX entities_log ON entities USING sift_col(id, region, kind) WITH (track_changes = 'id');
CREATE INDEX rules_log ON rules USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX facts_col ON facts USING sift_col(id, entity_id, event_date, doc)
WITH (key_order = 'entity_id, event_date', preagg = 'off',
      paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, val float8}');
CREATE INDEX facts_scope ON facts USING sift_scope(entity_id, event_date)
WITH (base = 'facts_col', pairs = 'members(entity_id, group_id) using members_pkey');
CREATE INDEX facts_monthly ON facts USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
WITH (base = facts_col, unnest = 'doc.items', dims = 'label, band', measures = 'avg(val), count(val), per_fact', granularity = part,
      list_lookup = 'entity_id -> entities(id, kind) | rules(kind, tag=tag, code=code) -> (label, band) where label IS NOT NULL bypass doc.fixed');
ANALYZE facts;

CREATE FUNCTION month_cells(arms int) RETURNS text LANGUAGE sql IMMUTABLE AS $f$
SELECT format($q$
WITH chosen AS MATERIALIZED (
  SELECT e.id AS entity_id, e.kind FROM entities e
  WHERE e.id IN (SELECT entity_id FROM members WHERE group_id = 1) AND e.region IN ('r0', 'r1')
),
active AS (
  SELECT f.id, f.entity_id, c.kind, f.doc, 'w1'::text AS slot
  FROM facts f JOIN chosen c ON c.entity_id = f.entity_id WHERE f.event_date BETWEEN '2025-02-01' AND '2025-02-28'
  UNION ALL
  SELECT f.id, f.entity_id, c.kind, f.doc, 'w2'::text AS slot
  FROM facts f JOIN chosen c ON c.entity_id = f.entity_id WHERE f.event_date BETWEEN '2025-03-01' AND '2025-03-31'
),
expanded AS (
  SELECT a.id, a.entity_id, a.slot,
         CASE WHEN jsonb_exists(a.doc, 'fixed') THEN it.tag ELSE r.label END AS label,
         CASE WHEN jsonb_exists(a.doc, 'fixed') THEN it.code ELSE r.band END AS band, it.val
  FROM active a
  CROSS JOIN LATERAL (SELECT tag, code, val FROM jsonb_to_recordset(a.doc['items']) AS it(tag text, code text, val float8)
                      WHERE val IS NOT NULL) it
  LEFT JOIN LATERAL (SELECT m.label, m.band FROM rules m
                     WHERE m.label IS NOT NULL AND m.kind = a.kind AND m.tag = it.tag AND m.code = it.code
                       AND NOT jsonb_exists(a.doc, 'fixed') LIMIT 1) r ON true
),
cells AS (
  SELECT id, entity_id, slot, label, band, avg(val) AS v, count(id) AS n FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5
  %s
)
SELECT slot, label, band, round(avg(v)::numeric, 6) AS avg_v, sum(n) AS sn, count(DISTINCT id) AS nf, count(DISTINCT entity_id) AS ne
FROM cells GROUP BY 1, 2, 3 ORDER BY 1, 2 NULLS LAST, 3 NULLS LAST
$q$, CASE WHEN arms = 3 THEN $a$
  UNION ALL
  SELECT id, entity_id, slot, label, NULL::text, avg(val), count(id) FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4
  UNION ALL
  SELECT id, entity_id, slot, NULL::text, NULL::text, avg(val), count(id) FROM expanded GROUP BY 1, 2, 3
$a$ ELSE '' END);
$f$;


-- blocks the statement q fetches, plan and run included, of the catalogs the memos scan without a syscache (and pg_opclass)
CREATE FUNCTION catalog_fetched(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
  cats oid[] := ARRAY(SELECT oid FROM pg_class WHERE relnamespace = 'pg_catalog'::regnamespace AND relkind IN ('r', 'i')
                        AND relname ~ '^pg_(trigger|depend|description|inherits|opclass)');
  before bigint;
BEGIN
  SELECT sum(pg_stat_get_xact_blocks_fetched(c)) INTO before FROM unnest(cats) c;
  EXECUTE q;
  RETURN (SELECT sum(pg_stat_get_xact_blocks_fetched(c)) FROM unnest(cats) c) - before;
END $$;

CREATE FUNCTION same_answer(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  diff bigint;
BEGIN
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'CREATE TEMP TABLE pg_answer AS ' || q;
  PERFORM set_config('sift.enable_agg', 'on', true);
  EXECUTE 'CREATE TEMP TABLE sift_answer AS ' || q;
  SELECT count(*) INTO diff FROM ((TABLE pg_answer EXCEPT ALL TABLE sift_answer) UNION ALL (TABLE sift_answer EXCEPT ALL TABLE pg_answer)) d;
  DROP TABLE pg_answer, sift_answer;
  RETURN diff = 0;
END $$;

SELECT same_answer(month_cells(3)) AS three_arms_same;

-- warm the per-backend caches; then a run in a transaction that holds an XID reads no more catalog blocks than one without
SELECT catalog_fetched(month_cells(3)) >= 0 AS warm;
SELECT catalog_fetched(month_cells(3)) AS steady \gset
BEGIN;
CREATE TEMP TABLE xid_holder(i int);
INSERT INTO xid_holder VALUES (1);
SELECT catalog_fetched(month_cells(3)) >= 0 AS first_run;
SELECT catalog_fetched(month_cells(3)) <= :steady AS memos_kept_with_xid;
ROLLBACK;

-- the transaction's own DDL is seen by its next statement
BEGIN;
SELECT same_answer(month_cells(3)) AS before_ddl;
ALTER TABLE entities DISABLE TRIGGER USER;
UPDATE entities SET kind = 'k' || ((id + 1) % 3) WHERE id <= 6;
SELECT same_answer(month_cells(3)) AS untracked_update_seen;
ALTER TABLE entities ENABLE TRIGGER USER;
SELECT same_answer(month_cells(3)) AS triggers_back_seen;
DROP INDEX facts_monthly;
SELECT same_answer(month_cells(3)) AS preagg_drop_seen;
DROP INDEX entities_log;
UPDATE entities SET region = 'r9' WHERE id = 1;
SELECT same_answer(month_cells(3)) AS journal_drop_seen;
DROP INDEX facts_scope;
DELETE FROM members WHERE entity_id = 2;
SELECT same_answer(month_cells(3)) AS scope_drop_seen;
ROLLBACK;
SELECT same_answer(month_cells(3)) AS rollback_seen;

-- a rolled-back savepoint takes its DDL with it, the command id goes on
BEGIN;
SELECT same_answer(month_cells(3)) AS warm_in_xact;
SAVEPOINT s;
DROP INDEX facts_monthly, entities_log;
SELECT same_answer(month_cells(3)) AS dropped_in_savepoint;
ROLLBACK TO SAVEPOINT s;
UPDATE entities SET kind = 'k' || ((id + 2) % 3) WHERE id BETWEEN 3 AND 9;
SELECT same_answer(month_cells(3)) AS journal_back_after_rollback_to;
SAVEPOINT t;
ALTER TABLE entities DISABLE TRIGGER USER;
ROLLBACK TO SAVEPOINT t;
UPDATE entities SET region = 'r0' WHERE id BETWEEN 1 AND 4;
SELECT same_answer(month_cells(3)) AS triggers_back_after_rollback_to;
ROLLBACK;

-- a procedure that writes before every query keeps the answers
CREATE PROCEDURE write_then_query(INOUT ok boolean) LANGUAGE plpgsql AS $$
BEGIN
  CREATE TEMP TABLE proc_log(i int);
  ok := true;
  FOR i IN 1..3 LOOP
    INSERT INTO proc_log VALUES (i);
    UPDATE entities SET kind = 'k' || ((id + i) % 3) WHERE id = i;
    ok := ok AND same_answer(month_cells(3));
  END LOOP;
  DROP TABLE proc_log;
END $$;
BEGIN;
CALL write_then_query(NULL);
ROLLBACK;

RESET search_path;
DROP SCHEMA two_memo_xid CASCADE;
