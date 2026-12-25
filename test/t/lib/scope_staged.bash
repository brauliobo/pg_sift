# The SQL of the staged scope builds of test/t/col/f2/scope_*: a scope over 17 base parts whose last part brings 125 new map-measure keys,
# more than the measure slots left free, so they cannot grow in place

# staged_setup_sql: the tables, the base index and the manual scope, then 128 rows with the keys r, s and k1..k123 in a part of their own
staged_setup_sql() {
	echo "CREATE EXTENSION pg_sift_test CASCADE;"
	cat "$(dirname "${BASH_SOURCE[0]}")/../../common/sql/col/f2/scope_staged.sql"
}

# staged_insert_sql FIRST N JSON: N rows after id FIRST carrying JSON, flushed into a base part of their own
staged_insert_sql() {
	cat <<SQL
INSERT INTO facts SELECT $1+i,i,'2025-01-02',1,'v1','v1','v1',1,2,md5(i::text),'$3' FROM generate_series(1,$2) i;
SELECT bool_or(sift._test_f2_slab_flush('base',part_id,key_lo)) FROM sift._test_f2_partitions('base') WHERE has_slab \g /dev/null
SQL
}

# staged_steps_sql TAG FROM TO HEADROOM: budgeted refresh steps FROM..TO, each with HEADROOM bytes left in its step, as TAG|i|more|busy|wal;
# then TAG-work|staged build starts|completed builds of this backend (a start builds the pair map afresh, a continuation reuses it)
staged_steps_sql() {
	cat <<SQL
SELECT * FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT * FROM sift._test_mem_highwater(true) \g /dev/null
SELECT format('SELECT ''$1'',%s,s.more,s.busy,s.wal_bytes FROM step(''rollup'',10,%s) s;',
 i,sift._test_f2_step_budget()::int-$4) FROM generate_series($2,$3) i \gexec
SELECT '$1-work',(SELECT coalesce(sum(begins),0) FROM sift._test_mem_highwater() WHERE scope='scope pair map'),full_builds
 FROM sift._test_f2_scope_refresh_stats(false);
SQL
}

# staged_parity_sql: the sums of every group read through the scope against plain PostgreSQL (rows that differ), and the errors of sift.check
staged_parity_sql() {
	cat <<'SQL'
CREATE TEMP TABLE via_scope AS SELECT g,count(*) n,sum(x) sx,sum((attrs->>'p')::float8) sp,sum((attrs->>'r')::float8) sr,sum((attrs->>'t')::float8) st
 FROM generate_series(0,15) g,LATERAL (SELECT f.x,f.attrs FROM facts f WHERE f.m IN (SELECT m FROM links WHERE k=g AND active)) t GROUP BY g;
SET sift.enable_agg=off;
SET sift.enable_scan=off;
CREATE TEMP TABLE via_heap AS SELECT g,count(*) n,sum(x) sx,sum((attrs->>'p')::float8) sp,sum((attrs->>'r')::float8) sr,sum((attrs->>'t')::float8) st
 FROM generate_series(0,15) g,LATERAL (SELECT f.x,f.attrs FROM facts f WHERE f.m IN (SELECT m FROM links WHERE k=g AND active)) t GROUP BY g;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT 'parity',(SELECT count(*) FROM ((TABLE via_scope EXCEPT ALL TABLE via_heap) UNION ALL (TABLE via_heap EXCEPT ALL TABLE via_scope)) d),
 (SELECT count(*) FROM sift.check('rollup',true));
SQL
}
