#!/usr/bin/env bash
# A part-grain preaggregate with a two-hop list lookup whose directory sits in a metadata slab at the end of the file, above free space: an idle
# maintenance moves the directory and metadata below the cut and cuts the file. The index plans, answers as the heap, stays sound and maintains
# afterwards, and a kill after the moved directory is written, before and after its publication, recovers to the same.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi
plan 12
N=tdir
node_init $N 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0"
node_start $N || bail "start failed"
D=$(dir $N)
SIFT_TMP=$D leak_expect 2 'terminated by signal 9'
sql $N <<-'SQL' >/dev/null || bail "fixture failed"
	CREATE EXTENSION pg_sift_test CASCADE;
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
	SQL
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
maintain() { out=$(sql $N "SELECT sift.maintain('monthly')" 2>&1) || { diag "maintain: $out"; return 1; }; }
clean() { out=$(sql $N "SELECT count(*) FROM sift.check('monthly', true)" 2>&1) && [[ $out == 0 ]]; }
high_water() { sql $N "SELECT high_water FROM sift.space('monthly')"; }

# park_directory LABEL: a hole of data blocks, then metadata slots up to a new slab past the high water; the hole and one slot of that slab come
# free, so a lookup change rewrites its part into the hole and its directory into the tail slab. The other slots come free after, leaving the
# directory and its slab as the only live pages above free space. Sets SLAB to the first block of that slab.
park_directory() {
	local start n hw slots
	read -r start n < <(sql $N "SELECT start, nblocks_out FROM sift._test_f2_alloc('monthly', 64)" | tr '|' ' ')
	hw=$(high_water)
	slots=$(sql $N "WITH RECURSIVE a(b, k) AS (SELECT sift._test_f2_meta_alloc('monthly'), 1 UNION ALL
		SELECT sift._test_f2_meta_alloc('monthly'), k + 1 FROM a WHERE b < $hw AND k < 600) SELECT string_agg(b::text, ',') FROM a")
	SLAB=${slots##*,}
	((SLAB >= hw)) || bail "$1: no metadata slab past the high water"
	sql $N "SELECT sift._test_f2_release('monthly', $SLAB, 1, 'old')" "SELECT sift._test_f2_release('monthly', $start, $n, 'old')" \
		"SELECT sift._test_f2_reclaim('monthly')" >/dev/null || bail "$1: hole setup failed"
	sess_open $N pin
	sess_say pin "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM facts; \\echo pinned"
	wait_for "grep -qx pinned \"$(dir $N)/pin.out\"" 10 || bail "$1: pin snapshot did not start"
	sql $N "UPDATE dim_rules SET label_b = '$1' WHERE id = 112" "SELECT sift.maintain('monthly')" \
		>/dev/null || { sess_close pin; bail "$1: the lookup change did not maintain"; }
	sess_say pin "ROLLBACK;"
	sess_close pin
	sql $N "SELECT count(sift._test_f2_release('monthly', b, 1, 'old')) FROM unnest('{${slots%,*}}'::int8[]) b" \
		"SELECT sift._test_f2_reclaim('monthly')" >/dev/null || bail "$1: the slots did not come free"
	(($(high_water) > SLAB)) || bail "$1: the directory is not at the end of the file"
}
# moved_below: idle maintenances (three at most) bring the high water down to the slab that held the directory
moved_below() { local i; for i in 1 2 3; do maintain || return; (($(high_water) <= SLAB)) && return; done; false; }

park_directory first
check "the index plans from its directory at the end of the file and answers as the heap" answers_as_heap
check "an idle maintenance moves the directory below its slab" moved_below
check "the index plans from the moved directory and answers as the heap" answers_as_heap
check "and the index is sound" clean
sql $N "UPDATE facts SET inactive = now() WHERE id = 8160" >/dev/null || bail "the fact change failed"
check "after a fact change and its maintenance it answers as the heap" eval 'maintain && answers_as_heap'
check "and the index is sound" clean

# crash_move TAG: the idle maintenance killed at TAG; the server comes back with the index sound and answering as the heap, and an idle
# maintenance finishes the move
crash_move() {
	local pm
	park_directory "$1"
	pm=$(head -1 "$D/data/postmaster.pid")
	sql $N "SET sift.test_crash_point = '$1'" "SELECT sift.maintain('monthly')" >/dev/null 2>&1
	wait_for "! kill -0 $pm 2>/dev/null" 60 || bail "$1: the server was not killed"
	node_start $N || bail "$1: restart failed"
	check "$1: the recovered index answers as the heap" answers_as_heap
	check "$1: and it is sound" clean
	check "$1: an idle maintenance finishes the move and the index answers as the heap, sound" eval 'moved_below && answers_as_heap && clean'
}
crash_move f2_derived_tail_move_post_p1_pre_p2
crash_move f2_derived_tail_move_post_p2
finish
