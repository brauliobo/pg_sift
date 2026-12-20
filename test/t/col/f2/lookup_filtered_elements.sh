#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

plan 4
node_init filtered 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.maintenance_naptime = 200
sift.max_maint_workers = 2
log_min_messages = debug1
log_line_prefix = '%b [%p] '
max_parallel_maintenance_workers = 2"
node_start filtered || bail "start failed"

sql filtered <<'SQL' || bail "build lookup indexes"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
CREATE TABLE parents (id int PRIMARY KEY, kind text);
INSERT INTO parents VALUES (1, 'a');
CREATE TABLE rules (id int PRIMARY KEY, kind text, tag text, code text, label text, band text, ids int[]);
INSERT INTO rules VALUES (1, 'a', 't', 'c', 'first', 'low');
CREATE INDEX rules_key ON rules (kind, tag, code);
CREATE TABLE facts (id int PRIMARY KEY, parent_id int, day date, doc jsonb, deleted_at timestamp)
  WITH (parallel_workers = 2);
INSERT INTO facts
SELECT i, 1, date '2025-01-01' + i / 128,
       CASE WHEN i % 4 = 0 THEN '{"items":[{"tag":"t","code":"c","score":7,"flag":"x"}]}'::jsonb
            ELSE '{"items":[]}' END ||
       CASE WHEN i % 8 = 0 THEN '{"mapped":true}'::jsonb ELSE '{}' END
FROM generate_series(0, 2047) i;
VACUUM (FREEZE, ANALYZE) parents, rules, facts;
CREATE INDEX parents_log ON parents USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX rules_log ON rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX facts_col ON facts USING sift_col (id, parent_id, day, doc, deleted_at)
  WITH (key_order = 'parent_id, day', time_slice = '1 day', preagg = 'off',
        paths = 'doc.mapped astext, doc.items[]{tag astext, code astext, score float8, flag astext}');
SELECT $$parent_id -> parents(id, kind) | rules(kind, tag=tag, code=code) -> (label, band)
  where COALESCE(ids, '{}'::int[]) = '{}'::int[] AND label IS NOT NULL bypass doc.mapped$$ AS lookup \gset
CREATE INDEX CONCURRENTLY daily ON facts USING sift_preagg (parent_id, day)
  WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label, band', granularity = 'granule',
        measures = 'avg(score), count(score), buckets(score, 6.0, 8.0), per_fact', element_enum = 'flag',
        list_lookup = :'lookup', refresh = 'manual') WHERE deleted_at IS NULL;
CREATE INDEX CONCURRENTLY monthly ON facts USING sift_preagg (parent_id, date_trunc('month', day::timestamp))
  WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label, band', granularity = 'part',
        measures = 'avg(score), count(score), buckets(score, 6.0, 8.0), per_fact', element_enum = 'flag',
        list_lookup = :'lookup', refresh = 'async', refresh_delay = 0) WHERE deleted_at IS NULL;
SQL

sess_open filtered writer
sess_say writer "\set ON_ERROR_STOP on"
sess_say writer "SELECT sift._test_maint_workers_hold(2);"
sess_wait writer '^2$' || bail "reserve both maintenance workers"
sess_say writer "BEGIN; UPDATE facts SET deleted_at = '2025-02-01' WHERE id % 4 = 0 AND id >= 128; \echo changed"
sess_wait writer changed || bail "stage fact changes"
sql filtered "UPDATE parents SET kind = 'b'" "INSERT INTO rules VALUES (2, 'b', 't', 'c', 'second', 'high')" ||
	bail "change both lookup hops"
sess_say writer "COMMIT; SELECT sift._test_maint_workers_hold(0);"
sess_close writer || bail "commit fact changes"

refreshed="SELECT last_ok IS NOT NULL OR failures_total > 0 FROM sift.worker_history('monthly')"
wait_for "sql filtered \"$refreshed\" | grep -qx t" 30 || bail "wait for the first background refresh"
check "the monthly refresh launches parallel workers" grep -Eq \
	'^sift maintenance .*building sift_preagg index "monthly" with [1-9][0-9]* parallel workers' "$(dir filtered)/postgres.log"
[[ $(sql filtered "SELECT failures_total FROM sift.worker_history('monthly')") == 0 ]] || bail "refresh filtered lists"
out=$(sql filtered "SELECT status FROM sift.maintain('daily')" \
	"SELECT count(*) FROM sift.check('monthly')" "SELECT count(*) FROM sift.check('daily')") || bail "check indexes"
check "both refreshed indexes are clean" test "$out" = $'done\n0\n0'

out=$(node_psql filtered -f "$SIFT_REPO/test/common/sql/col/f2/derived.sql" -f - <<'SQL'
DROP INDEX daily;
SET sift.agg_force = on;
SELECT $$
SELECT CASE WHEN f.doc ? 'mapped' THEN it.tag ELSE r.label END AS label,
       CASE WHEN f.doc ? 'mapped' THEN it.code ELSE r.band END AS band, count(it.score)
FROM facts f JOIN parents p ON p.id = f.parent_id
CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') it(tag text, code text, score float8)
LEFT JOIN LATERAL (
  SELECT label, band FROM rules
  WHERE kind = p.kind AND tag = it.tag AND code = it.code AND NOT (f.doc ? 'mapped')
    AND COALESCE(ids, '{}'::int[]) = '{}'::int[] AND label IS NOT NULL LIMIT 1
) r ON true
WHERE f.deleted_at IS NULL GROUP BY 1, 2 ORDER BY 1, 2$$ AS q \gset
SELECT jsonb_path_query_first(pg_temp.derived_plan(:'q'), '$.**."Answered From Stored Aggregates"');
:q;
SQL
) || bail "aggregate surviving items"
check "the monthly index answers every day from stored aggregates" test "${out%%$'\n'*}" = 16
check "only mapped and bypassed items from the first day remain" test "${out#*$'\n'}" = $'second|high|16\nt|c|16'
finish
