#!/usr/bin/env bash
# Column deltas a refresh absorbs into the summary: the refresh moves each changed row's contribution from its old
# values to its new ones reading two granules a key, a later merge that folds only those deltas hands the summary over
# with no granule decoded, a merge that folds a delta the summary has not absorbed rebuilds what it changed, and every
# read before and after the refresh and the merge matches the heap.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
plan 9
node_init runs 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '128MB'"
node_start runs || bail "start failed"

# $1: table, $2: rows
fixture_sql() {
 cat <<SQL
CREATE TABLE $1 AS
SELECT i id,i m,date '2025-01-01'+i%31 AS day,i%5 kind,'v'||i%250 a,'v'||i%10 b,'v'||i%8 c,
 i%17 x,i%19 y,jsonb_build_object('p',i%7,'q',i%9) scores FROM generate_series(1,$2) i;
VACUUM (FREEZE,ANALYZE) $1;
SET sift.test_limits='f2_granule_rows=128,rowbuf_rows=1024';
CREATE INDEX $1_base ON $1 USING sift_col(id,m,day,kind,a,b,c,x,y,scores)
 WITH(key_order='m,day',paths='scores.* float8',preagg='off',track_changes='ctid');
SET sift.test_limits='f2_granule_rows=128';
CREATE INDEX $1_rollup ON $1 USING sift_scope(m,day)
 WITH(pairs='links(m,k) using direct',dims='kind,a,b,c',measures='x,y,scores.*: [2, 4]',refresh='manual');
SQL
}

# $1: table, $2: label; the grouped reads of every key through the summary against the heap, and sift.check
read_sql() {
 echo "SELECT 'read','$2',pg_temp.matches('$1'),pg_temp.source('$1'),NOT EXISTS(SELECT FROM sift.check('$1_rollup',true));"
}

# $1: table, $2: label; the distinct members of every key and the newest rows of key 1 through the summary against the heap
member_sql() {
 echo "SELECT 'members','$2',pg_temp.members_match('$1'),pg_temp.newest_source('$1');"
}

# $1: label; the work of the last sift.maintain
work_sql() {
 echo "SELECT 'work','$1',full_builds,metadata_swaps,exact_posting_hit_granules,granules_after_part_expand,granules,row_decodes
 FROM sift._test_f2_scope_refresh_stats(false),sift._test_f2_scope_build_stats(false);"
}

# $1: table, $2: label; sift.maintain with its work and WAL
maintain_sql() {
 cat <<SQL
SELECT * FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT * FROM sift._test_f2_scope_build_stats(true) \g /dev/null
SELECT pg_current_wal_insert_lsn() lsn \gset
SELECT status FROM sift.maintain('$1_rollup') \g /dev/null
SELECT 'wal','$2',pg_current_wal_insert_lsn()-:'lsn';
$(work_sql "$2")
SQL
}

# $1: seed; updates, deletes, refreshes, merges and reads in an order the seed picks
random_sql() {
 local step op ids
 RANDOM=$1
 fixture_sql "mix$1" 8192
 for step in {1..14}; do
  op=$((RANDOM % 5))
  ids="$((RANDOM % 8192 + 1)),$((RANDOM % 8192 + 1)),$((RANDOM % 8192 + 1))"
  case $op in
   0) echo "UPDATE mix$1 SET x=x+$step,y=y-$step WHERE id IN ($ids);" ;;
   1) echo "DELETE FROM mix$1 WHERE id IN ($ids); VACUUM mix$1;" ;;
   2) echo "SELECT status FROM sift.maintain('mix$1_rollup') \g /dev/null" ;;
   3) echo "SELECT sift.merge('mix$1_base',true) \g /dev/null" ;;
   4) read_sql "mix$1" "seed $1 step $step" ;;
  esac
 done
 read_sql "mix$1" "seed $1 end"
}

out=$(sql runs <<SQL
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE links(m int NOT NULL,k int NOT NULL,active bool NOT NULL);
CREATE UNIQUE INDEX direct ON links(m,k) WHERE active;
INSERT INTO links SELECT m,(m-1)/2048,true FROM generate_series(1,32768) m;
VACUUM (FREEZE,ANALYZE) links;
CREATE FUNCTION pg_temp.totals(t text) RETURNS jsonb LANGUAGE plpgsql AS \$\$
DECLARE r jsonb;
BEGIN
 EXECUTE format('SELECT coalesce(jsonb_agg(g ORDER BY k,a),''[]'') FROM (SELECT l.k,f.a,count(*) n,sum(f.x) sx,sum(f.y) sy,
  min(f.x) lo,max(f.y) hi,sum((f.scores->>''p'')::float8) sp FROM %I f JOIN links l ON l.m=f.m AND l.active GROUP BY l.k,f.a) g',t)
  INTO r;
 RETURN r;
END \$\$;
CREATE FUNCTION pg_temp.matches(t text) RETURNS bool LANGUAGE plpgsql AS \$\$
DECLARE summary jsonb; heap jsonb;
BEGIN
 PERFORM set_config('sift.agg_force','on',true);
 summary := pg_temp.totals(t);
 PERFORM set_config('sift.agg_force','off',true);
 PERFORM set_config('sift.enable_agg','off',true);
 PERFORM set_config('sift.enable_scan','off',true);
 heap := pg_temp.totals(t);
 PERFORM set_config('sift.enable_agg','on',true);
 PERFORM set_config('sift.enable_scan','on',true);
 RETURN summary = heap;
END \$\$;
CREATE FUNCTION pg_temp.newest_sql(t text) RETURNS text LANGUAGE sql AS \$\$
 SELECT format('SELECT array_agg(id),jsonb_agg(day) FROM (SELECT f.id,f.day FROM %I f JOIN links l ON l.m=f.m
  WHERE l.active AND l.k=1 ORDER BY f.day DESC LIMIT 5) g',t)
\$\$;
CREATE FUNCTION pg_temp.distinct_members(t text) RETURNS jsonb LANGUAGE plpgsql AS \$\$
DECLARE d jsonb;
BEGIN
 EXECUTE format('SELECT jsonb_agg(g ORDER BY k) FROM (SELECT l.k,count(DISTINCT f.m) n FROM %I f JOIN links l ON l.m=f.m AND l.active
  GROUP BY l.k) g',t) INTO d;
 RETURN d;
END \$\$;
CREATE FUNCTION pg_temp.members_match(t text) RETURNS bool LANGUAGE plpgsql AS \$\$
DECLARE summary jsonb; heap jsonb; ids int[]; heap_ids int[]; days jsonb; heap_days jsonb; live int;
BEGIN
 PERFORM set_config('sift.agg_force','on',true);
 summary := pg_temp.distinct_members(t);
 EXECUTE pg_temp.newest_sql(t) INTO ids,days;
 PERFORM set_config('sift.agg_force','off',true);
 PERFORM set_config('sift.enable_agg','off',true);
 PERFORM set_config('sift.enable_scan','off',true);
 heap := pg_temp.distinct_members(t);
 EXECUTE pg_temp.newest_sql(t) INTO heap_ids,heap_days;
 EXECUTE format('SELECT count(*) FROM %I WHERE id = ANY(\$1)',t) INTO live USING ids;
 PERFORM set_config('sift.enable_agg','on',true);
 PERFORM set_config('sift.enable_scan','on',true);
 RETURN summary = heap AND days = heap_days AND live = 5;
END \$\$;
CREATE FUNCTION pg_temp.newest_source(t text) RETURNS text LANGUAGE plpgsql AS \$\$
DECLARE p jsonb;
BEGIN
 PERFORM set_config('sift.agg_force','on',true);
 EXECUTE 'EXPLAIN (ANALYZE,TIMING OFF,COSTS OFF,FORMAT JSON) '||pg_temp.newest_sql(t) INTO p;
 PERFORM set_config('sift.agg_force','off',true);
 RETURN jsonb_path_query_first(p,'\$.**."Scope Source"')#>>'{}';
END \$\$;
CREATE FUNCTION pg_temp.source(t text) RETURNS text LANGUAGE plpgsql AS \$\$
DECLARE p jsonb;
BEGIN
 PERFORM set_config('sift.agg_force','on',true);
 EXECUTE format('EXPLAIN (ANALYZE,TIMING OFF,COSTS OFF,FORMAT JSON) SELECT a,count(*),sum(y) FROM %I
  WHERE m IN (SELECT m FROM links WHERE active AND k=0) GROUP BY a',t) INTO p;
 PERFORM set_config('sift.agg_force','off',true);
 RETURN jsonb_path_query_first(p,'\$.**."Scope Source"')#>>'{}';
END \$\$;
$(fixture_sql facts 32768)
UPDATE facts SET x=x+1000,y=y-1000 WHERE id IN (1,8192,16384,32767);
SELECT 'deltas',(SELECT bytes > 0 FROM sift.index_size_breakdown('facts_base') WHERE category = 'col_delta'),
 (SELECT sum(dead_rows) FROM sift.parts('facts_base'));
$(read_sql facts updated)
$(maintain_sql facts absorb)
$(read_sql facts absorbed)
$(member_sql facts absorbed)
UPDATE facts SET x=x+1 WHERE id = 8192;
$(read_sql facts again)
$(maintain_sql facts again)
$(read_sql facts reabsorbed)
SELECT 'merged',sift.merge('facts_base',true) \g /dev/null
$(read_sql facts merged)
$(maintain_sql facts handoff)
$(read_sql facts handed)
$(member_sql facts handed)
$(fixture_sql late 32768)
UPDATE late SET x=x+1000 WHERE id IN (1,8192);
$(maintain_sql late absorb)
UPDATE late SET y=y+1000 WHERE id IN (16384,32767);
$(read_sql late unabsorbed)
SELECT 'merged',sift.merge('late_base',true) \g /dev/null
$(read_sql late merged)
$(maintain_sql late fallback)
$(read_sql late rebuilt)
$(random_sql 11)
$(random_sql 23)
$(random_sql 47)
SQL
) || bail "absorbed delete run failed"
while read -r line; do diag "$line"; done <<<"$out"
check "every read through the summary matches the heap and the summary verifies" awk -F'|' '
 /^read\|/ {n++; if ($3 != "t" || $5 != "t") bad++} END {exit !(n >= 10 && bad == 0)}' <<<"$out"
check "the updates are column deltas" grep -Fxq 'deltas|t|0' <<<"$out"
check "the reads of the updated table use the stored summary" test "$(grep -c '^read|[a-z]*|t|Stored summary|' <<<"$out")" -ge 5
check "the refresh moves four updated rows of four keys to their new values reading two granules a key and rescanning none" awk -F'|' '
 /^work\|absorb\|/ && !done {done=1; ok=($3==0 && $4==0 && $5==4 && $6==0 && $7==2*4 && $8==0)} END {exit !ok}' <<<"$out"
check "the distinct members of every key and the newest rows of a key read through the summary match the heap" awk -F'|' '
 /^members\|/ {n++; if ($3 != "t" || $4 != "Stored Top-N") bad++} END {exit !(n == 2 && bad == 0)}' <<<"$out"
check "a row updated again after the refresh moves once more reading two granules of its key" awk -F'|' '
 /^work\|again\|/ {ok=($3==0 && $4==0 && $5==1 && $6==0 && $7==2 && $8==0)} END {exit !ok}' <<<"$out"
check "a merge of absorbed deltas hands the summary over with no granule decoded" awk -F'|' '
 /^work\|handoff\|/ {ok=($3==0 && $4>=1 && $6==0 && $7==0 && $8==0)} END {exit !ok}' <<<"$out"
check "a merge of deltas the summary has not absorbed rebuilds the granules they changed" awk -F'|' '
 /^work\|fallback\|/ {ok=($3==0 && $7>0)} END {exit !ok}' <<<"$out"
check "the updated values are in every read" grep -Eq '^read\|handed\|t\|Stored summary\|t$' <<<"$out"
finish
