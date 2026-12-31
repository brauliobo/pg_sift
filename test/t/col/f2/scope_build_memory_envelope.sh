#!/usr/bin/env bash
# A scope summary build over 32,768 members, three text dimensions and wildcard JSON measures holds its whole envelope (pairs, scan, builder, output)
# within maintenance_work_mem at 4MB and 128MB with zero and two requested helpers: the builder admits its keys into what the rest of the build leaves.
# Every build visits each physical granule once, spills and reloads to the same answers as PostgreSQL, packs to a bounded size and verifies.
# The base index is built by one process and its rows are scattered over the granules, so every run spills the same large level-2 summaries.
# At 4MB the summaries written with the parts of a sift_col build stay within what the parts leave them.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
plan 7
node_init env 0 "autovacuum = off
sift.async_maintenance = off
min_parallel_table_scan_size = 0
max_parallel_workers = 2
max_parallel_workers_per_gather = 0
log_min_messages = debug1"
node_start env || bail "start failed"
sql env <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_limits='f2_granule_rows=128,rowbuf_rows=1024';
CREATE TABLE links(m int NOT NULL,k int NOT NULL,active bool NOT NULL);
CREATE UNIQUE INDEX direct ON links(m,k) WHERE active;
INSERT INTO links SELECT m,(m-1)/2048,true FROM generate_series(1,32768) m;
CREATE TABLE events WITH (parallel_workers=2) AS
SELECT i id,i m,date '2025-01-01'+i%31 AS day,i%5 kind,'v'||i%253 a,'v'||i%10 b,'v'||i%8 c,
 i%17 x,i%19 y,jsonb_build_object('p',i%7,'q',i%9) score FROM generate_series(1,32768) i ORDER BY i/256*5%129,i;
VACUUM (FREEZE,ANALYZE) events,links;
SET max_parallel_maintenance_workers=0;
CREATE INDEX base ON events USING sift_col(id,m,day,kind,a,b,c,x,y,score)
 WITH(key_order='m,day',paths='score.* float8',preagg='off',track_changes='ctid');
CREATE VIEW totals AS SELECT l.k,e.a,count(*) n,sum(e.y) s,sum((e.score->>'p')::float8) p
 FROM events e JOIN links l ON l.m=e.m AND l.active WHERE l.k IN (0,7) GROUP BY 1,2;
CREATE TABLE expected AS SELECT * FROM totals;
SQL

# "mode peak budget visits spilled packed diffs check": the envelope peak is the largest tree of the build in this backend
build() {
	sql env "SET maintenance_work_mem='$1'" "SET max_parallel_maintenance_workers=$2" \
		"SET sift.test_limits='f2_granule_rows=128'" "DROP INDEX IF EXISTS rollup" \
		"SELECT count(*) FROM sift._test_mem_highwater(true)" "SELECT count(*) FROM sift._test_f2_scope_build_stats(true)" \
		"CREATE INDEX rollup ON events USING sift_scope(m,day)
		 WITH(pairs='links(m,k) using direct',dims='kind,a,b,c',measures='x,y,score.*: [2, 4]',refresh='manual')" \
		"CREATE TEMP TABLE hw AS SELECT * FROM sift._test_mem_highwater(false)" \
		"CREATE TEMP TABLE st AS SELECT * FROM sift._test_f2_scope_build_stats(false)" \
		"CREATE TEMP TABLE live AS SELECT * FROM totals" \
		"SELECT concat_ws(' ',st.last_mode,
			(SELECT max(peak) FROM hw WHERE scope IN ('scope_summary','scope_build')),
			pg_size_bytes(current_setting('maintenance_work_mem')),
			st.physical_granule_visits,st.runs+st.l2_spills,(SELECT bytes FROM sift.scope_stats('rollup')),
			(SELECT count(*) FROM (TABLE live EXCEPT ALL TABLE expected) a)+(SELECT count(*) FROM (TABLE expected EXCEPT ALL TABLE live) b),
			(SELECT count(*) FROM sift.check('rollup',true))) FROM st" | tail -1
}

granules=$(sql env "SELECT sum(granules) FROM sift.parts('base')") || bail "granules"
declare -A mode peak budget visits spilled packed diffs chk
for mem in 4MB 128MB; do
	for w in 0 2; do
		out=$(build "$mem" "$w") || bail "build at $mem with $w helpers failed"
		read -r mode[$mem/$w] peak[$mem/$w] budget[$mem/$w] visits[$mem/$w] spilled[$mem/$w] packed[$mem/$w] diffs[$mem/$w] chk[$mem/$w] <<<"$out"
		diag "$mem/$w: $out"
	done
done
log=$(dir env)/participants
node_log env >"$log"
par=$(awk '/sift scope build: participant granules/ {
	split($0, a, /peak bytes = |, budget = /); n++; sum += a[2]; if (a[2] > a[3]) over = 1 }
	END { print n + 0, sum + 0, over + 0 }' "$log")
read -r nparticipants par_sum par_over <<<"$par"
diag "granules=$granules participants=$nparticipants peak_sum=$par_sum over=$par_over"

ok=1
for b in 4MB/0 4MB/2 128MB/0; do ((peak[$b] <= budget[$b])) || ok=0; done
check "serial builds hold the whole build within maintenance_work_mem (4MB: ${peak[4MB/0]} B, 128MB: ${peak[128MB/0]} B)" test "$ok" = 1
check "the parallel build runs three participants, each within its share, all together within maintenance_work_mem" \
	test "${mode[128MB/2]}" = parallel -a "$nparticipants" = 3 -a "$par_over" = 0 -a $((par_sum + peak[128MB/2])) -le "${budget[128MB/2]}"
ok=1
for b in 4MB/0 4MB/2 128MB/0 128MB/2; do ((visits[$b] == granules)) || ok=0; done
check "every build visits each of the $granules physical granules once" test "$ok" = 1
check "the 4MB builds spill and reload (${spilled[4MB/0]} runs and spills)" test "${spilled[4MB/0]}" -gt 0 -a "${spilled[4MB/2]}" -gt 0
ok=1
for b in 4MB/0 4MB/2 128MB/2; do ((packed[$b] * 8 <= packed[128MB/0] * 9)) || ok=0; done
check "packed summaries stay within 1/8 of the unconstrained serial one (${packed[128MB/0]} B)" test "$ok" = 1
ok=1
for b in 4MB/0 4MB/2 128MB/0 128MB/2; do [[ ${diffs[$b]} == 0 && ${chk[$b]} == 0 ]] || ok=0; done
check "every build answers as PostgreSQL and verifies" test "$ok" = 1

inline=$(sql env "SET maintenance_work_mem='4MB'" "SET max_parallel_maintenance_workers=0" \
	"SET sift.test_limits='f2_granule_rows=128,rowbuf_rows=1024'" \
	"CREATE TABLE wide AS SELECT i id,1+i%32768 m,date '2025-01-01'+i%31 AS day,i%5 kind,'v'||i%250 a,i%17 x,i%19 y FROM generate_series(1,200000) i" \
	"VACUUM (FREEZE,ANALYZE) wide" "SELECT count(*) FROM sift._test_mem_highwater(true)" \
	"CREATE INDEX wide_scoped ON wide USING sift_col(id,m,day,kind,a,x,y) WITH(key_order='m,id',scope='k: m -> links(m,k)')" \
	"SELECT concat_ws(' ',(SELECT max(peak) FROM sift._test_mem_highwater(false) WHERE scope IN ('scope_inline','scope_build')),
		(regexp_match(sift._test_f2_scope_info('wide_scoped',0),'fused=([0-9]+)'))[1],(SELECT count(*) FROM sift.check('wide_scoped',true)))" | tail -1) ||
	bail "inline build failed"
read -r inline_peak inline_fused inline_chk <<<"$inline"
share=$((4194304 * 3 / 4))
diag "inline: peak=$inline_peak share=$share fused=$inline_fused check=$inline_chk"
check "summaries written with the parts hold within the $share B the parts leave them ($inline_peak B)" \
	test "$inline_fused" = 1 -a "$inline_peak" -le "$share" -a "$inline_chk" = 0

finish
