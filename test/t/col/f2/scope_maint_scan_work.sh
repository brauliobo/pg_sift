#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

plan 11
node_init m3b 0 "autovacuum = off
sift.async_maintenance = off
jit = off
temp_file_limit = -1
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start m3b || bail "start server"

# 1. >2,048 pairs stay resident (0 spills, probe=0, temp_file_limit=0) under normal maintenance_work_mem,
#    both serially and with parallel workers sharing the resident CSR pair map.
out=$(sql m3b 2>&1 <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_limits = 'f2_granule_rows=64';
SET maintenance_work_mem = '64MB';
CREATE TABLE facts(id int, entity_id int, day date, amount int) WITH (parallel_workers = 2);
INSERT INTO facts
SELECT i, (i % 4096), date '2025-01-01' + (i / 64), (i % 97) + 1
FROM generate_series(0, 8191) i;
VACUUM (FREEZE, ANALYZE) facts;
SET sift.test_par_workers = 0;
CREATE INDEX facts_base ON facts USING sift_col(id, entity_id, day, amount)
	WITH (key_order = 'day, id', preagg = 'off', track_changes = 'ctid');

CREATE TABLE links(entity_id int NOT NULL, group_id int NOT NULL);
INSERT INTO links SELECT i, i % 8 FROM generate_series(0, 4095) i;
CREATE UNIQUE INDEX links_pairs ON links(group_id, entity_id);
VACUUM (FREEZE, ANALYZE) links;

SET temp_file_limit = 0;
SET client_min_messages = debug2;
CREATE INDEX facts_scope ON facts USING sift_scope(entity_id, day)
	WITH (pairs = 'links(entity_id, group_id) using links_pairs', measures = 'amount', refresh = 'manual');
RESET client_min_messages;
RESET temp_file_limit;

SET sift.agg_force = on;
CREATE TEMP TABLE expected AS
	SELECT l.group_id, count(*) AS cnt, sum(f.amount) AS total
	FROM facts f JOIN links l USING (entity_id) GROUP BY l.group_id;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE heap_ref AS
	SELECT l.group_id, count(*) AS cnt, sum(f.amount) AS total
	FROM facts f JOIN links l USING (entity_id) GROUP BY l.group_id;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT 'resident_parity',
	NOT EXISTS (TABLE expected EXCEPT ALL TABLE heap_ref) AND
	NOT EXISTS (TABLE heap_ref EXCEPT ALL TABLE expected),
	NOT EXISTS (SELECT FROM sift.check('facts_scope'));
DROP TABLE expected, heap_ref;
DROP INDEX facts_scope;

SET max_parallel_maintenance_workers = 2;
SET sift.test_limits = 'f2_granule_rows=64,scope_build_mem_min=1048576';
SET client_min_messages = debug1;
CREATE INDEX facts_scope_par ON facts USING sift_scope(entity_id, day)
	WITH (pairs = 'links(entity_id, group_id) using links_pairs', measures = 'amount', refresh = 'manual');
RESET client_min_messages;
SET max_parallel_maintenance_workers = 0;

SET sift.agg_force = on;
CREATE TEMP TABLE expected AS
	SELECT l.group_id, count(*) AS cnt, sum(f.amount) AS total
	FROM facts f JOIN links l USING (entity_id) GROUP BY l.group_id;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE heap_ref AS
	SELECT l.group_id, count(*) AS cnt, sum(f.amount) AS total
	FROM facts f JOIN links l USING (entity_id) GROUP BY l.group_id;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT 'par_resident_parity',
	NOT EXISTS (TABLE expected EXCEPT ALL TABLE heap_ref) AND
	NOT EXISTS (TABLE heap_ref EXCEPT ALL TABLE expected),
	NOT EXISTS (SELECT FROM sift.check('facts_scope_par'));
DROP TABLE expected, heap_ref;
DROP INDEX facts_scope_par;
SQL
) || bail "resident build: $out"

check "4096 pairs stay resident (probe=0, 0 temp files) in serial build" \
	grep -q 'scope pair build: .*probe=0 .*members=4096 keys=8 rows=4096 .*temp_read=0 temp_written=0' <<<"$out"
check "resident serial build matches heap and passes sift.check" \
	grep -qx 'resident_parity|t|t' <<<"$out"
check "4096 pairs stay resident and share cleanly in parallel build" \
	grep -qx 'par_resident_parity|t|t' <<<"$out"

# 2. Single decode per member column on cuts (src_runs + granule_cut on mixed granules)
#    during the build scan (after scope span claim).
max_member_decodes=$(awk '
	/scope span claim/ { in_scan = 1 }
	in_scan && /scope member decode:/ {
		k = $5 " " $6
		if (++seen[k] > max) max = seen[k]
		total++
	}
	END { printf "%d %d\n", total + 0, max + 0 }
' <<<"$out")
total_dec=${max_member_decodes%% *}
max_dec=${max_member_decodes##* }
check "member column decoded once per mixed granule in build scan (total=$total_dec)" test "$total_dec" -eq 128
check "member column decoded at most once per granule on cuts (got max=$max_dec)" test "$max_dec" -eq 1

# 3. Tight-budget spill path (maintenance_work_mem=1MB, 8192 pairs > 4096-pair run_limit)
#    spills cleanly (probe=1) with exact heap parity.
out=$(sql m3b 2>&1 <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
SET maintenance_work_mem = '1MB';
INSERT INTO links SELECT i, i % 8 FROM generate_series(4096, 8191) i;
VACUUM (FREEZE, ANALYZE) links;
SET client_min_messages = debug1;
CREATE INDEX facts_scope_spill ON facts USING sift_scope(entity_id, day)
	WITH (pairs = 'links(entity_id, group_id) using links_pairs', measures = 'amount', refresh = 'manual');
RESET client_min_messages;

SET sift.agg_force = on;
CREATE TEMP TABLE expected AS
	SELECT l.group_id, count(*) AS cnt, sum(f.amount) AS total
	FROM facts f JOIN links l USING (entity_id) GROUP BY l.group_id;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE heap_ref AS
	SELECT l.group_id, count(*) AS cnt, sum(f.amount) AS total
	FROM facts f JOIN links l USING (entity_id) GROUP BY l.group_id;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT 'spill_parity',
	NOT EXISTS (TABLE expected EXCEPT ALL TABLE heap_ref) AND
	NOT EXISTS (TABLE heap_ref EXCEPT ALL TABLE expected),
	NOT EXISTS (SELECT FROM sift.check('facts_scope_spill'));
SELECT 'probed_unit', sift._test_scope_summary('probed', 42) LIKE '%failures=0';
DROP TABLE expected, heap_ref;
DROP INDEX facts_scope_spill;
SQL
) || bail "spill build: $out"

check "tight budget spills cleanly to paged pair map (probe=1)" \
	grep -q 'scope pair build: .*probe=1 .*members=8192 keys=8 rows=8192 ' <<<"$out"
check "spilled pair map build matches heap and passes sift.check" \
	grep -qx 'spill_parity|t|t' <<<"$out"
check "paged pair map unit probe check passes" \
	grep -qx 'probed_unit|t' <<<"$out"

# 4. Bounded distinct-string member cache in scope/mem.c: interleaved repeating text members
#    hit the distinct-string cache instead of re-looking up every row.
out=$(sql m3b 2>&1 <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
SET maintenance_work_mem = '64MB';
CREATE TABLE tfacts(id int, member_code text, day date, amount int);
INSERT INTO tfacts
SELECT i, 'ent_' || (i % 16), date '2025-01-01' + (i / 64), (i % 50) + 1
FROM generate_series(0, 1023) i;
VACUUM (FREEZE, ANALYZE) tfacts;
CREATE INDEX tfacts_base ON tfacts USING sift_col(id, member_code, day, amount)
	WITH (key_order = 'day, id', preagg = 'off', track_changes = 'ctid');

CREATE TABLE tlinks(member_code text NOT NULL, group_id int NOT NULL);
INSERT INTO tlinks SELECT 'ent_' || i, i % 4 FROM generate_series(0, 15) i;
CREATE UNIQUE INDEX tlinks_pairs ON tlinks(group_id, member_code);
VACUUM (FREEZE, ANALYZE) tlinks;

SET client_min_messages = debug2;
CREATE INDEX tfacts_scope ON tfacts USING sift_scope(member_code, day)
	WITH (pairs = 'tlinks(member_code, group_id) using tlinks_pairs', measures = 'amount', refresh = 'manual');
RESET client_min_messages;

SET sift.agg_force = on;
CREATE TEMP TABLE expected AS
	SELECT l.group_id, count(*) AS cnt, sum(f.amount) AS total
	FROM tfacts f JOIN tlinks l USING (member_code) GROUP BY l.group_id;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE heap_ref AS
	SELECT l.group_id, count(*) AS cnt, sum(f.amount) AS total
	FROM tfacts f JOIN tlinks l USING (member_code) GROUP BY l.group_id;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT 'text_parity',
	NOT EXISTS (TABLE expected EXCEPT ALL TABLE heap_ref) AND
	NOT EXISTS (TABLE heap_ref EXCEPT ALL TABLE expected),
	NOT EXISTS (SELECT FROM sift.check('tfacts_scope'));
SQL
) || bail "text member build: $out"

cache_stats=$(awk '
	/scope mem str cache:/ {
		for (i = 1; i <= NF; i++) {
			if ($i ~ /^n=/) n += substr($i, 3) + 0
			else if ($i ~ /^lookups=/) l += substr($i, 9) + 0
			else if ($i ~ /^hits=/) h += substr($i, 6) + 0
		}
		calls++
	}
	END { printf "%d %d %d %d\n", calls + 0, n + 0, l + 0, h + 0 }
' <<<"$out")
read -r c_calls c_n c_lookups c_hits <<<"$cache_stats"
diag "text member cache: calls=$c_calls n=$c_n lookups=$c_lookups hits=$c_hits"
check "interleaved text members hit distinct-string cache (hits > 0)" test "$c_calls" -gt 0 -a "$c_hits" -gt 0
check "distinct-string cache bounds lookups to distinct values per granule (lookups=$c_lookups < n=$c_n)" \
	test "$c_lookups" -gt 0 -a "$c_lookups" -le $((c_calls * 16))
check "text member scope build matches heap and passes sift.check" \
	grep -qx 'text_parity|t|t' <<<"$out"

finish
