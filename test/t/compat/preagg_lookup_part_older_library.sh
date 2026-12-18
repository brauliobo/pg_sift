#!/usr/bin/env bash
# A part-grain preaggregate with a two-hop list lookup that an older library (SIFT_PREAGG_BASE_REF, default the last 6.0 commit that kept one
# record a part for it) built and maintained: this tree plans from it, answers as the heap and maintains it after a change to one part, a
# lookup change, deletes and a crash. Then the library file is replaced under a running server: a session that loaded the older library
# before keeps maintaining the index between maintenances of sessions of this tree. sift.check stays clean throughout.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
REPO=${SIFT_REPO:?}
if ((PG_MAJOR != 18)); then echo '1..0 # SKIP the older libraries build on PostgreSQL 18 only (two library roots)'; exit 0; fi
newroot=$ROOT
build_old "${SIFT_PREAGG_BASE_REF:-6dd4e4e9b5}"; oldroot=$OLDROOT

plan 18
conf="autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0
work_mem = '64MB'
maintenance_work_mem = '96MB'"
on_root() { node_stop $N; use_root $N "$1"; node_start $N || bail "the server does not start on $1"; }

read -r -d '' q <<'QUERY'
WITH chosen AS MATERIALIZED (
      SELECT * FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
    ), active AS NOT MATERIALIZED (
      SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
      FROM facts f JOIN chosen e ON e.id = f.entity_id
      WHERE inactive IS NULL AND event_date BETWEEN '2010-01-01' AND '2010-01-31'
    ), expanded AS NOT MATERIALIZED (
      SELECT f.id, entity_id, slot,
             CASE WHEN jsonb_exists(doc, 'fixed') THEN i.tag ELSE r.label_a END AS a,
             CASE WHEN jsonb_exists(doc, 'fixed') THEN i.code ELSE r.label_b END AS b,
             i.flag, i.val
      FROM active f
      CROSS JOIN LATERAL jsonb_to_recordset(doc['items']) i(tag text, code text, flag text, val float8)
      LEFT JOIN LATERAL (
        SELECT label_a, label_b FROM dim_rules m
        WHERE coalesce(ids, '{}'::int[]) = '{}'::int[] AND label_a IS NOT NULL
          AND m.kind = f.kind AND m.tag = i.tag AND m.code = i.code
          AND NOT jsonb_exists(doc, 'fixed')
        LIMIT 1
      ) r ON true
      WHERE i.val IS NOT NULL
    ), cells AS (
      SELECT id, entity_id, slot, a, b, avg(val) AS v,
             count(id) FILTER (WHERE flag = 'x') AS x,
             count(id) AS n
      FROM expanded WHERE a IS NOT NULL GROUP BY 1, 2, 3, 4, 5
    )
    SELECT slot, a, b, avg(v), sum(x) AS sx, sum(n) AS sn,
           count(DISTINCT id) AS nf, count(DISTINCT entity_id) AS ne
    FROM cells GROUP BY 1, 2, 3
QUERY

hash() { sql $N "SET sift.enable_agg = $1" "SELECT md5(string_agg(t::text, '|' ORDER BY t::text)) FROM ($q) t"; }
uses_preagg() { out=$(sql $N "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) $q" 2>&1) && grep -q "Stored Preaggregate Arms\\|Answered From Stored" <<<"$out"; }
answers_as_heap() {
	local s h
	uses_preagg || return 1
	s=$(hash on 2>&1) && h=$(hash off 2>&1) && [[ -n $s && $s == "$h" ]] || { out="sift: $s heap: $h"; return 1; }
}
clean() { out=$(sql $N "SELECT count(*) FROM sift.check('monthly')" 2>&1) && [[ $out == 0 ]]; }
maintain() { out=$(sql $N "SELECT sift.maintain('monthly')" 2>&1) || { diag "maintain: $out"; return 1; }; }

write_old() {
	on_root "$oldroot"
	sql $N <<-'SQL' >/dev/null || bail "the older library did not write the index"
	CREATE EXTENSION pg_sift;
	CREATE TABLE dim_entity (
	  id int PRIMARY KEY,
	  kind text NOT NULL
	) WITH (autovacuum_enabled = false);
	INSERT INTO dim_entity SELECT i, 'k' || (i % 4) FROM generate_series(0, 63) i;
	
	CREATE TABLE dim_group_members (
	  gid int,
	  entity_id int,
	  PRIMARY KEY (gid, entity_id)
	) WITH (autovacuum_enabled = false);
	INSERT INTO dim_group_members SELECT i / 4 % 4, i FROM generate_series(0, 63) i;
	
	CREATE TABLE dim_rules (
	  id int PRIMARY KEY,
	  kind text,
	  tag text,
	  code text,
	  label_a text,
	  label_b text,
	  ids int[]
	) WITH (autovacuum_enabled = false);
	INSERT INTO dim_rules
	SELECT i, 'k' || (i % 4), 't' || (i / 4 % 16), 'c' || (i / 64),
	       'a' || (i / 4 % 4), 'b' || (i / 64 % 5), NULL
	FROM generate_series(0, 8191) i;
	CREATE UNIQUE INDEX rule_key ON dim_rules (kind, tag, code);
	
	CREATE TABLE facts (
	  id int PRIMARY KEY,
	  entity_id int NOT NULL,
	  event_date date NOT NULL,
	  zone int,
	  doc jsonb,
	  inactive timestamp
	) WITH (autovacuum_enabled = false);
	INSERT INTO facts
	SELECT i, i / 128,
	       date '2010-01-01' + CASE WHEN i % 128 < 6 THEN 14 + (i % 128) / 2 * 10 + (i % 2) * 31 ELSE 100 + i % 128 END
	         + CASE WHEN i >= 8155 THEN 365 ELSE 0 END,
	       i % 3,
	       jsonb_build_object('items', jsonb_build_array(
	         jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 23), 'flag', 'x', 'val', i % 9),
	         jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 23 + 1), 'flag', 'y', 'val', i % 9 + 1),
	         jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 23 + 2), 'flag', 'z', 'val', i % 9 + 2)))
	       || CASE WHEN i % 13 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb,
	       NULL
	FROM generate_series(0, 8191) i;
	
	VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;
	
	CREATE INDEX entity_log ON dim_entity USING sift_col (id) WITH (track_changes = 'id');
	CREATE INDEX rules_log ON dim_rules USING sift_col (id) WITH (track_changes = 'id');
	CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, zone, doc, inactive)
	  WITH (key_order = 'entity_id,event_date', time_slice = '1 year',
	        paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}',
	        preagg = 'off');
	
	SELECT $$entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label_a, label_b) $$ ||
	       $$where COALESCE(ids, '{}'::integer[]) = '{}'::integer[] AND label_a IS NOT NULL bypass doc.fixed$$ AS lookup \gset
	
	CREATE INDEX monthly ON facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
	  WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label_a, label_b',
	        measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
	        element_enum = flag, list_lookup = :'lookup', granularity = part)
	  WHERE inactive IS NULL;
	
	SELECT sift.maintain('monthly');
	UPDATE dim_rules SET label_a = 'moved' WHERE id = 7;
	SELECT sift.maintain('monthly');
	SQL
}

N=base
node_init $N 23 "$conf"
write_old
check "the older library plans from its index and answers as the heap" answers_as_heap

on_root "$newroot"
check "this tree plans from the older index and answers as the heap" answers_as_heap
check "and the older index is sound" clean
sql $N "UPDATE facts SET inactive = now() WHERE id = 8160" >/dev/null || bail "the one-part update failed"
check "after a change to one part and its maintenance this tree answers as the heap" eval 'maintain && answers_as_heap'
check "and the index is sound" clean
sql $N "UPDATE dim_rules SET label_b = 'moved' WHERE id = 112" >/dev/null || bail "the lookup update failed"
check "after a lookup change and its maintenance this tree answers as the heap" eval 'maintain && answers_as_heap'
check "and the index is sound" clean
sql $N 'DELETE FROM facts WHERE id % 3 = 0' 'VACUUM (FREEZE, ANALYZE) facts' >/dev/null || bail "the deletes failed"
check "after deletes and their maintenance this tree answers as the heap" eval 'maintain && maintain && answers_as_heap'
check "and the index is sound" clean
sql $N "UPDATE dim_rules SET label_a = 'again' WHERE id = 9" >/dev/null && maintain || bail "the last maintenance failed"
crash $N
node_start $N || bail "restart after crash failed"
check "after a crash this tree answers as the heap" answers_as_heap
check "and the index is sound" clean
on_root "$oldroot"
check "the older library reads what this tree wrote as the heap, or refuses it without a corruption" eval \
	'answers_as_heap || ! grep -q "invalid record" <<<"$out"'
node_stop $N

N=mixed
node_init $N 24 "$conf"
write_old
lib=$(dir $N)/lib
mkdir -p "$lib" && cp "$oldroot$(pg_config --pkglibdir)/pg_sift$DLSUFFIX" "$lib/" || bail "no library copy"
node_conf $N "dynamic_library_path = '$lib:\$libdir'"
node_stop $N; node_start $N || bail "restart on the copied library failed"
sess_open $N old
sess_say old "SET max_parallel_maintenance_workers = 0; LOAD 'pg_sift'; SELECT 'loaded';"
wait_for "grep -q loaded $(dir $N)/old.out" 30 || bail "the old session did not load"
cp "$newroot$(pg_config --pkglibdir)/pg_sift$DLSUFFIX" "$lib/pg_sift$DLSUFFIX.new" && mv "$lib/pg_sift$DLSUFFIX.new" "$lib/pg_sift$DLSUFFIX" || bail "swap failed"
sql $N "UPDATE facts SET inactive = now() WHERE id = 8160" "SELECT sift.maintain('monthly')" >/dev/null || bail "the new library did not maintain"
check "a session of the new library answers as the heap" answers_as_heap
check "and the index is sound" clean
sql $N "UPDATE dim_rules SET label_a = 'swap' WHERE id = 11" "UPDATE facts SET inactive = now() WHERE id = 100" >/dev/null
sess_say old "SELECT sift.maintain('monthly'); SELECT 'maintained1';"
wait_for "grep -q 'maintained1\\|ERROR' $(dir $N)/old.out" 120 || bail "the old session hangs"
sql $N "UPDATE facts SET inactive = now() WHERE id = 8170" "SELECT sift.maintain('monthly')" >/dev/null
sess_say old "SELECT sift.maintain('monthly'); SELECT 'maintained2';"
wait_for "grep -q 'maintained2\\|ERROR' $(dir $N)/old.out" 120 || bail "the old session hangs"
sess_close old
on_root "$newroot"
check "after maintenance by a session that kept the older library, this tree answers as the heap" answers_as_heap
check "and the index is sound" clean
check "after its own maintenance this tree answers as the heap" eval 'maintain && answers_as_heap'
check "and the index is sound" clean
node_stop $N
finish
