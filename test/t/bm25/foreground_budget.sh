#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires pg_sift_test'
	exit 0
fi

done_testing
node_init bfb 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
statement_timeout = '60s'"
node_start bfb || bail "start failed"

sql bfb <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
CREATE TABLE docs (id int PRIMARY KEY, body text);
CREATE INDEX docs_bm25 ON docs USING sift (body) WITH (write_buffer_limit = 64, merge_fanin = 16);
SQL

# Build 3 sealed write buffers using the testing seal helper (below SELF_PROMOTE_SEALED = 4).
out=$(sql bfb <<'SQL'
CREATE FUNCTION pg_temp.seal(regclass) RETURNS bool
	AS '$libdir/pg_sift', 'sift_test_bm25_wbuf_seal' LANGUAGE C STRICT;

INSERT INTO docs SELECT g, 'alpha beta token' || g || ' ' || repeat('filler ', 24)
FROM generate_series(1, 120) g;
SELECT pg_temp.seal('docs_bm25');

INSERT INTO docs SELECT g, 'alpha gamma token' || g || ' ' || repeat('filler ', 24)
FROM generate_series(121, 240) g;
SELECT pg_temp.seal('docs_bm25');

INSERT INTO docs SELECT g, 'beta gamma token' || g || ' ' || repeat('filler ', 24)
FROM generate_series(241, 360) g;
SELECT pg_temp.seal('docs_bm25');

SELECT count(*) FILTER (WHERE kind = 'sealed buffer') AS sealed,
       count(*) FILTER (WHERE kind = 'immutable') AS immutable
FROM sift.segments('docs_bm25');
SQL
) || bail "pre-seal setup failed"

IFS='|' read -r pre_sealed pre_imm <<<"$(tail -n 1 <<<"$out")"
diag "before foreground seal: sealed=$pre_sealed immutable=$pre_imm"
check "three sealed buffers queued before foreground trigger" test "$pre_sealed" -eq 3 -a "$pre_imm" -eq 0

# Trigger a single foreground write that crosses write_buffer_limit (4th sealed buffer >= SELF_PROMOTE_SEALED).
# Bounded foreground promotion must promote at most 1 sealed buffer, leaving >= 3 sealed buffers.
out=$(sql bfb <<'SQL'
SET sift.async_maintenance = off;
INSERT INTO docs
SELECT g,
	'alpha delta ' || (SELECT string_agg('w' || g || '_' || k, ' ') FROM generate_series(1, 32) k)
FROM generate_series(361, 560) g;

SELECT count(*) FILTER (WHERE kind = 'sealed buffer') AS sealed,
       count(*) FILTER (WHERE kind = 'immutable') AS immutable
FROM sift.segments('docs_bm25');
SQL
) || bail "foreground write failed"

IFS='|' read -r post_sealed post_imm <<<"$(tail -n 1 <<<"$out")"
diag "after foreground seal: sealed=$post_sealed immutable=$post_imm"
check "foreground BM25 write promotes at most 1 sealed buffer per budget" test "$post_imm" -eq 1
check "remaining sealed buffers are left for async maintenance or subsequent steps" test "$post_sealed" -ge 3

# Single-row OLTP UPDATEs crossing write_buffer_limit while >= SELF_PROMOTE_SEALED
# sealed buffers are queued must only seal (no inline promotion before the hard cap).
out=$(sql bfb <<'SQL'
SET sift.async_maintenance = off;
SELECT format(
	'UPDATE docs SET body = ''alpha delta '' || (SELECT string_agg(''u%s_'' || k, '' '') FROM generate_series(1, 32) k) WHERE id = %s;',
	g, g)
FROM generate_series(1, 220) g
\gexec

SELECT count(*) FILTER (WHERE kind = 'sealed buffer') AS sealed,
       count(*) FILTER (WHERE kind = 'immutable') AS immutable
FROM sift.segments('docs_bm25');
SQL
) || bail "single-row OLTP updates failed"

IFS='|' read -r oltp_sealed oltp_imm <<<"$(tail -n 1 <<<"$out")"
diag "after single-row OLTP seals: sealed=$oltp_sealed immutable=$oltp_imm"
check "single-row OLTP updates seal without inline promotion below hard cap" test "$oltp_imm" -eq 1 -a "$oltp_sealed" -gt "$post_sealed"

# Exact search parity and sift.check() while sealed buffers remain and after draining.
out=$(sql bfb <<'SQL'
SET enable_seqscan = off;
SET enable_bitmapscan = off;

WITH found AS MATERIALIZED (
	SELECT id FROM docs WHERE body @@> 'alpha OR delta'
), expected AS MATERIALIZED (
	SELECT id FROM docs WHERE body ~ '\m(alpha|delta)\M'
)
SELECT NOT EXISTS ((TABLE expected EXCEPT ALL TABLE found) UNION ALL (TABLE found EXCEPT ALL TABLE expected))
	AND NOT EXISTS (SELECT FROM sift.check('docs_bm25', true));
SQL
) || bail "mid-drain parity failed"
check "BM25 search parity and sift.check hold with bounded foreground promotion" test "$out" = t

out=$(sql bfb <<'SQL'
SELECT sift.maintain('docs_bm25') IS NOT NULL;
SET enable_seqscan = off;
SET enable_bitmapscan = off;

WITH found AS MATERIALIZED (
	SELECT id FROM docs WHERE body @@> 'alpha OR delta'
), expected AS MATERIALIZED (
	SELECT id FROM docs WHERE body ~ '\m(alpha|delta)\M'
)
SELECT NOT EXISTS ((TABLE expected EXCEPT ALL TABLE found) UNION ALL (TABLE found EXCEPT ALL TABLE expected))
	AND NOT EXISTS (SELECT FROM sift.check('docs_bm25', true))
	AND (SELECT count(*) FROM sift.segments('docs_bm25') WHERE kind = 'sealed buffer') = 0;
SQL
) || bail "post-drain parity failed"
check "BM25 drains remaining sealed buffers cleanly with exact parity and sift.check" test "$(tail -n 1 <<<"$out")" = t
