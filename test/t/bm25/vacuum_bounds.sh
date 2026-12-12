#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# One VACUUM of a BM25 index stays within what maintenance_work_mem, autovacuum_work_mem and temp_file_limit allow, whatever the size of the index: a VACUUM someone runs merges the index to one segment
# (sift.vacuum_rewrite_limit holds an autovacuum pass back, not that VACUUM), writes temporary files within 2.5 times the limit (the segments it merges are streamed, not dumped to runs), holds memory that does not follow the
# rows (the same peak at 1x, 2x and 4x, slope at most 2 B/row of the counted scopes and 8 B/row of the resident peak, which counts the pages the rewrite touches), leaves the file within twice the live segments, copies at most
# the limit of the file in the space step, and a merge that fails, is cancelled or whose backend is terminated leaves no temporary file; an autovacuum worker takes its budget from autovacuum_work_mem.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 31
ROWS=$(knob SIFT_BMV_ROWS 50000 25000)
LIMIT=2
MB=1048576

node_init bb 58 "autovacuum = off
sift.async_maintenance = off
shared_buffers = 64MB
max_wal_size = 256MB
temp_file_limit = -1"
node_start bb || bail "start failed"
sql bb "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "extension failed"

# a table of N rows of 20 terms, vacuumed of its heap pages' bits; its BM25 index in SEGS segments is built by index_of
make_table() {
	local n=$1 name=$2
	sql bb "CREATE TABLE $name (id int PRIMARY KEY, body text) WITH (autovacuum_enabled = off)" \
		"INSERT INTO $name SELECT i, (SELECT string_agg('w' || ((i * 7 + j * 13) % 3000) || ' x' || ((i + j) % 500), ' ') FROM generate_series(1, 20) j) FROM generate_series(1, $n) i" \
		"VACUUM (INDEX_CLEANUP off, TRUNCATE off) $name" >/dev/null || bail "table $name failed"
}
index_of() {
	local name=$1 segs=${2:-16}
	sql bb "DROP INDEX IF EXISTS ${name}_i" "SET max_parallel_maintenance_workers = 0" \
		"CREATE INDEX ${name}_i ON $name USING sift (body) WITH (build_segments = $segs, vacuum_segments = 1)" >/dev/null || bail "index of $name failed"
}

declare -A M
# measure KEY TABLE MEM: VACUUM in a backend of its own, with CPU time and counted and resident peaks.
measure() {
	local n=$1 name=$2 mem=$3 line metrics k v
	metrics=$(sql bb <<EOF
SET max_parallel_maintenance_workers = 0; SET maintenance_work_mem = '$mem'; SET sift.vacuum_rewrite_limit = 0;
CREATE TEMP TABLE before AS SELECT gen FROM sift.segments('${name}_i');
SELECT pg_stat_force_next_flush() AS flush \gset
SELECT temp_bytes AS t0 FROM pg_stat_database WHERE datname = current_database() \gset
SELECT sift._test_thp_disable() AS thp \gset
SELECT count(*) AS alloc FROM sift._test_malloc_stats(true) \gset
SELECT pg_backend_pid() AS pid \gset
\\setenv PID :pid
SELECT sift._test_rss_peak_start() AS base \gset
SELECT clock_timestamp() AS ts0 \gset
\\! sed 's/.*) //' /proc/\$PID/stat | awk -v k=cpu0 '{ print k "|" (\$12 + \$13) }'
VACUUM $name;
\\! sed 's/.*) //' /proc/\$PID/stat | awk -v k=cpu1 '{ print k "|" (\$12 + \$13) }'
SELECT 'ms', (extract(epoch FROM clock_timestamp() - :'ts0'::timestamptz) * 1000)::int;
SELECT 'rss', sift._test_rss_peak_stop() - :base;
SELECT pg_stat_force_next_flush() AS flush \gset
SELECT 'temp', temp_bytes - :t0 FROM pg_stat_database WHERE datname = current_database();
SELECT 'exact', sum(peak) FROM sift._test_mem_highwater() WHERE parent IS NULL;
SELECT 'merge', coalesce(max(peak), 0) FROM sift._test_mem_highwater() WHERE scope = 'bm25_merge';
SELECT 'rewritten', coalesce(sum(bytes), 0) FROM sift.segments('${name}_i') WHERE gen NOT IN (SELECT gen FROM before);
SELECT 'segs', count(*) FROM sift.segments('${name}_i') WHERE kind = 'immutable';
SELECT 'live', sum(bytes) FROM sift.segments('${name}_i');
SELECT 'file', pg_relation_size('${name}_i');
EOF
	) || bail "VACUUM $name failed"
	while IFS='|' read -r k v; do M[$n.$k]=$v; done <<<"$metrics"
	M[$n.cpu]=$(( (M[$n.cpu1] - M[$n.cpu0]) * 1000 / $(getconf CLK_TCK) ))
	line="$name: ${M[$n.ms]} ms, cpu ${M[$n.cpu]} ms, rss ${M[$n.rss]} kB, exact ${M[$n.exact]} B, merge ${M[$n.merge]} B, temp ${M[$n.temp]} B, rewrote ${M[$n.rewritten]} B, ${M[$n.segs]} segments ${M[$n.live]} B, file ${M[$n.file]} B"
	diag "$line"
}

R1=$ROWS R2=$((2 * ROWS)) R4=$((4 * ROWS))
for n in $R1 $R2 $R4; do
	make_table "$n" "t$n"
	index_of "t$n"
	sql bb "DELETE FROM t$n WHERE id % 3 = 0" >/dev/null || bail "delete failed"
	measure "$n" "t$n" 1MB
done
BOUND=$((LIMIT * MB))
out="rewritten $(for n in $R1 $R2 $R4; do printf '%s ' "${M[$n.rewritten]}"; done) bound $((2 * BOUND))"
check "one VACUUM merges the index to one segment at 1x, 2x and 4x (sift.vacuum_rewrite_limit 0: no limit)" \
	test "${M[$R1.segs]}" -eq 1 -a "${M[$R2.segs]}" -eq 1 -a "${M[$R4.segs]}" -eq 1
out="temp $(for n in $R1 $R2 $R4; do printf '%s ' "${M[$n.temp]}"; done) bound $((5 * BOUND / 2))"
check "its temporary files stay within 2.5 times the limit at 1x, 2x and 4x" \
	awk -v a="${M[$R1.temp]}" -v b="${M[$R2.temp]}" -v c="${M[$R4.temp]}" -v m=$((5 * BOUND / 2)) 'BEGIN { exit !(a <= m && b <= m && c <= m) }'
out="exact ${M[$R1.exact]} ${M[$R2.exact]} ${M[$R4.exact]} bytes, budget $MB"
check "counted VACUUM memory stays within 1 MiB at every scale" \
	awk -v a="${M[$R1.exact]}" -v b="${M[$R2.exact]}" -v c="${M[$R4.exact]}" -v cap="$MB" \
		'BEGIN { exit !(a > 0 && b > 0 && c > 0 && a <= cap && b <= cap && c <= cap) }'
out="exact ${M[$R1.exact]} ${M[$R2.exact]} ${M[$R4.exact]}"
check "the memory it counts is the same at 4x as at 1x (at most 1.15 times)" \
	awk -v a="${M[$R1.exact]}" -v c="${M[$R4.exact]}" 'BEGIN { exit !(c <= 1.15 * a) }'
check "... and grows at most 2 B/row" \
	awk -v a="${M[$R1.exact]}" -v c="${M[$R4.exact]}" -v r=$((R4 - R1)) 'BEGIN { exit !((c - a) / r <= 2) }'
out="rss ${M[$R1.rss]} ${M[$R2.rss]} ${M[$R4.rss]} kB"
if [[ -z ${SIFT_PRELOAD:-} ]]; then
	check "its resident peak grows at most 8 B/row" \
		awk -v a="${M[$R1.rss]}" -v c="${M[$R4.rss]}" -v r=$((R4 - R1)) 'BEGIN { exit !((c - a) * 1024 / r <= 8) }'
else
	skip 1 "a sanitizer's quarantine holds the freed chunks, so the resident peak follows what the rewrite freed (the counted scopes are judged)"
fi
out="cpu ms ${M[$R1.cpu]} ${M[$R2.cpu]} ${M[$R4.cpu]}"
check "its CPU time grows at most 5.5 times over 4x the rows" \
	awk -v a="${M[$R1.cpu]}" -v c="${M[$R4.cpu]}" 'BEGIN { exit !(c <= 5.5 * (a < 20 ? 20 : a)) }'
out="file ${M[$R1.file]} ${M[$R2.file]} ${M[$R4.file]} live ${M[$R1.live]} ${M[$R2.live]} ${M[$R4.live]}"
check "the file stays within twice the live segments at every size" \
	awk -v a="${M[$R1.file]}" -v b="${M[$R2.file]}" -v c="${M[$R4.file]}" -v x="${M[$R1.live]}" -v y="${M[$R2.live]}" -v z="${M[$R4.live]}" \
	'BEGIN { exit !(a <= 2 * x && b <= 2 * y && c <= 2 * z) }'

# Two inputs, with positions large enough to fill a decoded block at every scale.
dense() {
	local n=$1 name=dense$1 half=$((n / 2))
	sql bb <<EOF >/dev/null || bail "dense positions fixture $name failed"
SET max_parallel_maintenance_workers = 0;
CREATE TABLE $name (id int PRIMARY KEY, body text) WITH (autovacuum_enabled = off);
INSERT INTO $name SELECT i, repeat('needle filler ', 16000) || ' unique' || i FROM generate_series(1, $half) i;
CREATE INDEX ${name}_i ON $name USING sift (body) WITH (vacuum_segments = 1);
INSERT INTO $name SELECT i, repeat('needle filler ', 16000) || ' unique' || i FROM generate_series($((half + 1)), $n) i;
SELECT sift.promote('${name}_i') AS promoted \gset
DELETE FROM $name WHERE id % 5 = 0;
EOF
	test "$(sql bb "SELECT count(*) FROM sift.segments('${name}_i') WHERE kind = 'immutable'")" = 2 || bail "expected two dense inputs"
	measure "$name" "$name" 2MB
}
for n in 64 128 256; do dense "$n"; done
out="dense rewritten bytes ${M[dense64.rewritten]} ${M[dense128.rewritten]} ${M[dense256.rewritten]}"
check "VACUUM rewrites the two dense positional inputs at every scale" \
	test "${M[dense64.segs]} ${M[dense128.segs]} ${M[dense256.segs]}" = "1 1 1" -a "${M[dense64.rewritten]}" -gt 0
out="dense temporary bytes ${M[dense64.temp]} ${M[dense128.temp]} ${M[dense256.temp]}"
check "dense positional staging is the output and one position block of records, flat over scales" \
	awk -v a="${M[dense64.temp]}" -v b="${M[dense128.temp]}" -v c="${M[dense256.temp]}" \
		-v x="${M[dense64.rewritten]}" -v y="${M[dense128.rewritten]}" -v z="${M[dense256.rewritten]}" \
		'BEGIN { a -= x; b -= y; c -= z; lo = a < b ? (a < c ? a : c) : (b < c ? b : c);
			hi = a > b ? (a > c ? a : c) : (b > c ? b : c); exit !(lo >= 0 && hi <= 1048576 && hi - lo <= 65536) }'
out="dense counted bytes ${M[dense64.exact]} ${M[dense128.exact]} ${M[dense256.exact]}"
check "counted dense VACUUM memory stays within 2 MiB at every scale" \
	awk -v a="${M[dense64.exact]}" -v b="${M[dense128.exact]}" -v c="${M[dense256.exact]}" -v cap="$BOUND" \
		'BEGIN { exit !(a > 0 && b > 0 && c > 0 && a <= cap && b <= cap && c <= cap) }'
out="dense RSS KiB ${M[dense64.rss]} ${M[dense128.rss]} ${M[dense256.rss]}"
if [[ -z ${SIFT_PRELOAD:-} ]]; then
	check "dense position readers keep resident memory within 2 MiB and flat within 256 KiB" \
		awk -v a="${M[dense64.rss]}" -v b="${M[dense128.rss]}" -v c="${M[dense256.rss]}" -v cap="$((BOUND / 1024))" \
			'BEGIN { exit !(a <= cap && b <= cap && c <= cap && b <= a + 256 && c <= a + 256) }'
else
	skip 1 "a sanitizer quarantine retains freed position buffers"
fi

# Updating every 26th row in each batch interleaves the superblocks of the resulting segments: their overlap depth grows with the rows.
overlap() {
	local n=$1 name=o$1
	overlap_depth=$(sql bb <<EOF
SET max_parallel_maintenance_workers = 0;
CREATE TABLE $name (id int PRIMARY KEY, body text) WITH (fillfactor = 15, autovacuum_enabled = off);
INSERT INTO $name
SELECT i, 'common phrase ' || (SELECT string_agg('w' || ((i * 7 + j * 13) % 3000) || ' x' || ((i + j) % 500), ' ')
                               FROM generate_series(1, 20) j)
FROM generate_series(1, $n) i;
CREATE INDEX ${name}_i ON $name USING sift (body) INCLUDE (id) WITH (write_buffer_limit = 128, vacuum_segments = 1);
SELECT format('UPDATE $name SET body = body || '' updated'' WHERE id %% 26 = %s', b)
FROM generate_series(0, 25) b \gexec
SELECT sift.promote('${name}_i') AS promoted \gset
DELETE FROM $name WHERE id % 5 < 2;
WITH s AS MATERIALIZED (SELECT sb_lo, sb_hi FROM sift.segments('${name}_i') WHERE kind = 'immutable')
SELECT max((SELECT count(*) FROM s b WHERE a.sb_lo BETWEEN b.sb_lo AND b.sb_hi)) FROM s a;
EOF
	) || bail "overlap fixture $name failed"
	diag "$name: overlap depth $overlap_depth"
	measure "$name" "$name" 2MB
}

O1=$(knob SIFT_BMV_OVERLAP_ROWS 2500 2500)
O2=$((2 * O1)) O4=$((4 * O1))
declare -a depths=()
for n in $O1 $O2 $O4; do
	overlap "$n"
	depths+=("$overlap_depth")
done
out="overlap depths ${depths[*]}, segments after VACUUM ${M[o$O1.segs]} ${M[o$O2.segs]} ${M[o$O4.segs]}"
check "VACUUM merges the overlapping segments at each scale" \
	test "${depths[0]}" -ge 12 -a "${depths[1]}" -ge 12 -a "${depths[2]}" -ge 12 \
	-a "${M[o$O1.segs]}" -eq 1 -a "${M[o$O2.segs]}" -eq 1 -a "${M[o$O4.segs]}" -eq 1
out="cpu ms ${M[o$O1.cpu]} ${M[o$O2.cpu]} ${M[o$O4.cpu]}"
check "overlapping segment VACUUM CPU time grows at most 5.5 times over 4x the rows and a deeper overlap" \
	awk -v a="${M[o$O1.cpu]}" -v c="${M[o$O4.cpu]}" 'BEGIN { exit !(c <= 5.5 * (a < 20 ? 20 : a)) }'
out="exact bytes ${M[o$O1.exact]} ${M[o$O2.exact]} ${M[o$O4.exact]}"
check "overlapping segment VACUUM alpha_mem stays within 1.15 under a 2 MB budget as the rows and the overlap depth grow" \
	awk -v a="${M[o$O1.exact]}" -v b="${M[o$O2.exact]}" -v c="${M[o$O4.exact]}" -v cap=$((2 * MB)) \
	'BEGIN { exit !(a > 0 && b > 0 && c > 0 && a <= cap && b <= cap && c <= cap && b <= 1.15 * a && c <= 1.15 * a) }'

parity=$(sql bb <<EOF
SET enable_seqscan = off;
SET max_parallel_maintenance_workers = 0;
CREATE TEMP VIEW matches AS
SELECT q, m.* FROM (VALUES ('common'), ('"common phrase"'), ('updated AND x7'), ('w17 OR x21')) AS queries(q)
CROSS JOIN LATERAL (SELECT id, sift.score(ctid) AS score FROM o$O4 WHERE body @@> q ORDER BY score DESC, id LIMIT 100) m;
CREATE TEMP TABLE merged AS SELECT * FROM matches;
SELECT sift.verify('o${O4}_i', true) AS verified \gset
DROP INDEX o${O4}_i;
CREATE INDEX o${O4}_i ON o$O4 USING sift (body) INCLUDE (id);
SELECT sift.verify('o${O4}_i', true) AS verified \gset
SELECT (SELECT count(*) FROM merged) > 0
       AND NOT EXISTS (TABLE merged EXCEPT ALL TABLE matches)
       AND NOT EXISTS (TABLE matches EXCEPT ALL TABLE merged);
EOF
) || bail "overlap parity check failed"
out=$parity check "the overlapping merge has the same ranked matches as a fresh index" test "$parity" = t

# the merge by several processes keeps to the budget: what its leader allocates (sift.test_build_peak) is within twice maintenance_work_mem at every size
declare -A Q W
par_peak() {
	local n=$1
	make_table "$n" "q$n"
	index_of "q$n"
	IFS='|' read -r "Q[$n]" "W[$n]" <<<"$(sql bb "SET sift.async_maintenance = off" "SET max_parallel_maintenance_workers = 2" "SET min_parallel_index_scan_size = 0" \
		"SET sift.test_range_bytes = 50000" "SET maintenance_work_mem = '1MB'" "SET sift.test_build_peak = 0" "SET sift.test_par_workers = 0" "SELECT sift.merge('q${n}_i', true)" \
		"SELECT pg_size_bytes(current_setting('sift.test_build_peak')), current_setting('sift.test_par_workers')" | tail -n 1)"
}
for n in $R1 $R2 $R4; do par_peak "$n"; done
out="leader peak ${Q[$R1]} ${Q[$R2]} ${Q[$R4]} B, workers ${W[$R1]} ${W[$R2]} ${W[$R4]}"
diag "$out"
check "the memory of a merge by several processes stays within twice maintenance_work_mem at 1x, 2x and 4x" \
	awk -v a="${Q[$R1]}" -v b="${Q[$R2]}" -v c="${Q[$R4]}" -v m=$((2 * MB)) -v x="${W[$R1]}" -v y="${W[$R2]}" -v z="${W[$R4]}" \
	'BEGIN { exit !(x > 0 && y > 0 && z > 0 && a > 0 && a <= m && b > 0 && b <= m && c > 0 && c <= m) }'

# a term of every document is staged in files for what it needs, by one merge: an index without positions whose terms occur once has no file for the checkpoints, the records or the frequencies of it
tmplog() { grep -c "temporary file:" "$(dir bb)/postgres.log"; }
emptylog() { grep -c "temporary file:.*size 0$" "$(dir bb)/postgres.log"; }
sql bb "SET max_parallel_maintenance_workers = 0" "CREATE TABLE p (id int PRIMARY KEY, body text) WITH (autovacuum_enabled = off)" \
	"INSERT INTO p SELECT i, 'common u' || i || ' v' || (i * 7919 % 100003) FROM generate_series(1, 150000) i" \
	"CREATE INDEX p_i ON p USING sift (body) WITH (positions = false, build_segments = 4, vacuum_segments = 1)" >/dev/null || bail "table p failed"
files0=$(tmplog) empty0=$(emptylog)
sql bb "SET max_parallel_maintenance_workers = 0" "SET maintenance_work_mem = '1MB'" "SET log_temp_files = 0" "SELECT sift.merge('p_i', true)" >/dev/null || bail "merge of p failed"
out="temporary files of the merge: $(($(tmplog) - files0)), empty: $(($(emptylog) - empty0))"
check "a merge opens no temporary file that stays empty" test "$(($(emptylog) - empty0))" -eq 0
check "... and at most 5 (the live docs, the dictionary and its index, the blob of the term of every document)" test "$(($(tmplog) - files0))" -le 5

# the same with positions and frequencies above one, the merge of the staged blocks of positions: the index answers as before
sql bb "SET max_parallel_maintenance_workers = 0" "CREATE TABLE pp (id int PRIMARY KEY, body text) WITH (autovacuum_enabled = off)" \
	"INSERT INTO pp SELECT i, 'common ' || CASE WHEN i % 3 = 0 THEN 'common ' ELSE '' END || 'u' || i || ' v' || (i * 7919 % 100003) FROM generate_series(1, 150000) i" \
	"CREATE INDEX pp_i ON pp USING sift (body) WITH (build_segments = 4, vacuum_segments = 1)" >/dev/null || bail "table pp failed"
ANS=$(sql bb "SELECT count(*) FROM pp WHERE body @@> 'common'")
sql bb "SET max_parallel_maintenance_workers = 0" "SET maintenance_work_mem = '1MB'" "SELECT sift.merge('pp_i', true)" >/dev/null || bail "merge of pp failed"
out="before $ANS after $(sql bb "SELECT count(*) FROM pp WHERE body @@> 'common'") verify $(sql bb "SELECT sift.verify('pp_i', true)")"
check "a merge with positions of a term of every document verifies and answers as before" \
	test "$(sql bb "SELECT count(*) FROM pp WHERE body @@> 'common'")" == "$ANS" -a -z "$(sql bb "SELECT sift.verify('pp_i', true)")"

# Interrupt the serial posting spool and the parallel range merge while each holds temporary files.
tmpfiles() { sql bb "SELECT count(*) FROM pg_ls_dir('base/pgsql_tmp', true, false)" | tail -n 1; }
rebuild() { index_of tl 16; }
GATE=45048
backend() { sql bb "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND classid = 0 AND objid = $GATE AND objsubid = 1 AND NOT granted AND pid IN (SELECT pid FROM pg_stat_activity WHERE leader_pid IS NULL)"; }
interrupt_merge() {
	local signal=$1 workers=$2 pid
	rebuild
	sess_open bb gate
	sess_say gate "SELECT pg_advisory_lock($GATE); \echo held"
	wait_for "grep -q '^held$' $(dir bb)/gate.out" 60 || bail "the controller did not hold the gate"
	PGOPTIONS="-c maintenance_work_mem=1MB -c sift.async_maintenance=off -c sift.test_phase_gate=$((GATE - 48)) -c max_parallel_maintenance_workers=$workers -c sift.test_range_bytes=2000 -c sift.test_segment_postings=256 -c sift.grouped_min_df=16" \
		psql -X -q -h "$(node_sock bb)" -p "$(port bb)" -U postgres -d "$(node_db bb)" \
		-c "SELECT sift.merge('tl_i', true)" >"$(dir bb)/merge.out" 2>&1 &
	pid=$!
	wait_for '[[ -n $(backend) ]]' 60 || bail "the merge did not reach the spill gate"
	[[ $(tmpfiles) -gt 0 ]] || bail "the gate was reached without a temporary file"
	sql bb "SELECT pg_${signal}_backend($(backend))" | grep -qx t || bail "the merge could not be interrupted"
	if wait "$pid"; then bail "the interrupted merge completed"; fi
	sess_close gate
}
make_table 3000 tl
sql bb "UPDATE tl SET body = 'common ' || body" >/dev/null || bail "common term setup failed"
rebuild
out=$(sql bb "SET maintenance_work_mem = '1MB'" "SET max_parallel_maintenance_workers = 2" "SET sift.test_range_bytes = 2000" "SET temp_file_limit = '4kB'" "SELECT sift.merge('tl_i', true)" 2>&1)
check "a merge past temp_file_limit fails" grep -qE 'temporary file size exceeds "?temp_file_limit' <<<"$out"
check "... and leaves no temporary file" test "$(tmpfiles)" == 0

interrupt_merge cancel 0
check "a cancelled merge leaves no temporary file" test "$(tmpfiles)" == 0
interrupt_merge terminate 0
check "a terminated merge leaves no temporary file" test "$(tmpfiles)" == 0
interrupt_merge cancel 2
check "a cancelled merge by several processes leaves no temporary file" test "$(tmpfiles)" == 0
interrupt_merge terminate 2
check "a terminated merge by several processes leaves no temporary file" test "$(tmpfiles)" == 0
rebuild
sql bb "SET maintenance_work_mem = '1MB'" "SELECT sift.merge('tl_i', true)" >/dev/null
out=$(sql bb "SELECT sift.verify('tl_i', true)")
check "the next merge is sound" test -z "$out"

# the space step of a VACUUM copies at most the limit, a round of the lock at a time: the index file shrinks by what it copied, the WAL it writes is that copy
SLIMIT=1
space_scale() {
	local n=$1 name=s$1 before after wal
	make_table "$n" "$name"
	index_of "$name"
	sql bb "SELECT sift.merge('${name}_i', true)" >/dev/null || bail "merge failed"
	before=$(sql bb "SELECT pg_relation_size('${name}_i')")
	wal=$(sql bb <<EOF | tail -n 1
SET sift.async_maintenance = off; SET sift.vacuum_rewrite_limit = $SLIMIT; SET maintenance_work_mem = '4MB';
SELECT pg_current_wal_insert_lsn() AS l0 \gset
VACUUM $name;
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'l0')::bigint;
EOF
	)
	after=$(sql bb "SELECT pg_relation_size('${name}_i')")
	M[$n.sbefore]=$before M[$n.safter]=$after M[$n.swal]=$wal
	diag "space rows $n: file $before -> $after B, WAL of the VACUUM $wal B"
}
S1=$((2 * ROWS)) S2=$((4 * ROWS)) S4=$((8 * ROWS))
for n in $S1 $S2 $S4; do space_scale "$n"; done
SBOUND=$((3 * SLIMIT * MB))
out="WAL ${M[$S1.swal]} ${M[$S2.swal]} ${M[$S4.swal]} bound $SBOUND"
check "the space step of one VACUUM copies no more than 3 times the limit at 1x, 2x and 4x (the WAL it writes)" \
	awk -v a="${M[$S1.swal]}" -v b="${M[$S2.swal]}" -v c="${M[$S4.swal]}" -v m=$SBOUND 'BEGIN { exit !(a <= m && b <= m && c <= m) }'
sql bb "SET sift.async_maintenance = off" "SET sift.vacuum_rewrite_limit = $SLIMIT" "VACUUM s$S4" >/dev/null
out="file ${M[$S4.safter]} then $(sql bb "SELECT pg_relation_size('s${S4}_i')")"
check "a second VACUUM goes on where the first stopped" test "$(sql bb "SELECT pg_relation_size('s${S4}_i')")" -le "${M[$S4.safter]}"
check "the index is intact after the rounds" test "$(sql bb "SELECT sift._test_check('s${S4}_i')")" == 0

# an autovacuum worker promotes the write buffer within autovacuum_work_mem, not within maintenance_work_mem
node_init av 59 "autovacuum = on
autovacuum_naptime = 1
autovacuum_vacuum_insert_threshold = 1000
autovacuum_work_mem = '1MB'
log_temp_files = 0
maintenance_work_mem = '1GB'
sift.async_maintenance = off
temp_file_limit = -1"
node_start av || bail "start of av failed"
sql av "CREATE EXTENSION pg_sift" "CREATE TABLE a (id int PRIMARY KEY, body text)" \
	"CREATE INDEX a_i ON a USING sift (body) WITH (write_buffer_limit = 262144)" >/dev/null || bail "setup of av failed"
t0=$(sql av "SELECT pg_stat_force_next_flush()" "SELECT temp_bytes FROM pg_stat_database WHERE datname = current_database()" | tail -n 1)
sql av "INSERT INTO a SELECT i, (SELECT string_agg('w' || ((i * 7 + j * 13) % 3000) || ' x' || ((i + j) % 500), ' ') FROM generate_series(1, 20) j) FROM generate_series(1, 40000) i" >/dev/null || bail "load failed"
vacuumed() { [[ -n $(sql av "SELECT last_autovacuum FROM pg_stat_user_tables WHERE relname = 'a'") ]]; }
wait_for vacuumed 120 || bail "autovacuum never vacuumed the table"
idle() { [[ $(sql av "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'autovacuum worker'") == 0 ]]; }
wait_for idle 120
t1=$(sql av "SELECT pg_stat_force_next_flush()" "SELECT temp_bytes FROM pg_stat_database WHERE datname = current_database()" | tail -n 1)
out="temp bytes before $t0 after $t1; segments $(sql av "SELECT count(*) FROM sift.segments('a_i')")"
check "the promotion of an autovacuum worker sorts within autovacuum_work_mem (its sort spills at 1 MB, not at 1 GB: over 1 MB of temporary files)" test "$((t1 - t0))" -ge "$MB"
finish
