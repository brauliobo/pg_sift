use strict;
use warnings FATAL => 'all';
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use Test::More;

my $node = sift_node('merge_churn');
$node->append_conf('postgresql.conf',
	"autovacuum = off\nsift.async_maintenance = off\nmax_parallel_maintenance_workers = 0\n"
);
$node->start;
install_sift_test($node, 'merge churn test needs a testing build');

# 1. Feasible asymmetric merge (60% + 20% = 80% <= 100% cap), previously blocked by half-cap exclusion.
$node->safe_psql('postgres', q{
	CREATE TABLE asym (id int, body text) WITH (autovacuum_enabled = off);
	CREATE INDEX asym_idx ON asym USING sift (body) WITH (merge_fanin = 2, dead_rewrite_pct = 100);
	INSERT INTO asym SELECT i, 'common ' || md5(i::text) || ' ' || md5((i * 7)::text)
		FROM generate_series(1, 900) i;
	SELECT sift.promote('asym_idx');
	INSERT INTO asym SELECT i, 'common ' || md5(i::text) || ' ' || md5((i * 7)::text)
		FROM generate_series(901, 1150) i;
	SELECT sift.promote('asym_idx');
});

my $asym_cap_kb = $node->safe_psql('postgres', q{
	SELECT ceil(max(bytes) / 0.60 / 1024.0)::int
	FROM sift.segments('asym_idx')
	WHERE kind = 'immutable';
});

my $asym_shape = $node->safe_psql('postgres', qq{
	SELECT count(*) = 2
	   AND max(bytes) > (${asym_cap_kb}::bigint * 512)
	   AND sum(bytes) <= (${asym_cap_kb}::bigint * 1024)
	FROM sift.segments('asym_idx')
	WHERE kind = 'immutable';
});
is($asym_shape, 't', 'asymmetric pair has one segment > 50% cap and sum <= 100% cap');

my $asym_merged = $node->safe_psql('postgres', qq{
	SET sift.test_merge_max_kb = $asym_cap_kb;
	SELECT sift.merge('asym_idx', true);
});
cmp_ok($asym_merged, '>=', 1, 'asymmetric 60% + 20% merge succeeds');
is($node->safe_psql('postgres', "SELECT count(*) FROM sift.segments('asym_idx') WHERE kind = 'immutable'"),
	'1', 'asymmetric pair merged into one segment');
is($node->safe_psql('postgres', "SET enable_seqscan = off; SELECT count(*) FROM asym WHERE body @@> 'common'"),
	'1150', 'all rows searchable after asymmetric merge');
is($node->safe_psql('postgres', "SELECT sift.verify('asym_idx', true) IS NOT NULL"),
	't', 'asymmetric index verifies');

# 2. Bounded segment accumulation under churn: ALL directory entries (including > 50% cap) count toward pressure.
$node->safe_psql('postgres', q{
	CREATE TABLE churn (id serial, body text) WITH (autovacuum_enabled = off);
	CREATE INDEX churn_idx ON churn USING sift (body) WITH (merge_fanin = 4, dead_rewrite_pct = 100);
	DO $$
	BEGIN
		FOR i IN 1..20 LOOP
			INSERT INTO churn (body)
				SELECT 'common b' || i || ' ' || md5((i * 10000 + g)::text)
				FROM generate_series(1, 500) g;
			PERFORM sift.promote('churn_idx');
		END LOOP;
	END $$;
});

my $churn_cap_kb = $node->safe_psql('postgres', q{
	SELECT ceil(max(bytes) / 0.60 / 1024.0)::int
	FROM sift.segments('churn_idx')
	WHERE kind = 'immutable';
});

my $max_segs_seen = $node->safe_psql('postgres', qq{
	SET sift.test_merge_max_kb = $churn_cap_kb;
	DO \$\$
	DECLARE
		peak int := 0;
		cur int;
	BEGIN
		FOR i IN 1..24 LOOP
			INSERT INTO churn (body)
				SELECT 'common s' || i || ' ' || md5((900000 + i * 1000 + g)::text)
				FROM generate_series(1, 100) g;
			PERFORM sift.promote('churn_idx');
			PERFORM sift.merge('churn_idx');
			SELECT count(*) INTO cur FROM sift.segments('churn_idx');
			IF cur > peak THEN
				peak := cur;
			END IF;
		END LOOP;
		PERFORM set_config('test.churn_peak', peak::text, false);
	END \$\$;
	SELECT current_setting('test.churn_peak')::int;
});

cmp_ok($max_segs_seen, '<=', 33, "segment count stays bounded under pressure-aware churn (peak=$max_segs_seen)");
is($node->safe_psql('postgres', "SET enable_seqscan = off; SELECT count(*) FROM churn WHERE body @@> 'common'"),
	'12400', 'all churn rows searchable');
is($node->safe_psql('postgres', "SELECT sift.verify('churn_idx', true) IS NOT NULL"),
	't', 'churn index verifies');

# 3. Irreducible segment exhaustion reporting: clean WARNING on merge under pressure and ERROR on directory exhaustion.
$node->safe_psql('postgres', q{
	CREATE TABLE exh (id serial, body text) WITH (autovacuum_enabled = off);
	CREATE INDEX exh_idx ON exh USING sift (body) WITH (merge_fanin = 2, dead_rewrite_pct = 100, write_buffer_limit = 64);
	DO $$
	BEGIN
		FOR i IN 1..34 LOOP
			INSERT INTO exh (body)
				SELECT 'common e' || i || ' ' || md5((i * 5000 + g)::text)
				FROM generate_series(1, 400) g;
			PERFORM sift.promote('exh_idx');
		END LOOP;
	END $$;
});

my $exh_cap_kb = $node->safe_psql('postgres', q{
	SELECT ceil(max(bytes) / 0.70 / 1024.0)::int
	FROM sift.segments('exh_idx')
	WHERE kind = 'immutable';
});

my ($rc, $stdout, $stderr) = $node->psql('postgres', qq{
	SET sift.test_merge_max_kb = $exh_cap_kb;
	SELECT sift.merge('exh_idx');
});
is($rc, 0, 'exhausted merge returns cleanly without crashing');
is($stdout, '0', 'exhausted merge performs 0 merges when all segments are irreducible');
like($stderr, qr/merge exhausted:.*irreducible under the merge size cap/,
	'exhausted merge reports irreducible segments cleanly in WARNING');

my $exh_segs = $node->safe_psql('postgres', "SELECT count(*) FROM sift.segments('exh_idx')");
cmp_ok($exh_segs, '>', 32, "exhaustion fixture has > 32 segments ($exh_segs)");

# Under inserter back-pressure at directory cap with all immutable segments irreducible,
# maintenance reports exhaustion cleanly without crashing or corrupting the index.
($rc, $stdout, $stderr) = $node->psql('postgres', qq{
	SET sift.test_merge_max_kb = $exh_cap_kb;
	SET sift.test_room_segments = $exh_segs;
	SET sift.test_limits = 'max_segments=$exh_segs';
	INSERT INTO exh (body)
		SELECT 'common overflow ' || md5(g::text) || ' ' || md5((g * 3)::text)
		FROM generate_series(1, 500) g;
}, on_error_stop => 1);
like($stderr, qr/(merge|directory) exhausted:.*irreducible under the merge size cap/,
	'inserter back-pressure reports irreducible exhaustion cleanly');

is($node->safe_psql('postgres', "SELECT sift.verify('exh_idx', true) IS NOT NULL"),
	't', 'index remains valid after exhaustion reporting');

$node->stop;
done_testing();
