#include "postgres.h"

#include "int.h"

extern void kt_cpu_init(void);
extern void kt_cpu_level(SiftSimdLevel level);

static void
check_batch_masks(void)
{
	const SiftColDef leaf = {0, -1, SIFT_COLK_SCALAR, SIFT_COLS_INT, 0, 1, SIFT_COLT_INT8, "value"};
	SiftColSchema *schema = sift_cschema_create(CurrentMemoryContext, &leaf, 1);
	SiftColBatch *batch = sift_cbatch_create(CurrentMemoryContext, schema);
	SiftColValue value = {0};
	SiftColRow row = {.ncols = 1, .val = &value};

	for (int pass = 0; pass < 2; pass++)
	{
		sift_cbatch_reset(batch, 0);
		for (uint32 r = 0; r < 513; r++)
		{
			ItemPointerSet(&row.tid, r / MaxHeapTuplesPerPage, 1 + r % MaxHeapTuplesPerPage);
			value.isnull = pass == 0 && (r == 0 || r == 511);
			value.overflow = pass == 0 && (r == 63 || r == 512);
			value.v.i = r;
			sift_cbatch_add(batch, &row);
		}
		for (uint32 r = 0; r < 513; r++)
		{
			SiftColValue got;

			sift_cbatch_value(batch, 0, r, &got);
			SIFT_CHECK(got.overflow == (pass == 0 && (r == 63 || r == 512)));
			SIFT_CHECK(got.isnull == (pass == 0 && (r == 0 || r == 63 || r == 511 || r == 512)));
			SIFT_CHECK(got.isnull || got.v.i == r);
		}
	}
	pgshim_reset();
}

static void
run_round(TCtx *t, uint32 nrows)
{
	Case	   *c = gen_case(t);
	uint32		n;
	SiftKey    *keys = gen_keys(t, c->sb, nrows, &n);
	SiftColRow *rows = gen_rows(t, c, keys, n);
	SiftColBatch *b = batch_of(c, rows, n);
	SiftColBatch *copy = sift_cbatch_create(CurrentMemoryContext, c->schema);

	check_batch_rows(t, "batch", c, b, rows, n);

	sift_cbatch_reset(copy, c->sb);
	for (uint32 r = 0; r < n; r++)
		sift_cbatch_add_from(copy, b, r);
	check_batch_rows(t, "add_from", c, copy, rows, n);

	check_schema(t, c);
	check_dict(t);
	check_unit(t, c, b, rows, n, NULL);
	check_unit(t, c, b, rows, n, random_policy(t, c->schema->ncols));

	sift_cbatch_reset(b, c->sb + 1);
	CHECK(t, b->nrows == 0 && test_batch_column(b, 0).n == 0, "reset leaves rows");
	check_merge(t, c, keys, n);
	check_errors(t, c, rows, n);
	check_vers(t, c, rows, n);
}

static TCtx
roundtrip(uint64 seed, uint32 count, int rounds)
{
	TCtx		t = {0};

	pg_prng_seed(&t.rng, seed);
	for (int i = 0; i < rounds; i++)
	{
		run_round(&t, count);
		pgshim_reset();
	}
	SIFT_CHECK(t.failures == 0);
	return t;
}

int
main(void)
{
	uint32		encodings = 0;
	int64		checks = 0;
	TCtx		t;

	kt_cpu_init();
	check_batch_masks();
	for (int seed = 1; seed <= 10; seed++)
	{
		t = roundtrip(seed, 300, 3);
		checks += t.checks;
		encodings |= t.encodings;
	}
	SIFT_CHECKF(checks > 10000 && encodings == 3839, "encodings = %u", encodings);
	SIFT_CHECK(sift_check_failures == 0);
	SIFT_CHECK(roundtrip(2, 1500, 1).checks > 1000);
	SIFT_CHECK(roundtrip(4, 1, 4).checks > 1000);
	for (int seed = 10; seed <= 15; seed++)
		roundtrip(seed, 1 + seed * 997 % 300, 1);

	kt_cpu_level(SIFT_SIMD_SCALAR);
	t = roundtrip(5, 600, 1);
	for (int level = SIFT_SIMD_AVX2; level <= SIFT_SIMD_TOP; level++)
	{
		kt_cpu_level(level);
		SIFT_CHECK(roundtrip(5, 600, 1).checks == t.checks);
	}
	return 0;
}

bool
ItemPointerEquals(ItemPointer a, ItemPointer b)
{
	return ItemPointerGetBlockNumber(a) == ItemPointerGetBlockNumber(b) &&
		ItemPointerGetOffsetNumber(a) == ItemPointerGetOffsetNumber(b);
}
