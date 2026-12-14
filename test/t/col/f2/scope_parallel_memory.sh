#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/lifecycle.bash"

lifecycle_start
fixture
sql life "INSERT INTO dim_pairs SELECT entity_id, 32 + entity_id * 4 + j FROM entities, generate_series(1,4) j" || bail "memberships"
sql life "SET maintenance_work_mem='8MB'" "SET max_parallel_maintenance_workers=2" \
	"SET sift.test_limits='scope_build_mem_min=65536,scope_pool_inline=12288'" \
	"CREATE INDEX CONCURRENTLY scope_idx ON facts USING sift_scope(entity_id, day)
	WITH (base='facts_col',pairs='dim_pairs(entity_id,grp)',dims='tag',measures='v',refresh='manual')" || bail "scope build"
log=$(dir life)/participants
node_log life >"$log"
check "two workers and leader spill within their shares" awk '
    /sift scope participant=/ {
        split($0, a, /participant=| pre_evict=| runs=| spills=/)
        pre[a[2]]=a[3]; runs+=a[4]; spills+=a[5]
    }
    /sift scope build: participant granules/ {
        split($0, a, /id=| pid=| sift scope build: participant granules = |, directory loads = |, peak bytes = |, budget = /)
        if (++seen[a[2]] != 1 || a[4] <= 0 || pre[a[2]] <= 0 || pre[a[2]] > a[6] || a[6] > a[7]) bad=1
        sum+=a[6]; participants++
    }
    END {
        print "# participants=" participants " peak_sum=" sum " runs=" runs " spills=" spills
        exit (bad || participants != 3 || runs < 1 || spills < 1 || sum > 8388608)
    }' "$log"
answer=$(sql life <<SQL
\i $SIFT_REPO/test/common/sql/col/f2/derived.sql
SET sift.agg_force=on;
\set q 'SELECT sum(v) FROM facts JOIN dim_pairs USING(entity_id) WHERE grp=1'
SELECT pg_temp.derived_same(:'q'), pg_temp.derived_plan(:'q')->>'Scope Source';
SQL
)
check "summary matches heap join" test "$answer" = "t|Stored summary"
check "clean index" test "$(sql life "SELECT count(*) FROM sift.check('scope_idx')")" = 0
finish
