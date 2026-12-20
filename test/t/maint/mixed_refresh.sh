#!/usr/bin/env bash
# SIFT_TESTING=1 scripts/pgtest.sh tap maint/mixed_refresh
# SIFT_MIXED_ROWS sets the initial population, SIFT_MIXED_BATCHES the commits per writer per wave.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing'; exit 0; fi

plan 106
REPO=${SIFT_REPO:?}
newroot=$ROOT
oldroot=
if ((PG_MAJOR == 18)); then
	build_old "${SIFT_MIXED_OLD_REF:-v6.0.0rc14}"; oldroot=$OLDROOT
fi
rows=${SIFT_MIXED_ROWS:-16384}
batches=${SIFT_MIXED_BATCHES:-12}
node_init mix 1 "$WAL_CONF
shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
sift.derived_refresh_delay = '3s'
max_parallel_maintenance_workers = 2
max_parallel_workers_per_gather = 0
sift.test_limits = 'f2_granule_rows=256'
log_min_messages = debug1"
node_start mix || bail "start"
node_psql mix -v rows="$rows" <<'SQL' >/dev/null || bail "concurrent builds"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE parents(id int PRIMARY KEY, type text NOT NULL);
INSERT INTO parents SELECT i, 't'||(i%4) FROM generate_series(1,64) i;
CREATE TABLE mappings(id int PRIMARY KEY, parent_type text, category text, subrating text, out1 text, out2 text);
INSERT INTO mappings
 SELECT i, 't'||(i%4), 'c'||(i/4%16), 's'||(i/64), 'group'||(i/4%8), 'label'||(i/4)
 FROM generate_series(0,2047) i;
CREATE TABLE members(parent_id int, team int, zone int NOT NULL, PRIMARY KEY(parent_id, team));
INSERT INTO members SELECT i, i%4, i/8 FROM generate_series(1,64) i;
CREATE TABLE articles(id int PRIMARY KEY, body text);
INSERT INTO articles SELECT i, 'sample topic '||i FROM generate_series(1,1024) i;
CREATE TABLE facts(id int PRIMARY KEY, parent_id int NOT NULL, day date NOT NULL, geo text, attr text,
 amount int, doc jsonb NOT NULL) WITH(parallel_workers=2);
CREATE FUNCTION sample(i int) RETURNS facts LANGUAGE sql IMMUTABLE AS $$
 SELECT i, 1+i%64, date '2025-01-01'+(i/64%180), 'g'||(i%376), 'a'||(i%8), i%19,
  CASE WHEN i%23=0 THEN '{"mapped":true}'::jsonb ELSE '{}'::jsonb END ||
  jsonb_build_object('items', jsonb_agg(jsonb_build_object(
   'category','c'||((i/7+k)%16), 'subrating','s'||((i/13+k)%32), 'score',(i+k)%10,
   'polarity', CASE WHEN (i+k)%3=0 THEN 'up' ELSE 'down' END, 'mapped', i%23=0)))
 FROM generate_series(0,2) k
$$;
INSERT INTO facts SELECT s.* FROM generate_series(1,:rows) i CROSS JOIN LATERAL sample(i) s;
VACUUM (FREEZE, ANALYZE) facts, parents, mappings, members, articles;
CREATE UNIQUE INDEX CONCURRENTLY mapping_key ON mappings(parent_type, category, subrating);
CREATE UNIQUE INDEX CONCURRENTLY zone_key ON members(parent_id, zone);
CREATE INDEX CONCURRENTLY search_idx ON articles USING sift(body);
CREATE INDEX CONCURRENTLY parent_log ON parents USING sift_col(id) WITH(track_changes='id');
CREATE INDEX CONCURRENTLY mapping_log ON mappings USING sift_col(id) WITH(track_changes='id');
CREATE INDEX CONCURRENTLY facts_col ON facts USING sift_col(id,parent_id,day,geo,attr,amount,doc)
 WITH(key_order='parent_id,day', time_slice='1 month', track_changes='ctid', preagg='off',
 paths='doc.mapped astext, doc.items[]{category astext, subrating astext, score float8, polarity astext}');
CREATE INDEX CONCURRENTLY day_attr ON facts USING sift_preagg(day,attr) INCLUDE(amount)
 WITH(granularity='granule', refresh='async');
CREATE INDEX CONCURRENTLY month_geo ON facts USING sift_preagg(date_trunc('month',day::timestamp),geo) INCLUDE(amount)
 WITH(granularity='part', refresh='async');
CREATE INDEX CONCURRENTLY day_parent ON facts USING sift_preagg(day,parent_id) INCLUDE(amount)
 WITH(granularity='part', refresh='async');
SELECT $$parent_id -> parents(id, type) | mappings(parent_type, category=category, subrating=subrating) -> (out1, out2) where out1 IS NOT NULL bypass doc.mapped$$ AS lookup,
 $$unnest='doc.items', dims='out1,out2', element_enum='polarity', refresh='async',
 measures='avg(score), count(score), buckets(score, 6, 8), per_fact'$$ AS opts \gset
CREATE INDEX CONCURRENTLY items_day ON facts USING sift_preagg(parent_id,day)
 WITH(granularity='granule', list_lookup=:'lookup', :opts);
CREATE INDEX CONCURRENTLY items_month ON facts USING sift_preagg(parent_id,date_trunc('month',day::timestamp))
 WITH(granularity='part', list_lookup=:'lookup', :opts);
CREATE INDEX CONCURRENTLY team_scope ON facts USING sift_scope(parent_id,day)
 WITH(pairs='members(parent_id,team)', dims='geo,attr', measures='amount', refresh='async');
CREATE INDEX CONCURRENTLY zone_scope ON facts USING sift_scope(parent_id,day)
 WITH(pairs='members(parent_id,zone)', dims='attr', measures='amount', refresh='async');
SQL

rollup() {
	cat <<SQL
WITH expanded AS NOT MATERIALIZED (
 SELECT f.id, f.parent_id,
  CASE WHEN jsonb_exists(f.doc,'mapped') THEN it.category ELSE m.out1 END AS a,
  CASE WHEN jsonb_exists(f.doc,'mapped') THEN it.subrating ELSE m.out2 END AS b,
  it.polarity, it.score
 FROM facts f JOIN parents p ON p.id=f.parent_id
 CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') it(category text, subrating text, score float8, polarity text)
 LEFT JOIN LATERAL (
  SELECT out1,out2 FROM mappings
  WHERE out1 IS NOT NULL AND parent_type=p.type AND category=it.category AND subrating=it.subrating
    AND NOT jsonb_exists(f.doc,'mapped') LIMIT 1
 ) m ON true
 WHERE it.score IS NOT NULL AND f.day BETWEEN '$1' AND '$2'
)
SQL
	if [[ $3 == aggregate ]]; then
		echo "SELECT a,b,round(avg(score)::numeric,6),count(score) FROM expanded WHERE a IS NOT NULL GROUP BY 1,2"
		return
	fi
	cat <<'SQL'
, cells AS (
 SELECT id,parent_id,a,b,avg(score) AS v,count(*) FILTER (WHERE polarity='up') AS positive
 FROM expanded WHERE a IS NOT NULL GROUP BY 1,2,3,4
 UNION ALL
 SELECT id,parent_id,a,NULL::text,avg(score),count(*) FILTER (WHERE polarity='up')
 FROM expanded WHERE a IS NOT NULL GROUP BY 1,2,3
)
SELECT a,b,round(avg(v)::numeric,6),sum(positive),count(DISTINCT id) FROM cells GROUP BY 1,2
SQL
}

parity() {
	local stage=$1 idx=$2 q=$3 out
	out=$(node_psql mix -v idx="$idx" -v q="$q" -f "$SIFT_REPO/test/common/sql/col/f2/derived.sql" -f - <<'SQL'
SET sift.enable_agg=off;
SET sift.enable_scan=off;
SET sift.enable_col_scan=off;
CREATE TEMP TABLE expected AS :q;
SET sift.enable_agg=on;
SET sift.enable_scan=on;
SET sift.enable_col_scan=on;
SET sift.agg_force=on;
SELECT preagg_scans AS scans FROM sift_internal.rel_observability(:'idx') \gset
SELECT pg_temp.derived_plan('CREATE TEMP TABLE actual AS ' || :'q') AS plan \gset
SELECT (SELECT count(*) FROM (
 (TABLE expected EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE expected)
) diff), EXISTS(TABLE actual) AND (pg_temp.derived_uses(:'plan', :'idx') OR preagg_scans > :scans)
FROM sift_internal.rel_observability(:'idx');
SQL
	) || { not_ok "$stage $idx query"; return; }
	check "$stage $idx matches PostgreSQL" test "${out%|*}" = 0
	check "$stage $idx served the query" test "${out#*|}" = t
}

drained() {
	[[ $(sql mix "SELECT NOT EXISTS (SELECT FROM sift_internal.maint_queue())
	 AND l0_parts < 6 AND l0_slabs=0 FROM sift.status('facts_col')") = t ]]
}
checkpoint() {
	local stage=$1
	check "$stage queue drains below the L0 compaction threshold" wait_for drained 30
	diag "$stage base (L0, slabs, pending): $(sql mix "SELECT l0_parts,l0_slabs,
	 (SELECT string_agg(relation::regclass::text||'/'||job,',') FROM sift_internal.maint_queue()) FROM sift.status('facts_col')")"
	diag "$stage workers (index, runs, ms, bytes, failures, error): $(sql mix "SELECT index,runs,total_ms,total_bytes_written,
	 failures_total,last_error FROM sift.workers ORDER BY index::text")"
	check "$stage workers have no failures" test "$(sql mix "SELECT count(*) FROM sift.workers WHERE failures_total>0")" = 0
	diag "$stage lag: $(sql mix "SELECT relation::regclass,detail FROM sift.health() WHERE check_name='derived_lag'")"
	check "$stage no quarantine" test "$(sql mix "SELECT count(*) FROM sift.quarantine")" = 0
	parity "$stage" day_attr "SELECT day,attr,count(*),sum(amount) FROM facts GROUP BY 1,2"
	parity "$stage" month_geo "SELECT date_trunc('month',day::timestamp),geo,count(*),sum(amount) FROM facts GROUP BY 1,2"
	parity "$stage" day_parent "SELECT day,parent_id,count(*),sum(amount) FROM facts GROUP BY 1,2"
	parity "$stage" team_scope "SELECT attr,count(*),sum(amount) FROM facts WHERE parent_id IN
	 (SELECT parent_id FROM members WHERE team=1) GROUP BY 1"
	parity "$stage" zone_scope "SELECT attr,count(*),sum(amount) FROM facts WHERE parent_id IN
	 (SELECT parent_id FROM members WHERE zone=2) GROUP BY 1"
	parity "$stage" items_day "$(rollup 2025-01-03 2025-03-19 aggregate)"
	parity "$stage" items_month "$(rollup 2025-01-01 2025-06-30 aggregate)"
	tap_sift_vs_plain "$stage per-fact rollup matches PostgreSQL" mix "$(rollup 2025-01-01 2025-06-30 per_fact)"
}

derived="FROM sift.workers WHERE kind IN ('sift_preagg','sift_scope')"

small_round() {
	local n=$1 offset start lsn ms wal delayed work claims out scope baseline
	offset=$(node_log mix | wc -l)
	IFS='|' read -r start lsn baseline <<<"$(sql mix "SELECT clock_timestamp(),pg_current_wal_insert_lsn(),sum(total_ms) $derived")"
	sql mix "INSERT INTO facts SELECT -i,1,date '2025-02-10','new'||i,'new_attr'||(i%4),amount,doc
	 FROM facts CROSS JOIN generate_series($n,2*$n-1) i WHERE id=1" >/dev/null || bail "small append"
	check "$n rows drain asynchronously" wait_for drained 30
	IFS='|' read -r delayed work <<<"$(sql mix "SELECT count(*) FILTER (
	 WHERE last_ok - last_ms * interval '1 millisecond' >= '$start'::timestamptz + interval '3 seconds'),
	 sum(total_ms)-$baseline $derived")"
	check "$n rows honor the three second delay" test "$delayed" = 7
	IFS='|' read -r ms wal <<<"$(sql mix "SELECT (extract(epoch FROM clock_timestamp()-'$start'::timestamptz)*1000)::int,
	 pg_wal_lsn_diff(pg_current_wal_insert_lsn(),'$lsn')")"
	diag "$n rows: delayed=$delayed work_ms=$work elapsed_ms=$ms wal=$wal"
	claims=$(node_log mix | tail -n "+$((offset+1))" | awk '/sift derived claim=/ {split($0,a,"claim="); seen[a[2]+0]++; n++}
	 END {for (i in seen) k++; print k,n}')
	diag "distinct indexes / claims: $claims"
	check "$n rows trigger one round per index" test "$claims" = "7 7"
	for scope in team_scope zone_scope; do
		out=$(node_log mix | tail -n "+$((offset+1))" | grep "$scope: scope incremental refresh fallback rebuild")
		check "$n rows refresh $scope incrementally" test -z "$out"
	done
	check "$n rows bound worker time" test "$work" -le "$((1500+n*10))"
	check "$n rows stay within the delay plus the processing budget" test "$ms" -le "$((6000+n*20))"
	check "$n rows stay within the WAL budget" test "$wal" -le "$((8388608+n*65536))"
}

wave() {
	local wave=$1 first=$((($1-1)*batches)) facts_pid lookup_pid reindex_pid
	tap_tx_hold mix gate "SELECT pg_advisory_lock(701)"
	sql mix "DO \$\$ BEGIN
	 FOR b IN $first+1..$first+$batches LOOP
	  INSERT INTO facts SELECT id,parent_id,day,'region'||b,'source'||(b%5),amount,doc
	   FROM generate_series($rows+32*(b-1)+1,$rows+32*b) i CROSS JOIN LATERAL sample(i) s;
	  IF b=$first+1 THEN PERFORM pg_advisory_xact_lock_shared(701); END IF;
	  UPDATE facts SET amount=amount+1, attr='changed'||(b%3) WHERE id=1+2*b;
	  DELETE FROM facts WHERE id=2*b;
	  INSERT INTO articles VALUES (1024+b,'new topic '||b);
	  COMMIT;
	 END LOOP;
	END \$\$" >/dev/null &
	facts_pid=$!
	sql mix "DO \$\$ BEGIN
	 FOR b IN $first+1..$first+$batches LOOP
	  IF b=$first+1 THEN PERFORM pg_advisory_xact_lock_shared(701); END IF;
	  UPDATE parents SET type='t'||((b+2)%4) WHERE id=1+b%64;
	  UPDATE mappings SET out1='changed'||b WHERE id=b%2048;
	  INSERT INTO mappings VALUES (2048+b,'t0','extra'||b,'s0','group0','extra'||b);
	  COMMIT;
	 END LOOP;
	END \$\$" >/dev/null &
	lookup_pid=$!
	tap_tx_wait_blocked mix 2 advisory 701 || bail "writers did not meet"
	if ((wave == 1)); then
		sql mix "REINDEX INDEX CONCURRENTLY items_month" >/dev/null &
		reindex_pid=$!
		tap_tx_wait_blocked mix 1 virtualxid || bail "reindex did not meet writer"
	fi
	tap_tx_release gate
	wait "$facts_pid" || bail "fact writer"
	wait "$lookup_pid" || bail "lookup writer"
	if ((wave == 1)); then wait "$reindex_pid" || bail "reindex"; fi
	sql mix "VACUUM (FREEZE, ANALYZE) facts, parents, mappings" >/dev/null || bail "vacuum"
}

checkpoint initial
parity "initial per-fact" items_day "$(rollup 2025-01-03 2025-03-19 per_fact)"
parity "initial per-fact" items_month "$(rollup 2025-01-01 2025-06-30 per_fact)"

# Granule whose list elements are all excluded by the lookup filter while empty-list rows remain.
sql mix "INSERT INTO facts
 SELECT $rows+900000+i, 64, date '2025-07-01', 'filtered', 'a0', 1,
  CASE WHEN i%2=0 THEN '{\"items\":[]}'::jsonb
   ELSE '{\"items\":[{\"category\":\"unmatched\",\"subrating\":\"s0\",\"score\":5,\"polarity\":\"up\",\"mapped\":false}]}'::jsonb END
 FROM generate_series(1,256) i" >/dev/null || bail "filtered-list granule"
check "filtered-list granule drains asynchronously" wait_for drained 30
check "filtered-list granule has no worker failures" test "$(sql mix "SELECT count(*) FROM sift.workers WHERE failures_total>0")" = 0

small_round 16
small_round 128
wave 1
checkpoint reindexed

sql mix "CHECKPOINT" "INSERT INTO facts SELECT * FROM sample(0)" >/dev/null || bail "committed before crash"
tap_tx_hold mix victim "BEGIN; DELETE FROM facts WHERE id=0"
pid=$(tap_tx_pgpid victim)
[[ $pid =~ ^[1-9][0-9]+$ ]] || bail "victim pid"
SIFT_TMP=$(dir mix) leak_expect 1 "PID $pid.*terminated by signal 9"
kill -9 "$pid" || bail "kill backend"
tap_tx_release victim
wait_for "[[ ! -e $(dir mix)/data/postmaster.pid ]]" 30 || bail "postmaster exit"
node_start mix || bail "crash recovery"
check "recovery preserves only committed writes" test "$(sql mix "SELECT count(*) FROM facts WHERE id=0")" = 1
checkpoint recovered
wave 2
checkpoint after_vacuum

sql mix "INSERT INTO facts SELECT * FROM sample($rows+64*$batches+1)" >/dev/null || bail "tail insert"
settled() { drained && [[ $(sql mix "SELECT l0_parts FROM sift.status('facts_col')") = 0 ]]; }
check "base merge leaves no L0 parts or slabs" wait_for settled 30
check "no failed steps after the merge" test "$(sql mix "SELECT count(*) FROM sift.workers WHERE failures_total>0 OR quarantined")" = 0
claims() { grep -c 'sift derived claim=' "$(dir mix)/postgres.log"; }
before=$(claims)
changed() { [[ $(claims) != "$before" ]]; }
quiet() { ! wait_for changed 4; }
check "no further refresh over a full idle delay" quiet
check "parallel maintenance helpers ran" grep -Eq 'sift test: launched [1-9][0-9]* PG parallel helpers' "$(dir mix)/postgres.log"
check "only the intentional backend crash" test "$(node_log mix | grep -c 'terminated by signal')" = 1
check "no errors or invariant failures" test "$(node_log mix | grep -Ec 'ERROR:|SIFT_INVARIANT|invariant failed')" = 0
check "no ranked cell code invariant failure" test "$(node_log mix | grep -c 'ranked cell code')" = 0
node_stop mix

if [[ -n $oldroot ]]; then
	node_init swap 2 "$WAL_CONF
shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 1
sift.maintenance_naptime = 200
sift.derived_refresh_delay = '0ms'
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0"
	lib=$(dir swap)/lib
	mkdir -p "$lib" && cp "$oldroot$(pg_config --pkglibdir)/pg_sift$DLSUFFIX" "$lib/" || bail "old library copy"
	node_conf swap "dynamic_library_path = '$lib:\$libdir'"
	node_start swap || bail "start swap"
	sql swap <<'SQL' >/dev/null || bail "swap build on old library"
CREATE EXTENSION pg_sift;
CREATE TABLE sw_items(id int PRIMARY KEY, tag text, code text, active bool NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sw_items SELECT i, NULL::text, 'k'||(i%64), true, i%19 FROM generate_series(1,2048) i;
VACUUM (FREEZE, ANALYZE) sw_items;
CREATE INDEX sw_col ON sw_items USING sift_col(id, tag, code, active, val) WITH (preagg='off');
CREATE INDEX sw_agg ON sw_items USING sift_preagg(tag, code) INCLUDE(val) WITH (granularity='part', refresh='async');
UPDATE sw_items SET val = val + 1 WHERE id <= 128;
SQL
	sw_drained() { [[ $(sql swap "SELECT NOT EXISTS (SELECT FROM sift_internal.maint_queue())") = t ]]; }
	check "old library initial refresh drains" wait_for sw_drained 30
	cp "$newroot$(pg_config --pkglibdir)/pg_sift$DLSUFFIX" "$lib/pg_sift$DLSUFFIX.new" &&
		mv "$lib/pg_sift$DLSUFFIX.new" "$lib/pg_sift$DLSUFFIX" || bail "library swap"
	sql swap "INSERT INTO sw_items SELECT 2048+i, 't'||(i%4), 'new'||i, true, i FROM generate_series(1,64) i" >/dev/null || bail "post-swap insert"
	check "post-swap refresh drains without restart" wait_for sw_drained 30
	crash swap
	node_start swap || bail "swap crash recovery"
	check "post-swap crash recovery keeps rows and no worker failures" test "$(sql swap "SELECT count(*) FROM sw_items")|$(sql swap "SELECT count(*) FROM sift.workers WHERE failures_total>0")" = "2112|0"
	check "post-swap log has no unexpected signals or errors" test "$(node_log swap | grep -Ec 'terminated by signal|SIFT_INVARIANT|invariant failed')" = 0
	node_stop swap
else
	skip "library swap requires PostgreSQL 18"
	skip "library swap requires PostgreSQL 18"
	skip "library swap requires PostgreSQL 18"
	skip "library swap requires PostgreSQL 18"
fi
finish
