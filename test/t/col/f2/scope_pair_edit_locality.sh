#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Small pair edits stay local to edited members across direct, 3-journal, encoded-member,
# mapped-key, and multiset scopes without falling back to full pair reconstruction
# (sift_f2s_build_pairs), and unsupported fallback plans are explicit and observable.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and SIFT_TESTING=1'
	exit 0
fi

plan 14

node_init p1loc 0 "autovacuum = off
sift.async_maintenance = off
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start p1loc || bail "start failed"

sql p1loc "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"

# 1. Direct scope with key-led btree: 100x unrelated pairs (100 vs 10000) with 1 edited member.
run_direct_scale() {
	local tag=$1 npairs=$2
	sql p1loc 2>&1 <<SQL
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE facts_${tag} (id int, m int, day date, val int);
INSERT INTO facts_${tag}
SELECT i, 1 + (i % ${npairs}), date '2025-01-01' + (i / 128), (i % 50) + 1
FROM generate_series(0, 2047) i;
VACUUM (FREEZE, ANALYZE) facts_${tag};
CREATE INDEX facts_${tag}_base ON facts_${tag} USING sift_col (id, m, day, val)
	WITH (key_order = 'day, id', preagg = 'off', track_changes = 'ctid');

CREATE TABLE pairs_${tag} (m int NOT NULL, k int NOT NULL);
INSERT INTO pairs_${tag} SELECT m, 1 + (m % 8) FROM generate_series(1, ${npairs}) m;
CREATE UNIQUE INDEX pairs_${tag}_pk ON pairs_${tag} (k, m);
VACUUM (FREEZE, ANALYZE) pairs_${tag};

CREATE INDEX facts_${tag}_scope ON facts_${tag} USING sift_scope (m, day)
	WITH (pairs = 'pairs_${tag}(m, k) using pairs_${tag}_pk', measures = 'val', refresh = 'manual');

UPDATE pairs_${tag} SET k = CASE WHEN k = 1 THEN 2 ELSE 1 END WHERE m = 1;
SET client_min_messages = debug1;
SELECT sift.maintain('facts_${tag}_scope');
RESET client_min_messages;

SET sift.agg_force = on;
CREATE TEMP TABLE s_${tag} AS
	SELECT p.k, count(*) AS cnt, sum(f.val) AS total
	FROM facts_${tag} f JOIN pairs_${tag} p USING (m) GROUP BY p.k;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE h_${tag} AS
	SELECT p.k, count(*) AS cnt, sum(f.val) AS total
	FROM facts_${tag} f JOIN pairs_${tag} p USING (m) GROUP BY p.k;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT 'parity_${tag}',
	NOT EXISTS (TABLE s_${tag} EXCEPT ALL TABLE h_${tag}) AND
	NOT EXISTS (TABLE h_${tag} EXCEPT ALL TABLE s_${tag}),
	NOT EXISTS (SELECT FROM sift.check('facts_${tag}_scope'));
SQL
}

out1=$(run_direct_scale s100 100) || bail "s100 failed: $out1"
out2=$(run_direct_scale s10k 10000) || bail "s10k failed: $out2"

builds1=$(grep -c 'scope pair build:' <<<"$out1" || true)
builds2=$(grep -c 'scope pair build:' <<<"$out2" || true)
v1=$(awk '/scope pair edit probe:/ { for (i=1;i<=NF;i++) if ($i ~ /^visits=/) v = substr($i, 8) + 0 } END { print v + 0 }' <<<"$out1")
v2=$(awk '/scope pair edit probe:/ { for (i=1;i<=NF;i++) if ($i ~ /^visits=/) v = substr($i, 8) + 0 } END { print v + 0 }' <<<"$out2")

check "direct 100 pairs: 1 edited member triggers 0 full pair builds (got $builds1)" test "$builds1" -eq 0
check "direct 10000 pairs (100x): 1 edited member triggers 0 full pair builds (got $builds2)" test "$builds2" -eq 0
check "direct 100x scale: probe visits stay bounded and invariant (100=${v1}, 10000=${v2})" test "$v1" -gt 0 -a "$v2" -le $((v1 + 4)) -a "$v2" -le 16
check "direct 100x scale: heap parity and sift.check pass" bash -c 'grep -qx "parity_s100|t|t" <<<"$1" && grep -qx "parity_s10k|t|t" <<<"$2"' _ "$out1" "$out2"

# 2. Encoded (text) members + mapped (text) scope keys: existing edit stays local; unmapped new member logs explicit fallback.
out_coded=$(sql p1loc 2>&1 <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE cfacts (id int, m text, day date, val int);
INSERT INTO cfacts
SELECT i, 'mem_' || (1 + (i % 500)), date '2025-01-01' + (i / 128), (i % 40) + 1
FROM generate_series(0, 2047) i;
VACUUM (FREEZE, ANALYZE) cfacts;
CREATE INDEX cfacts_base ON cfacts USING sift_col (id, m, day, val)
	WITH (key_order = 'day, id', preagg = 'off', track_changes = 'ctid');

CREATE TABLE cpairs (m text NOT NULL, k text NOT NULL);
INSERT INTO cpairs SELECT 'mem_' || m, 'key_' || (1 + (m % 8)) FROM generate_series(1, 2000) m;
CREATE UNIQUE INDEX cpairs_pk ON cpairs (k, m);
VACUUM (FREEZE, ANALYZE) cpairs;

CREATE INDEX cfacts_scope ON cfacts USING sift_scope (m, day)
	WITH (pairs = 'cpairs(m, k) using cpairs_pk', measures = 'val', refresh = 'manual');

-- Edit 1 existing encoded member to a new mapped key (stays local, 0 full pair rebuilds).
UPDATE cpairs SET k = 'key_99' WHERE m = 'mem_1';
SET client_min_messages = debug1;
SELECT 'edit_existing_begin';
SELECT sift.maintain('cfacts_scope');
SELECT 'edit_existing_end';
RESET client_min_messages;

SET sift.agg_force = on;
CREATE TEMP TABLE cs1 AS
	SELECT p.k, count(*) AS cnt, sum(f.val) AS total
	FROM cfacts f JOIN cpairs p USING (m) GROUP BY p.k;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE ch1 AS
	SELECT p.k, count(*) AS cnt, sum(f.val) AS total
	FROM cfacts f JOIN cpairs p USING (m) GROUP BY p.k;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT 'coded_parity_1',
	NOT EXISTS (TABLE cs1 EXCEPT ALL TABLE ch1) AND
	NOT EXISTS (TABLE ch1 EXCEPT ALL TABLE cs1),
	NOT EXISTS (SELECT FROM sift.check('cfacts_scope'));

-- Insert a brand-new unmapped text member: fallback must be explicit & observable.
INSERT INTO cpairs VALUES ('mem_brand_new_9999', 'key_1');
SET client_min_messages = debug1;
SELECT 'edit_unmapped_begin';
SELECT sift.maintain('cfacts_scope');
SELECT 'edit_unmapped_end';
RESET client_min_messages;
SELECT 'coded_check_2', NOT EXISTS (SELECT FROM sift.check('cfacts_scope'));
SQL
) || bail "coded failed: $out_coded"

coded_existing=$(awk '/edit_existing_begin/{p=1} /edit_existing_end/{p=0} p' <<<"$out_coded")
coded_unmapped=$(awk '/edit_unmapped_begin/{p=1} /edit_unmapped_end/{p=0} p' <<<"$out_coded")
coded_builds=$(grep -c 'scope pair build:' <<<"$coded_existing" || true)
coded_visits=$(awk '/scope pair edit probe:/ { for (i=1;i<=NF;i++) if ($i ~ /^visits=/) v = substr($i, 8) + 0 } END { print v + 0 }' <<<"$coded_existing")

check "encoded member + mapped key: 1 edit triggers 0 full pair builds (got $coded_builds)" test "$coded_builds" -eq 0
check "encoded member + mapped key: probe reports coded=1 with bounded visits ($coded_visits)" bash -c 'grep -q "scope pair edit probe:.*coded=1" <<<"$1" && test "$2" -gt 0 -a "$2" -le 16' _ "$coded_existing" "$coded_visits"
check "encoded member + mapped key: heap parity and sift.check pass" grep -qx 'coded_parity_1|t|t' <<<"$out_coded"
check "unmapped new coded member: fallback plan is explicit and observable" bash -c 'grep -q "scope pair edit fallback: reason=coded_member_unmapped" <<<"$1" && grep -q "scope pair refresh fallback: reason=coded_member_unmapped" <<<"$1" && grep -qx "coded_check_2|t" <<<"$2"' _ "$coded_unmapped" "$out_coded"

# 3. Multiset (duplicate pairs) scope: inserting/deleting duplicate pair stays local with exact multiplicity parity.
out_mult=$(sql p1loc 2>&1 <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE mfacts (id int, m int, day date, val int);
INSERT INTO mfacts
SELECT i, 1 + (i % 500), date '2025-01-01' + (i / 128), (i % 30) + 1
FROM generate_series(0, 2047) i;
VACUUM (FREEZE, ANALYZE) mfacts;
CREATE INDEX mfacts_base ON mfacts USING sift_col (id, m, day, val)
	WITH (key_order = 'day, id', preagg = 'off', track_changes = 'ctid');

CREATE TABLE mpairs (id serial PRIMARY KEY, m int NOT NULL, k int NOT NULL);
INSERT INTO mpairs (m, k) SELECT m, 1 + (m % 8) FROM generate_series(1, 2000) m;
INSERT INTO mpairs (m, k) VALUES (1, 2);
CREATE INDEX mpairs_ix ON mpairs (k, m);
VACUUM (FREEZE, ANALYZE) mpairs;

CREATE INDEX mfacts_scope ON mfacts USING sift_scope (m, day)
	WITH (pairs = 'mpairs(m, k) using mpairs_ix', measures = 'val', refresh = 'manual');

-- Add a duplicate pair for member 1 -> key 2 (multiplicity 2 -> 3 for member 1).
INSERT INTO mpairs (m, k) VALUES (1, 2);
SET client_min_messages = debug1;
SELECT sift.maintain('mfacts_scope');
RESET client_min_messages;

SET sift.agg_force = on;
CREATE TEMP TABLE ms1 AS
	SELECT p.k, count(*) AS cnt, sum(f.val) AS total
	FROM mfacts f JOIN mpairs p USING (m) GROUP BY p.k;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE mh1 AS
	SELECT p.k, count(*) AS cnt, sum(f.val) AS total
	FROM mfacts f JOIN mpairs p USING (m) GROUP BY p.k;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT 'mult_parity',
	NOT EXISTS (TABLE ms1 EXCEPT ALL TABLE mh1) AND
	NOT EXISTS (TABLE mh1 EXCEPT ALL TABLE ms1),
	NOT EXISTS (SELECT FROM sift.check('mfacts_scope'));
SQL
) || bail "multiset failed: $out_mult"

mult_builds=$(grep -c 'scope pair build:' <<<"$out_mult" || true)
mult_visits=$(awk '/scope pair edit probe:/ { for (i=1;i<=NF;i++) if ($i ~ /^visits=/) v = substr($i, 8) + 0 } END { print v + 0 }' <<<"$out_mult")

check "multiset duplicate pair edit: 0 full pair builds (got $mult_builds)" test "$mult_builds" -eq 0
check "multiset duplicate pair edit: probe reports multiset=1 with bounded visits ($mult_visits)" bash -c 'grep -q "scope pair edit probe:.*multiset=1" <<<"$1" && test "$2" -gt 0 -a "$2" -le 16' _ "$out_mult" "$mult_visits"
check "multiset duplicate pair edit: heap parity and sift.check pass" grep -qx 'mult_parity|t|t' <<<"$out_mult"

# 4. 3-journal (two-hop) scope with encoded text members: 1 via edit stays local with 0 full pair builds.
out_3j=$(sql p1loc 2>&1 <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE tmembers (g int NOT NULL, m text NOT NULL, PRIMARY KEY (g, m));
CREATE TABLE tlinks (id int PRIMARY KEY, k int NOT NULL, m text, g int);
CREATE UNIQUE INDEX tlinks_direct ON tlinks (k, m);
CREATE UNIQUE INDEX tlinks_group ON tlinks (k, g);
CREATE INDEX tlinks_by_m ON tlinks USING sift_col (m, k) WITH (track_changes = 'ctid');
CREATE INDEX tlinks_by_g ON tlinks USING sift_col (g, k) WITH (track_changes = 'ctid');
CREATE INDEX tmembers_by_m ON tmembers USING sift_col (m, g) WITH (track_changes = 'ctid');
INSERT INTO tmembers SELECT 1 + (m % 50), 'tm_' || m FROM generate_series(1, 2000) m;
INSERT INTO tlinks SELECT g, 1 + ((g - 1) % 8), NULL, g FROM generate_series(1, 50) g;
INSERT INTO tlinks SELECT 1000 + m, 1, 'tm_' || m, NULL FROM generate_series(1, 5) m;
VACUUM (FREEZE, ANALYZE) tmembers, tlinks;

CREATE TABLE tfacts (id int, m text, day date, val int);
INSERT INTO tfacts
SELECT i, 'tm_' || (1 + (i % 500)), date '2025-01-01' + (i / 128), (i % 25) + 1
FROM generate_series(0, 2047) i;
VACUUM (FREEZE, ANALYZE) tfacts;
CREATE INDEX tfacts_base ON tfacts USING sift_col (id, m, day, val)
	WITH (key_order = 'day, id', preagg = 'off', track_changes = 'ctid');
CREATE INDEX tfacts_scope ON tfacts USING sift_scope (m, day)
	WITH (pairs = 'tlinks(m, k) using tlinks_direct | tlinks(g, k) using tlinks_group via tmembers(g, m) using tmembers_pkey',
	      measures = 'val', refresh = 'manual');

UPDATE tmembers SET g = 2 WHERE m = 'tm_1';
SET client_min_messages = debug1;
SELECT sift.maintain('tfacts_scope');
RESET client_min_messages;

CREATE VIEW tpairs AS
	SELECT m, k FROM tlinks WHERE m IS NOT NULL
	UNION
	SELECT s.m, l.k FROM tlinks l JOIN tmembers s ON s.g = l.g;
SET sift.agg_force = on;
CREATE TEMP TABLE ts1 AS
	SELECT p.k, count(*) AS cnt, sum(f.val) AS total
	FROM tfacts f JOIN tpairs p USING (m) GROUP BY p.k;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE th1 AS
	SELECT p.k, count(*) AS cnt, sum(f.val) AS total
	FROM tfacts f JOIN tpairs p USING (m) GROUP BY p.k;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT 'twohop_parity',
	NOT EXISTS (TABLE ts1 EXCEPT ALL TABLE th1) AND
	NOT EXISTS (TABLE th1 EXCEPT ALL TABLE ts1),
	NOT EXISTS (SELECT FROM sift.check('tfacts_scope'));
SQL
) || bail "3-journal failed: $out_3j"

th_builds=$(grep -c 'scope pair build:' <<<"$out_3j" || true)
th_visits=$(awk '/scope pair edit probe:/ { for (i=1;i<=NF;i++) if ($i ~ /^visits=/) v = substr($i, 8) + 0 } END { print v + 0 }' <<<"$out_3j")

check "3-journal encoded scope: 1 via edit triggers 0 full pair builds (got $th_builds)" test "$th_builds" -eq 0
check "3-journal encoded scope: probe visits stay bounded ($th_visits)" bash -c 'grep -q "scope pair edit probe:.*coded=1" <<<"$1" && test "$2" -gt 0 -a "$2" -le 32' _ "$out_3j" "$th_visits"
check "3-journal encoded scope: heap parity and sift.check pass" grep -qx 'twohop_parity|t|t' <<<"$out_3j"

finish
