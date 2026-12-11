use strict;
use warnings FATAL => 'all';
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use PostgreSQL::Test::Cluster;
use Test::More;

my $primary = sift_node('primary', allows_streaming => 1);
$primary->append_conf('postgresql.conf', "autovacuum = off\nmaintenance_work_mem = '2MB'");
$primary->start;
install_sift_test($primary, 'the queued promotion gate needs the testing build');
$primary->backup('base');
my $standby = PostgreSQL::Test::Cluster->new('standby');
$standby->init_from_backup($primary, 'base', has_streaming => 1);
$standby->start;

my $writer = $primary->background_psql('postgres');
$writer->query_safe(q{
	CREATE FUNCTION pg_temp.seal(regclass) RETURNS bool
		AS 'pg_sift', 'sift_test_bm25_wbuf_seal' LANGUAGE C STRICT;
	CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT written bigint, OUT wal bigint, OUT busy bool)
		AS 'pg_sift', 'sift_test_maint_budgeted_step' LANGUAGE C STRICT;
});

for my $buffers (2, 4)
{
	subtest "$buffers sealed buffers" => sub {
		my ($table, $index) = ("docs_$buffers", "docs_${buffers}_idx");
		$writer->query_safe("CREATE TABLE $table (id int, body text); CREATE INDEX $index ON $table USING sift (body) WITH (merge_fanin = 8)");
		for my $buffer (0 .. $buffers - 1)
		{
			is($writer->query_safe(qq{
				INSERT INTO $table SELECT g, CASE g % 3 WHEN 0 THEN 'garden bird' WHEN 1 THEN 'garden song bird bird'
					ELSE 'forest song' END || ' doc' || g FROM generate_series(1 + 128 * $buffer, 128 * ($buffer + 1)) g;
				SELECT pg_temp.seal('$index');
			}), 't', "sealed buffer $buffer");
		}

		my $remaining = "SELECT count(*) FROM sift.segments('$index') WHERE kind = 'sealed buffer'";
		my $setup = 'SET enable_seqscan = off; SET enable_bitmapscan = off;';
		my $query = "SELECT id, sift.score(ctid) AS score FROM $table WHERE body @@> 'garden OR bird' ORDER BY id";
		my $parity = qq{
			WITH found AS MATERIALIZED ($query),
			     expected AS MATERIALIZED (SELECT id FROM $table WHERE sift_ref.match(body, 'garden OR bird'))
			SELECT NOT EXISTS (TABLE expected EXCEPT ALL SELECT id FROM found)
			   AND NOT EXISTS (SELECT id FROM found EXCEPT ALL TABLE expected);
		};
		my $plan = qr/\b(?:Index Scan using|Index:) $index\b/;
		like($primary->safe_psql('postgres', "$setup EXPLAIN (COSTS OFF) $query"), $plan, 'uses the BM25 index');
		my $scores = $primary->safe_psql('postgres', "$setup $query");
		is($primary->safe_psql('postgres', "$setup $parity"), 't', 'sealed buffers match the SQL reference');
		my @left = ($writer->query_safe($remaining));
		my @more;
		for my $step (1 .. $buffers)
		{
			push @more, $writer->query_safe("SELECT more FROM pg_temp.step('$index', 5, 0)");
			push @left, $writer->query_safe($remaining);
			$primary->wait_for_catchup($standby);
			is($standby->safe_psql('postgres', $remaining), $left[-1], "standby replayed step $step");
			is($primary->safe_psql('postgres', "$setup $query"), $scores, "step $step preserves rows and scores");
			is($standby->safe_psql('postgres', "$setup $query"), $scores, "standby preserves rows and scores after step $step");
		}
		diag('sealed buffers by step: ' . join(', ', @left) . '; MORE: ' . join(', ', @more));
		is_deeply(\@left, [ reverse 0 .. $buffers ], 'exactly one promotion per step; N steps drain N buffers');
		is_deeply(\@more, [ ('t') x $buffers ], 'each promotion returns MORE');
		is($writer->query_safe("SELECT more FROM pg_temp.step('$index', 5, 0)"), 'f', 'an empty step returns DONE');
		like($standby->safe_psql('postgres', "$setup EXPLAIN (COSTS OFF) $query"), $plan, 'standby uses the BM25 index');
		is($standby->safe_psql('postgres', "$setup $parity"), 't', 'standby matches the SQL reference after draining');
		$standby->safe_psql('postgres', "SELECT sift.verify('$index', true)");
	};
}

$writer->quit;
done_testing();
