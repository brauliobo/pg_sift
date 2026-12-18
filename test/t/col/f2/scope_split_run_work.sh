#!/usr/bin/env bash
# A summary whose stored runs split one merged part: exact repair after four edits, and the overlay row limit of a
# lagging read equal to the one of a summary that names the same part in one run (at and one row above the limit).
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
plan 6
node_init runs 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '128MB'"
node_start runs || bail "start failed"

# $1: table, $2: split (the summary exists before the merge and keeps its runs) or single (built after the merge)
fixture_sql() {
 local t=$1 rollup="CREATE INDEX $1_rollup ON $1 USING sift_scope(m,day)
 WITH(pairs='links(m,k) using direct',dims='kind,a,b,c',measures='x,y,scores.*: [2, 4]',refresh='manual');"
 cat <<SQL
CREATE TABLE $t AS
SELECT i id,i m,date '2025-01-01'+i%31 AS day,i%5 kind,'v'||i%250 a,'v'||i%10 b,'v'||i%8 c,
 i%17 x,i%19 y,jsonb_build_object('p',i%7,'q',i%9) scores FROM generate_series(1,32768) i;
VACUUM (FREEZE,ANALYZE) $t;
SET sift.test_limits='f2_granule_rows=128,rowbuf_rows=1024';
CREATE INDEX ${t}_base ON $t USING sift_col(id,m,day,kind,a,b,c,x,y,scores)
 WITH(key_order='m,day',paths='scores.* float8',preagg='off',track_changes='ctid');
SET sift.test_limits='f2_granule_rows=128';
$([[ $2 == split ]] && echo "$rollup")
UPDATE $t SET x=x+1 WHERE id IN (1,8192,16384,32767);
$([[ $2 == split ]] && echo "SELECT status FROM sift.maintain('${t}_rollup') \g /dev/null")
SELECT 'merged',sift.merge('${t}_base',true) \g /dev/null
$([[ $2 == single ]] && echo "$rollup")
SQL
}

# $1: table, $2: rows appended past the stored summary; the source of the grouped read
lag_sql() {
 cat <<SQL
INSERT INTO $1 SELECT id+65536+(SELECT count(*) FROM $1 WHERE id>65536),m,day,kind,a,b,c,x,y,scores FROM $1 WHERE id<=$2 ORDER BY id;
SELECT bool_or(sift._test_f2_slab_flush('${1}_base',part_id,key_lo)) FROM sift._test_f2_partitions('${1}_base') WHERE has_slab \g /dev/null
SELECT 'source',(SELECT count(*) FROM $1 WHERE id>65536),pg_temp.source('$1');
SQL
}

out=$(sql runs <<SQL
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE links(m int NOT NULL,k int NOT NULL,active bool NOT NULL);
CREATE UNIQUE INDEX direct ON links(m,k) WHERE active;
INSERT INTO links SELECT m,(m-1)/2048,true FROM generate_series(1,32768) m;
VACUUM (FREEZE,ANALYZE) links;
CREATE FUNCTION pg_temp.source(t text) RETURNS text LANGUAGE plpgsql AS \$\$
DECLARE p jsonb;
BEGIN
 EXECUTE format('EXPLAIN (ANALYZE,TIMING OFF,COSTS OFF,FORMAT JSON) SELECT a,count(*),sum(y) FROM %I
  WHERE m IN (SELECT m FROM links WHERE active AND k=0) GROUP BY a',t) INTO p;
 RETURN jsonb_path_query_first(p,'\$.**."Scope Source"')#>>'{}';
END \$\$;
SET sift.agg_force=on;
$(fixture_sql facts split)
SELECT * FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT * FROM sift._test_f2_scope_build_stats(true) \g /dev/null
SELECT status FROM sift.maintain('facts_rollup') \g /dev/null
SELECT 'work',full_builds,metadata_swaps,exact_posting_hit_granules,granules_after_part_expand,granules
 FROM sift._test_f2_scope_refresh_stats(false),sift._test_f2_scope_build_stats(false);
SELECT 'covered',count(*),sum(rows) FROM sift.parts('facts_base');
$(fixture_sql control single)
$(lag_sql facts 16384)
$(lag_sql control 16384)
$(lag_sql facts 1)
$(lag_sql control 1)
INSERT INTO facts SELECT id+65536+16385,m,day,kind,a,b,c,x,y,scores FROM facts WHERE id<=1023 ORDER BY id;
SELECT bool_or(sift._test_f2_slab_flush('facts_base',part_id,key_lo)) FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
CREATE TEMP VIEW totals AS SELECT a,count(*) n,sum(y) s,sum((scores->>'p')::float8) r
 FROM facts WHERE m IN (SELECT m FROM links WHERE active AND k=0) GROUP BY a;
CREATE TEMP VIEW visits AS SELECT backend_visits v FROM sift._test_phases()
 WHERE phase_id='scope.refresh.incremental' AND resource_id='span_index.visits';
RESET sift.agg_force;
SELECT v FROM visits \gset
CREATE TEMP TABLE live AS TABLE totals;
SELECT 'read',v-:v FROM visits;
SET sift.enable_agg=off;
SET sift.enable_scan=off;
CREATE TEMP TABLE expected AS TABLE totals;
SELECT 'parity',NOT EXISTS(TABLE live EXCEPT ALL TABLE expected) AND NOT EXISTS(TABLE expected EXCEPT ALL TABLE live),
 (SELECT sum(n) FROM live),NOT EXISTS(SELECT FROM sift.check('facts_rollup',true));
SQL
) || bail "split run failed"
while read -r line; do diag "$line"; done <<<"$out"
check "the merge left a single covered generation" grep -Fxq 'covered|1|32768' <<<"$out"
check "four edits preserve the stored root through compaction" grep -Eq '^work[|]0[|]1[|]' <<<"$out"
check "a lag at the overlay row limit reads the stored summary for split and single runs" \
 test "$(grep -Fc 'source|16384|Stored summary' <<<"$out")" = 2
check "one row past the limit joins for split and single runs" test "$(grep -Fc 'source|16385|Join' <<<"$out")" = 2
check "split runs do not inflate the budget for a lagging text group" awk -F'|' '
 /^read\|/ {ok=($2<=65536)} END {exit !ok}' <<<"$out"
check "the lagging result matches the heap and the summary verifies" grep -Fxq 'parity|t|5120|t' <<<"$out"
finish
