# Exact float4 top-k parity across rank modes 0-2 (resident and streamed),
# ties, AND/OR/NOT, phrase, prefix, fuzzy, multi-field, deletes, and write buffers.
use strict;
use warnings FATAL => 'all';
use FindBin;
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use PostgreSQL::Test::Cluster;
use PostgreSQL::Test::Utils;
use Test::More;

my $node = sift_node('parity');
$node->append_conf('postgresql.conf', "autovacuum = off\n");
$node->append_conf('postgresql.conf', "max_parallel_workers_per_gather = 0\n");
$node->append_conf('postgresql.conf', "jit = off\n");
$node->start;
install_sift_test($node, 'needs the testing build (pg_sift_test)');

# ~2600 rows (~10 superblocks > 1 window of 8 groups) with rich query shapes.
$node->safe_psql('postgres', q{
	SET sift.grouped_min_df = 64;
	CREATE TABLE corpus (id int, title text, body text, pad text) WITH (autovacuum_enabled = off);
	ALTER TABLE corpus ALTER pad SET STORAGE PLAIN;
	INSERT INTO corpus
	SELECT i,
		CASE
			WHEN i % 40 = 0 THEN 'alpha rare'
			WHEN i % 7 = 0 THEN 'alpha topic'
			WHEN i % 5 = 0 THEN 'beta topic'
			ELSE 'neutral heading'
		END,
		CASE
			WHEN i BETWEEN 2300 AND 2339 THEN 'alpha alpha alpha beta quick brown pre01 signal'
			WHEN i % 97 = 0 THEN 'rare alpha quick brown fox pre' || lpad((i % 15)::text, 2, '0') || ' signel'
			WHEN i % 13 = 0 THEN 'alpha beta quick fox pre' || lpad((i % 15)::text, 2, '0') || ' signol common p1 p2 p3 p4 p5 p6'
			WHEN i % 3 = 0 THEN 'alpha common beta p1 p2 p3 p4 p5 p6 p7 p8 p9 p10'
			WHEN i % 2 = 0 THEN 'beta common brown quick p1 p2 p3 p4 p5 p6 p7 p8 p9 p10'
			ELSE 'common gamma delta p1 p2 p3 p4 p5 p6 p7 p8 p9 p10'
		END,
		repeat('x', 4100)
	FROM generate_series(1, 2600) i;
	VACUUM (FREEZE, ANALYZE) corpus;
	CREATE INDEX corpus_body_idx ON corpus USING sift (body);
	CREATE INDEX corpus_fields_idx ON corpus USING sift ((sift.sections(title, body)));
});

my $res_opts    = "RESET sift.test_limits; RESET sift.backend_cache_kb;";
my $stream_opts = "SET work_mem = '4MB'; SET sift.test_limits = 'blob_keep_min=512'; SET sift.backend_cache_kb = 0;";

sub check_parity
{
	my ($label, $pred, $k, $order_tail, $with_ties) = @_;
	my $limit_clause = $with_ties
		? "FETCH FIRST $k ROWS WITH TIES"
		: "LIMIT $k";
	my $want_sql = $with_ties
		? qq{
			SET enable_seqscan = off;
			WITH all_r AS (
				SELECT id, sift.score(ctid)::float4 AS s, ctid
				FROM corpus WHERE $pred
				ORDER BY s DESC, $order_tail OFFSET 0
			), lim AS (
				SELECT * FROM all_r ORDER BY s DESC FETCH FIRST $k ROWS WITH TIES
			)
			SELECT COALESCE(string_agg(id || ':' || s::text, ',' ORDER BY s DESC, $order_tail), '') FROM lim;
		}
		: qq{
			SET enable_seqscan = off;
			WITH all_r AS (
				SELECT id, sift.score(ctid)::float4 AS s, ctid
				FROM corpus WHERE $pred
				ORDER BY s DESC, $order_tail OFFSET 0
			), lim AS (
				SELECT * FROM all_r LIMIT $k
			)
			SELECT COALESCE(string_agg(id || ':' || s::text, ',' ORDER BY s DESC, $order_tail), '') FROM lim;
		};
	my $want = $node->safe_psql('postgres', $want_sql);
	my $order_inner = $with_ties ? 's DESC' : "s DESC, $order_tail";
	for my $pair (['res', $res_opts], ['stream', $stream_opts])
	{
		my ($kind, $opts) = @$pair;
		for my $mode (0, 1, 2)
		{
			my $got = $node->safe_psql('postgres', qq{
				SET enable_seqscan = off;
				SET sift.test_rank_mode = $mode;
				$opts
				WITH r AS (
					SELECT id, sift.score(ctid)::float4 AS s, ctid
					FROM corpus WHERE $pred
					ORDER BY $order_inner $limit_clause
				)
				SELECT COALESCE(string_agg(id || ':' || s::text, ',' ORDER BY s DESC, $order_tail), '') FROM r;
			});
			is($got, $want, "$label [$kind m=$mode]");
		}
	}
}

subtest 'boolean AND/OR/NOT and ties across modes 0-2' => sub {
	check_parity('single term', "body \@\@> 'alpha'", 15, 'ctid', 0);
	check_parity('AND', "body \@\@> 'alpha AND beta'", 15, 'ctid', 0);
	check_parity('OR skewed', "body \@\@> 'rare OR alpha OR beta OR common'", 15, 'ctid', 0);
	check_parity('AND NOT', "body \@\@> 'alpha AND NOT common'", 15, 'ctid', 0);
	check_parity('nested bool', "body \@\@> '(rare OR beta) AND alpha AND NOT gamma'", 15, 'ctid', 0);
	check_parity('complement NOT', "body \@\@> 'NOT common'", 10, 'ctid', 0);
	check_parity('ties by id', "body \@\@> 'alpha'", 12, 'id', 0);
	check_parity('WITH TIES', "body \@\@> 'alpha'", 10, 'ctid', 1);
};

subtest 'phrase, prefix, fuzzy, and multi-field queries' => sub {
	check_parity('phrase required', "body \@\@> '\"quick brown\"'", 15, 'ctid', 0);
	check_parity('phrase optional OR', "body \@\@> '\"quick brown\" OR rare'", 15, 'ctid', 0);
	check_parity('prefix', "body \@\@> 'pre*'", 15, 'ctid', 0);
	check_parity('prefix OR rare', "body \@\@> 'pre* OR rare'", 15, 'ctid', 0);
	check_parity('prefix AND common', "body \@\@> 'pre* AND common'", 15, 'ctid', 0);
	check_parity('fuzzy', "body \@\@> 'signal~1'", 15, 'ctid', 0);
	check_parity('fuzzy OR rare', "body \@\@> 'signal~1 OR rare'", 15, 'ctid', 0);
	check_parity('field title:alpha', "sift.sections(title, body) \@\@> 'title:alpha'", 15, 'ctid', 0);
	check_parity('field OR', "sift.sections(title, body) \@\@> 'title:rare OR body:beta'", 15, 'ctid', 0);
	check_parity('field AND', "sift.sections(title, body) \@\@> 'title:alpha AND body:quick'", 15, 'ctid', 0);
};

subtest 'deletes and write buffers (open + sealed + immutable)' => sub {
	$node->safe_psql('postgres', q{
		DELETE FROM corpus WHERE id BETWEEN 2300 AND 2319 OR id % 11 = 0 OR id BETWEEN 1024 AND 1280;
	});
	check_parity('after delete OR', "body \@\@> 'rare OR alpha OR beta'", 15, 'ctid', 0);
	check_parity('after delete AND', "body \@\@> 'alpha AND beta'", 15, 'ctid', 0);
	check_parity('after delete ties', "body \@\@> 'alpha'", 10, 'id', 0);

	# Insert batch 1 into open write buffer, seal it, then insert batch 2 into new open write buffer.
	$node->safe_psql('postgres', q{
		CREATE FUNCTION _seal_wbuf(regclass) RETURNS boolean
		AS 'pg_sift', 'sift_test_bm25_wbuf_seal' LANGUAGE C STRICT;
		INSERT INTO corpus
		SELECT 3000 + i, 'alpha rare',
			CASE WHEN i <= 5 THEN 'alpha alpha alpha alpha beta quick brown signal pre01'
			     ELSE 'alpha alpha alpha beta quick brown pre01 signal' END,
			repeat('x', 4100)
		FROM generate_series(1, 20) i;
		SELECT _seal_wbuf('corpus_body_idx');
		SELECT _seal_wbuf('corpus_fields_idx');
		INSERT INTO corpus
		SELECT 3100 + i, 'alpha rare',
			'rare alpha alpha alpha alpha beta quick brown pre02 signel',
			repeat('x', 4100)
		FROM generate_series(1, 10) i;
	});
	check_parity('wbuf+seg OR', "body \@\@> 'rare OR alpha OR beta'", 20, 'ctid', 0);
	check_parity('wbuf+seg AND', "body \@\@> 'alpha AND beta'", 20, 'ctid', 0);
	check_parity('wbuf+seg phrase', "body \@\@> '\"quick brown\" OR rare'", 20, 'ctid', 0);
	check_parity('wbuf+seg prefix', "body \@\@> 'pre* OR rare'", 20, 'ctid', 0);
	check_parity('wbuf+seg fuzzy', "body \@\@> 'signal~1 OR rare'", 20, 'ctid', 0);
	check_parity('wbuf+seg field', "sift.sections(title, body) \@\@> 'title:rare OR body:beta'", 20, 'ctid', 0);
	check_parity('wbuf+seg ties', "body \@\@> 'alpha'", 15, 'id', 0);
};

done_testing();
