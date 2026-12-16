#!/usr/bin/env bash
# Fast Format 1.11 BM25 status/health under 64+ sealed L0 write buffers:
# verifies O(free-list) space accounting, O(1) sealed wbuf header summaries,
# and dynamic Format 1.11 format_note (not hardcoded 1.7).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7

node_init f1st 71 "autovacuum = off
sift.async_maintenance = off"
node_start f1st || bail "start failed"
sql f1st "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "setup failed"

sql f1st "CREATE TABLE docs (id serial, body text) WITH (autovacuum_enabled = off)" \
	"CREATE INDEX docs_idx ON docs USING sift (body) WITH (write_buffer_limit = 64)" \
	"CREATE FUNCTION big(n int) RETURNS text LANGUAGE sql AS \$\$ SELECT string_agg('t' || n || 'x' || g, ' ') FROM generate_series(1, 12000) g \$\$" \
	"INSERT INTO docs (body) SELECT 'seed ' || big(0)" \
	"SELECT sift.promote('docs_idx')" \
	"INSERT INTO docs (body) SELECT 'seed2 ' || big(999)" \
	"SELECT sift.promote('docs_idx')" \
	"SELECT sift.merge('docs_idx', true)" \
	"SET sift.test_fail_pages = 1" \
	"SET client_min_messages = error" \
	"DO \$\$ BEGIN FOR i IN 1..70 LOOP INSERT INTO docs (body) SELECT 'l0 ' || big(i); END LOOP; END \$\$" \
	"RESET sift.test_fail_pages" >/dev/null || bail "sealing 70 L0 buffers failed"

st=$(sql f1st "CREATE FUNCTION pg_temp.measure_status() RETURNS text LANGUAGE plpgsql AS \$\$
DECLARE
	t0 timestamptz;
	t1 timestamptz;
	r record;
BEGIN
	t0 := clock_timestamp();
	SELECT format_major, format_minor, format_note, l0_parts, free_bytes, reusable_bytes, dirty_rows
		INTO r FROM sift.status('docs_idx');
	t1 := clock_timestamp();
	RETURN round(extract(epoch FROM (t1 - t0)) * 1000, 2) || '|' ||
		r.format_major || '|' || r.format_minor || '|' || r.format_note || '|' ||
		r.l0_parts || '|' || r.free_bytes || '|' || r.reusable_bytes || '|' || r.dirty_rows;
END \$\$" "SELECT pg_temp.measure_status()")

IFS='|' read -r st_ms fmt_maj fmt_min fmt_note l0_parts free_b reuse_b dirty_rows <<<"$st"
diag "sift.status('docs_idx'): ${st_ms} ms, format=${fmt_maj}.${fmt_min} (${fmt_note}), l0_parts=${l0_parts}, free=${free_b}, reusable=${reuse_b}, dirty_rows=${dirty_rows}"

hl_ms=$(sql f1st "CREATE FUNCTION pg_temp.measure_health() RETURNS numeric LANGUAGE plpgsql AS \$\$
DECLARE
	t0 timestamptz;
	t1 timestamptz;
	n int;
BEGIN
	t0 := clock_timestamp();
	SELECT count(*) INTO n FROM sift.health();
	t1 := clock_timestamp();
	RETURN round(extract(epoch FROM (t1 - t0)) * 1000, 2);
END \$\$" "SELECT pg_temp.measure_health()")
diag "sift.health(): ${hl_ms} ms"

want=$(sql f1st "SELECT (SELECT count(*) FROM sift.segments('docs_idx') WHERE kind = 'sealed buffer') || '|' || (free_blocks * 8192) || '|' || (reusable_blocks * 8192) FROM sift.index_info('docs_idx')")
IFS='|' read -r want_l0 want_free want_reuse <<<"$want"

check "sealed at least 64 L0 buffers" test "${l0_parts:-0}" -ge 64
check "sift.status() completes in under 200 ms (${st_ms} ms)" awk "BEGIN { exit !(${st_ms:-9999} < 200) }"
check "sift.health() completes in under 200 ms (${hl_ms} ms)" awk "BEGIN { exit !(${hl_ms:-9999} < 200) }"
check "l0_parts matches sealed segments (${l0_parts} == ${want_l0})" test "${l0_parts}" == "${want_l0}"
check "free_bytes and reusable_bytes match index_info" test "${free_b}|${reuse_b}" == "${want_free}|${want_reuse}"
check "format_note reports Format 1.11 (current)" test "${fmt_maj}.${fmt_min}|${fmt_note}" == "1.11|Format 1.11 (current)"
check "dirty_rows reflects buffered documents" test "${dirty_rows:-0}" -ge 64

finish
