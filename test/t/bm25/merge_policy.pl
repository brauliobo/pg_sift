use strict;
use warnings FATAL => 'all';
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use Test::More;

my $node = sift_node('merge_policy');
$node->append_conf('postgresql.conf', "autovacuum = off\nsift.async_maintenance = off\nmax_parallel_maintenance_workers = 0");
$node->start;
install_sift_test($node, 'merge claims need a testing build');
my $holder = $node->background_psql('postgres');
my $worker = $node->background_psql('postgres');
$holder->query_safe(q{
	CREATE TABLE docs AS SELECT i, 'common ' || md5(i::text) AS body FROM generate_series(1, 1500) i;
	CREATE INDEX docs_idx ON docs USING sift (body) WITH (build_segments = 5, merge_fanin = 2, vacuum_segments = 1);
	CREATE FUNCTION pg_temp.claim(regclass, bigint) RETURNS bool AS 'pg_sift', 'sift_test_merge_claim' LANGUAGE C STRICT;
});
$worker->query_safe(q{
	CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT written bigint, OUT wal bigint, OUT busy bool)
		AS 'pg_sift', 'sift_test_maint_budgeted_step' LANGUAGE C STRICT;
});
my $count = "SELECT count(*) FROM sift.segments('docs_idx') WHERE kind = 'immutable'";
my $step = "SELECT more FROM pg_temp.step('docs_idx', 5, 0)";
is($holder->query_safe($count), '5', 'five immutable segments');
my $gen = $holder->query_safe("SELECT gen FROM sift.segments('docs_idx') WHERE kind = 'immutable' ORDER BY bytes, gen LIMIT 1");
is($holder->query_safe("BEGIN; SAVEPOINT held; SELECT pg_temp.claim('docs_idx', $gen)"), 't', 'claimed a smallest segment');
is($worker->query_safe($step), 't', 'the background step merges a disjoint group');
is($worker->query_safe($count), '2', 'four inputs replaced');
is($worker->query_safe($step), 'f', 'the last pair needs the claimed generation');
is($worker->query_safe("SELECT count(*) FROM sift.segments('docs_idx') WHERE gen = $gen"), '1', 'claimed input remains');
$holder->query_safe('ROLLBACK TO held; COMMIT; SELECT pg_advisory_lock(20983, 6)');
my $pid = $worker->query_safe('SET sift.test_release_gate = on; SELECT pg_backend_pid()');
$worker->query_until(qr/started/, q{\echo started
DO $$
BEGIN
	PERFORM sift.merge('docs_idx');
EXCEPTION WHEN query_canceled THEN
	PERFORM set_config('test.cancelled', 'yes', false);
END $$;
});
sub at_publication
{
	$node->poll_query_until('postgres', "SELECT EXISTS (SELECT FROM pg_locks WHERE pid = $pid AND locktype = 'advisory' AND objid = 6 AND NOT granted)")
		or BAIL_OUT('manual merge did not reach publication');
}
at_publication();
my $locks = "SELECT count(*) FROM pg_locks WHERE pid = $pid AND granted AND
	((locktype = 'object' AND classid = 'docs_idx'::regclass) OR (locktype = 'page' AND relation = 'docs_idx'::regclass AND page = 0))";
is($holder->query_safe($locks), '3', 'manual merge has two claims and the maintenance lock');
is($holder->query_safe("SELECT pg_cancel_backend($pid)"), 't', 'cancelled during publication');
is($worker->query_safe("SELECT current_setting('test.cancelled')"), 'yes', 'subtransaction rolled back');
is($holder->query_safe($locks), '0', 'claims and maintenance lock released');
$worker->query_safe('SELECT sift._test_merge_work(true)');
$worker->query_until(qr/reusing/, "\\echo reusing\nSELECT sift.merge('docs_idx');\n");
at_publication();
my $version = "SELECT version FROM sift._test_dir_info('docs_idx')";
my $before = $holder->query_safe($version);
$holder->query_safe("INSERT INTO docs VALUES (1501, 'common added')");
cmp_ok($holder->query_safe($version), '>', $before, 'the new write buffer changed the directory');
$holder->query_safe('SELECT pg_advisory_unlock(20983, 6)');
is($worker->query_safe("SELECT loads, orderings FROM sift._test_merge_work(false)"), "1\n2|2", 'same pair merged, one reload for the external publication');
is($holder->query_safe($count), '1', 'immutable segments settled');
is($holder->query_safe("SELECT sift.verify('docs_idx', true) IS NOT NULL"), 't', 'complete index');
is($holder->query_safe("SELECT sift._test_check('docs_idx')"), '0', 'no orphan pages');
$worker->quit;
$holder->quit;
done_testing();
