-- Conditions that a scope summary has no keys for reach the rows of a two-level aggregate.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET TimeZone = 'UTC';

CREATE TABLE groups (group_id int NOT NULL, member_id int NOT NULL, removed_at timestamp);
CREATE UNIQUE INDEX groups_active_idx ON groups (group_id, member_id) WHERE removed_at IS NULL;
CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    event_date date NOT NULL,
    channel int,
    kind text,
    removed_at timestamp,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO groups SELECT CASE WHEN g <= 30 THEN 10 ELSE 20 END, g FROM generate_series(1, 60) g;
INSERT INTO facts
SELECT g, 1 + g % 60, DATE '2025-10-01' + g % 76, nullif(g % 5, 4), 'k' || g % 4, NULL,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('score', 5.0 + g % 8 * 0.5), jsonb_build_object('score', 6.0 + g % 4 * 0.5)))
FROM generate_series(1, 3000) g;
CREATE INDEX facts_col ON facts USING sift_col (id, member_id, event_date, channel, kind, removed_at, doc)
WITH (key_order = 'member_id, event_date', paths = 'doc.items[]{score float8}', preagg = basic);
CREATE INDEX facts_scope ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_col,
    dims = 'channel, kind',
    pairs = 'groups(member_id, group_id) using groups_active_idx',
    measures = 'doc.items[].score: [6.0, 8.0]'
) WHERE removed_at IS NULL;
VACUUM (FREEZE, ANALYZE) groups, facts;

CREATE FUNCTION two_level(condition text) RETURNS text LANGUAGE sql AS $f$
    SELECT format($q$
        SELECT avg(score) AS score, sum(items) AS items, count(*) AS n
        FROM (
            SELECT f.id, f.member_id, f.channel, avg(it.score) AS score, count(*) AS items
            FROM facts f
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS it(score float)
            WHERE it.score IS NOT NULL AND f.removed_at IS NULL
              AND f.event_date BETWEEN '2025-10-05' AND '2025-12-01'
              AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
              AND %s
            GROUP BY f.id, f.member_id, f.channel
        ) x $q$, condition)
$f$;

CREATE FUNCTION answers(condition text, OUT stored bool, OUT items numeric, OUT same bool) LANGUAGE plpgsql AS $f$
DECLARE
    q text := two_level(condition);
    plan jsonb;
    got record;
    want record;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO plan;
    stored := plan::text LIKE '%"Scope Source": "Stored summary"%';
    EXECUTE q INTO got;
    PERFORM set_config('sift.enable_agg', 'off', true), set_config('sift.enable_scan', 'off', true),
            set_config('sift.enable_col_scan', 'off', true);
    EXECUTE q INTO want;
    PERFORM set_config('sift.enable_agg', 'on', true), set_config('sift.enable_scan', 'on', true),
            set_config('sift.enable_col_scan', 'on', true);
    items := want.items;
    same := got.items = want.items AND got.n = want.n AND abs(got.score - want.score) < 1e-9;
END $f$;

-- The summary answers these.
SELECT condition, a.* FROM unnest(ARRAY[
    'f.channel = 2', 'f.channel IN (1, 2)', 'f.channel IS NULL', $$f.kind = 'k1'$$, $$f.kind IN ('k1', 'k9')$$
]) WITH ORDINALITY c(condition, i), answers(condition) a ORDER BY i;

-- The rows answer these.
SELECT condition, a.same, a.items FROM unnest(ARRAY[
    'f.channel NOT IN (1, 2)', $$f.kind NOT IN ('k1', 'k2')$$, $$f.kind LIKE 'k1%'$$,
    $$f.channel NOT IN (1, 2) AND f.event_date <> '2025-11-01'$$, $$f.channel = 2 AND f.kind NOT IN ('k1', 'k2')$$
]) WITH ORDINALITY c(condition, i), answers(condition) a ORDER BY i;

DROP TABLE facts, groups;
DROP FUNCTION answers(text), two_level(text);
DROP EXTENSION pg_sift_test, pg_sift;
