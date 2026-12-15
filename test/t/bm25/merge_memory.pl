use strict;
use warnings FATAL => 'all';
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use Test::More;

my $node = sift_node('merge_memory');
$node->append_conf('postgresql.conf',
	"autovacuum = off\nsift.async_maintenance = off\nmax_worker_processes = 8\n"
);
$node->start;
install_sift_test($node, 'merge memory test needs a testing build');

# Build a deterministic corpus with overlapping terms across multiple batches.
$node->safe_psql('postgres', q{
	CREATE TABLE docs (id int PRIMARY KEY, body text) WITH (autovacuum_enabled = off);
	INSERT INTO docs
	SELECT i,
		'common ' ||
		'grp' || (i % 17) || ' ' ||
		'tok' || ((i * 13) % 251) || ' ' ||
		'rare' || (i % 997) || ' ' ||
		md5(i::text)
	FROM generate_series(1, 3200) i;

	CREATE INDEX docs_ref_idx ON docs USING sift (body);
});

my $ref_common = $node->safe_psql('postgres',
	"SET enable_seqscan = off; SELECT count(*) FROM docs WHERE body @@> 'common'");
my $ref_and = $node->safe_psql('postgres',
	"SET enable_seqscan = off; SELECT count(*) FROM docs WHERE body @@> 'grp5 AND tok7'");
my $ref_top = $node->safe_psql('postgres', q{
	SET enable_seqscan = off;
	SELECT string_agg(id::text || ':' || round(s::numeric, 3)::text, ',' ORDER BY s DESC, id)
	FROM (
		SELECT id, sift.score(ctid) AS s
		FROM docs
		WHERE body @@> 'grp3 OR tok11'
		ORDER BY sift.score(ctid) DESC, id
		LIMIT 10
	) x;
});

# Test 1/4/16 MB budgets with both 0 and 2 parallel maintenance workers.
for my $mwm ('1MB', '4MB', '16MB')
{
	for my $workers (0, 2)
	{
		my $tag = lc($mwm) . "_w${workers}";
		$node->safe_psql('postgres', qq{
			CREATE TABLE t_$tag (id int PRIMARY KEY, body text) WITH (autovacuum_enabled = off);
			CREATE INDEX idx_$tag ON t_$tag USING sift (body) WITH (merge_fanin = 8, dead_rewrite_pct = 100);
			DO \$\$
			BEGIN
				FOR b IN 0..7 LOOP
					INSERT INTO t_$tag
					SELECT id, body FROM docs WHERE id % 8 = b;
					PERFORM sift.promote('idx_$tag');
				END LOOP;
			END \$\$;
		});

		my $before = $node->safe_psql('postgres',
			"SELECT count(*) FROM sift.segments('idx_$tag') WHERE kind = 'immutable'");
		is($before, '8', "$tag: starts with 8 overlapping immutable segments");

		$node->safe_psql('postgres', qq{
			SET maintenance_work_mem = '$mwm';
			SET max_parallel_maintenance_workers = $workers;
			SELECT sift.merge('idx_$tag', true);
		});

		is($node->safe_psql('postgres',
				"SELECT count(*) FROM sift.segments('idx_$tag') WHERE kind = 'immutable'"),
			'1', "$tag: merged down to 1 immutable segment within $mwm ($workers workers)");

		is($node->safe_psql('postgres',
				"SET enable_seqscan = off; SELECT count(*) FROM t_$tag WHERE body @@> 'common'"),
			$ref_common, "$tag: common term count matches reference");

		is($node->safe_psql('postgres',
				"SET enable_seqscan = off; SELECT count(*) FROM t_$tag WHERE body @@> 'grp5 AND tok7'"),
			$ref_and, "$tag: AND query count matches reference");

		my $got_top = $node->safe_psql('postgres', qq{
			SET enable_seqscan = off;
			SELECT string_agg(id::text || ':' || round(s::numeric, 3)::text, ',' ORDER BY s DESC, id)
			FROM (
				SELECT id, sift.score(ctid) AS s
				FROM t_$tag
				WHERE body @@> 'grp3 OR tok11'
				ORDER BY sift.score(ctid) DESC, id
				LIMIT 10
			) x;
		});
		is($got_top, $ref_top, "$tag: top-10 BM25 scores match reference");

		is($node->safe_psql('postgres', "SELECT sift.verify('idx_$tag', true) IS NOT NULL"),
			't', "$tag: index verifies");
		is($node->safe_psql('postgres', "SELECT sift._test_check('idx_$tag')"),
			'0', "$tag: no orphan pages");

		$node->safe_psql('postgres', "DROP TABLE t_$tag");
	}
}

# Tight sub-direct-read budget (64kB) with 2 workers on a pair: enforces admission on pairs,
# reduces workers to 0, and streams the oversized pair cleanly.
$node->safe_psql('postgres', q{
	CREATE TABLE t_pair (id int PRIMARY KEY, body text) WITH (autovacuum_enabled = off);
	CREATE INDEX idx_pair ON t_pair USING sift (body) WITH (merge_fanin = 2, dead_rewrite_pct = 100);
	INSERT INTO t_pair SELECT id, body FROM docs WHERE id % 2 = 0;
	SELECT sift.promote('idx_pair');
	INSERT INTO t_pair SELECT id, body FROM docs WHERE id % 2 = 1;
	SELECT sift.promote('idx_pair');
});
is($node->safe_psql('postgres', "SELECT count(*) FROM sift.segments('idx_pair') WHERE kind = 'immutable'"),
	'2', 'pair_64kb_w2: starts with 2 overlapping immutable segments');

$node->safe_psql('postgres', q{
	SET maintenance_work_mem = '64kB';
	SET max_parallel_maintenance_workers = 2;
	SELECT sift.merge('idx_pair', true);
});

is($node->safe_psql('postgres', "SELECT count(*) FROM sift.segments('idx_pair') WHERE kind = 'immutable'"),
	'1', 'pair_64kb_w2: oversized pair streamed and merged down to 1 segment');
is($node->safe_psql('postgres', "SET enable_seqscan = off; SELECT count(*) FROM t_pair WHERE body @@> 'common'"),
	$ref_common, 'pair_64kb_w2: common term count matches reference');
is($node->safe_psql('postgres', "SELECT sift.verify('idx_pair', true) IS NOT NULL"),
	't', 'pair_64kb_w2: index verifies');
is($node->safe_psql('postgres', "SELECT sift._test_check('idx_pair')"),
	'0', 'pair_64kb_w2: no orphan pages');

$node->stop;
done_testing();
