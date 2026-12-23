#!/usr/bin/env bash
# Caught-up physical streaming standby (0 B replay lag, sift.standby_conflicts = on) must allow
# horizon-safe tail relocation and tail truncation across sift_col, sift_preagg, and sift_scope
# without leaving permanent free-space bloat or breaking concurrent hot-standby queries.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7

node_init primary 2 "wal_level = replica
max_wal_senders = 4
max_replication_slots = 4
wal_keep_size = 256MB
hot_standby = on
autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.standby_conflicts = on
sift.maintenance_naptime = '200ms'"
node_start primary || bail "primary start failed"

sql primary "CREATE EXTENSION pg_sift" \
	"CREATE TABLE dims (k1 int NOT NULL, k2 int NOT NULL, PRIMARY KEY (k1, k2))" \
	"INSERT INTO dims SELECT g, g FROM generate_series(1, 2048) g" \
	"CREATE TABLE facts (id int NOT NULL, k1 int NOT NULL, d1 date NOT NULL, c1 text NOT NULL, c2 int NOT NULL) WITH (autovacuum_enabled = off)" \
	"INSERT INTO facts SELECT g, ((g - 1) % 2048) + 1, DATE '2025-01-01' + ((g - 1) / 2048), 'v' || ((g * 7) % 64) || '_' || md5(g::text), g % 1000 FROM generate_series(1, 32768) g" \
	"CREATE INDEX col_idx ON facts USING sift_col (id, k1, d1, c1, c2) WITH (key_order = 'k1, d1', preagg = 'off')" \
	"CREATE INDEX preagg_a ON facts USING sift_preagg (k1, d1, c1) WITH (base = 'col_idx', granularity = 'part', measures = 'count(*), sum(c2)', refresh = 'manual')" \
	"CREATE INDEX scope_a ON facts USING sift_scope (k1, d1) WITH (base = 'col_idx', pairs = 'dims(k1, k2) using dims_pkey', dims = 'auto', measures = 'c2', ring_cols = 'id, c2', topk = 16, refresh = 'manual')" \
	>/dev/null || bail "setup failed"

node_clone primary standby 3 "shared_preload_libraries = 'pg_sift'
hot_standby = on
hot_standby_feedback = off
max_standby_streaming_delay = '2s'
wal_receiver_status_interval = '1s'"
node_start standby || bail "standby start failed"
catchup primary standby || bail "initial catchup failed"

# 3 write + promote + merge + maintain cycles under a caught-up streaming standby.
for cyc in 1 2 3; do
	base=$((cyc * 100000))
	dt="2025-0$((cyc + 1))-01"
	sql primary \
		"INSERT INTO facts SELECT $base + g, ((g - 1) % 2048) + 1, DATE '$dt' + ((g - 1) / 2048), 'v' || ((g * 7) % 64) || '_' || md5(($base + g)::text), g % 1000 FROM generate_series(1, 16384) g" \
		"SELECT * FROM sift.promote('col_idx')" \
		"SELECT * FROM sift.merge('col_idx', true)" \
		"SELECT * FROM sift.maintain('col_idx')" \
		"SELECT * FROM sift.maintain('preagg_a')" \
		"SELECT * FROM sift.maintain('scope_a')" >/dev/null || bail "cycle $cyc failed"
done

for _ in 1 2; do
	sql primary "SELECT txid_current()" \
		"SELECT * FROM sift.maintain('col_idx')" \
		"SELECT * FROM sift.maintain('preagg_a')" \
		"SELECT * FROM sift.maintain('scope_a')" >/dev/null || bail "idle maintain failed"
done
catchup primary standby || bail "catchup after maintain failed"

pol=$(sql primary "SELECT tail_policy FROM sift_internal.shrink_detail('col_idx')")
check "caught-up streaming standby uses standby_horizon tail_policy" test "$pol" == "standby_horizon"

col_row=$(sql primary "SELECT size_bytes, free_bytes, reusable_bytes, round(100.0 * free_bytes / NULLIF(size_bytes, 0), 2), coalesce(shrink_blocked_by, 'none') FROM sift.status() WHERE relation::text = 'col_idx'")
diag "col_idx status: $col_row"
col_ok=$(sql primary "SELECT round(100.0 * free_bytes / NULLIF(size_bytes, 0), 2) <= 20.00 FROM sift.status() WHERE relation::text = 'col_idx'")
col_shrunk=$(sql primary "SELECT last_shrink IS NOT NULL FROM sift.space('col_idx')")
check "sift_col shrinks under caught-up streaming standby (free_pct <= 20%, last_shrink set)" test "$col_ok|$col_shrunk" == "t|t"

pa_ok=$(sql primary "SELECT round(100.0 * free_bytes / NULLIF(size_bytes, 0), 2) <= 20.00 AND coalesce(shrink_blocked_by, '') <> 'standby' FROM sift.status() WHERE relation::text = 'preagg_a'")
pa_shrunk=$(sql primary "SELECT last_shrink IS NOT NULL FROM sift.space('preagg_a')")
check "sift_preagg shrinks under caught-up streaming standby (free_pct <= 20%, last_shrink set)" test "$pa_ok|$pa_shrunk" == "t|t"

# Concurrent standby queries while primary runs another write + compact + tail-shrink cycle.
S=$(dir standby)
stop_file="$S/stop_reader"
err_file="$S/reader.err"
: >"$err_file"
(
	while [[ ! -f "$stop_file" ]]; do
		out=$(psql -X -At -v ON_ERROR_STOP=1 -h "$(node_sock standby)" -p "$(port standby)" -U postgres -d postgres \
			-c "SELECT k1, count(*), sum(c2) FROM facts WHERE k1 BETWEEN 1 AND 32 GROUP BY k1" \
			-c "SELECT d.k2, f.c1, count(*), sum(f.c2) FROM facts f JOIN dims d ON d.k1 = f.k1 WHERE d.k2 BETWEEN 1 AND 16 GROUP BY d.k2, f.c1" 2>&1 >/dev/null) || {
			if [[ "$out" != *"canceling statement due to conflict with recovery"* ]]; then
				printf '%s\n' "$out" >>"$err_file"
			fi
		}
	done
) &
reader_pid=$!

sql primary \
	"INSERT INTO facts SELECT 400000 + g, ((g - 1) % 2048) + 1, DATE '2025-05-01' + ((g - 1) / 2048), 'v' || ((g * 7) % 64) || '_' || md5((400000 + g)::text), g % 1000 FROM generate_series(1, 16384) g" \
	"SELECT * FROM sift.promote('col_idx')" \
	"SELECT * FROM sift.merge('col_idx', true)" \
	"SELECT txid_current()" \
	"SELECT * FROM sift.maintain('col_idx')" \
	"SELECT * FROM sift.maintain('preagg_a')" \
	"SELECT * FROM sift.maintain('scope_a')" >/dev/null || bail "concurrent shrink cycle failed"
catchup primary standby || bail "catchup after concurrent cycle failed"

touch "$stop_file"
wait "$reader_pid" || true
check "concurrent standby queries hit zero read/corruption errors during primary tail-shrink" \
	test ! -s "$err_file"

chk=$(sql primary "SELECT (SELECT count(*) FROM sift.check('col_idx', true)) + (SELECT count(*) FROM sift.check('preagg_a', true)) + (SELECT count(*) FROM sift.check('scope_a', true))")
check "sift.check(true) is 0 across col_idx, preagg_a, and scope_a" test "$chk" == "0"

p_col=$(sql primary "SELECT md5(string_agg(k1 || ':' || cnt || ':' || s, ',' ORDER BY k1)) FROM (SELECT k1, count(*)::bigint AS cnt, sum(c2)::bigint AS s FROM facts WHERE k1 BETWEEN 1 AND 128 GROUP BY k1) q")
s_col=$(sql standby "SELECT md5(string_agg(k1 || ':' || cnt || ':' || s, ',' ORDER BY k1)) FROM (SELECT k1, count(*)::bigint AS cnt, sum(c2)::bigint AS s FROM facts WHERE k1 BETWEEN 1 AND 128 GROUP BY k1) q")
check "primary and standby col_idx query results match exactly" test "$p_col" == "$s_col"

p_sc=$(sql primary "SELECT md5(string_agg(k2 || ':' || c1 || ':' || cnt || ':' || s, ',' ORDER BY k2, c1)) FROM (SELECT d.k2, f.c1, count(*)::bigint AS cnt, sum(f.c2)::bigint AS s FROM facts f JOIN dims d ON d.k1 = f.k1 WHERE d.k2 BETWEEN 1 AND 64 GROUP BY d.k2, f.c1) q")
s_sc=$(sql standby "SELECT md5(string_agg(k2 || ':' || c1 || ':' || cnt || ':' || s, ',' ORDER BY k2, c1)) FROM (SELECT d.k2, f.c1, count(*)::bigint AS cnt, sum(f.c2)::bigint AS s FROM facts f JOIN dims d ON d.k1 = f.k1 WHERE d.k2 BETWEEN 1 AND 64 GROUP BY d.k2, f.c1) q")
check "primary and standby scope_a query results match exactly" test "$p_sc" == "$s_sc"

finish
