/*
 * agg/sip_test.c - test-only SQL functions of the runtime join filter (agg/sip.h), compiled only with SIFT_TESTING and registered by the pg_sift_test
 * extension: sift._test_sip builds filters of many shapes (no key, one, a handful, past the exact keys, tens of thousands; int4 and int8; too small a size
 * for the keys; one builder or four merged) and holds every answer to a sorted array of the keys: a key that was inserted passes at every level, a NULL
 * never does, the exact filter has no false positive and the Bloom one stays near its measured rate. sift._test_sip_filter is the filter as a join
 * semi-filter over two arrays, for the SQL test to compare with PostgreSQL's own join.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "catalog/pg_type_d.h"
#include "funcapi.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/memutils.h"

#include "agg/sip_cases.h"

PG_FUNCTION_INFO_V1(sift_test_sip);
PG_FUNCTION_INFO_V1(sift_test_sip_filter);

/* a filter that took no key prunes every hash, and its blocks live in the context it was created in */
static int
empty_hash_case(void)
{
	MemoryContext cxt = AllocSetContextCreate(CurrentMemoryContext, "sip empty", ALLOCSET_SMALL_SIZES);
	SiftSipFilter *sip = sift_sip_create(cxt, SVEC_I64, 100, sift_sip_budget_bytes());
	uint64		hashes[SIFT_VEC_LEN],
				mask[SIFT_VEC_WORDS];
	int			bad = 0;

	bad += GetMemoryChunkContext(sip) != cxt;
	for (int i = 0; i < SIFT_VEC_LEN; i++)
		hashes[i] = sift_aggk_hash1((uint64) i);
	memset(mask, 0xFF, sizeof(mask));
	bad += sift_sip_probe_hashes(sip, hashes, mask, SIFT_VEC_LEN, NULL) != SIFT_VEC_LEN;
	sift_sip_finalize(sip);
	memset(mask, 0xFF, sizeof(mask));
	bad += sift_sip_probe_hashes(sip, hashes, mask, SIFT_VEC_LEN, NULL) != 0;
	bad += mask[0] != 0;
	MemoryContextDelete(cxt);
	return bad;
}

Datum
sift_test_sip(PG_FUNCTION_ARGS)
{
	int64		bad = empty_hash_case();

	sift_aggkern_init();
	sift_rng_seed(&rng, PG_GETARG_INT64(0));
	for (int i = 0; i < PG_GETARG_INT32(1); i++)
	{
		CHECK_FOR_INTERRUPTS();
		bad += sip_case() != 0;
	}
	PG_RETURN_INT64(bad);
}

/* sift._test_sip_filter(fact int8[], dim int8[], as_int4 bool) RETURNS TABLE(ord int4, pass bool): the rows of fact whose key may join the keys of dim */
Datum
sift_test_sip_filter(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	ArrayType  *fact = PG_GETARG_ARRAYTYPE_P(0),
			   *dim = PG_GETARG_ARRAYTYPE_P(1);
	const SiftVecType type = PG_GETARG_BOOL(2) ? SVEC_I32 : SVEC_I64;
	Datum	   *fd,
			   *dd;
	bool	   *fn,
			   *dn;
	int			nf,
				nd;
	SiftSipFilter *sip;
	Batch		b;

	sift_aggkern_init();
	InitMaterializedSRF(fcinfo, 0);
	deconstruct_array(fact, INT8OID, 8, true, 'd', &fd, &fn, &nf);
	deconstruct_array(dim, INT8OID, 8, true, 'd', &dd, &dn, &nd);
	sip = sift_sip_create(CurrentMemoryContext, type, nd, sift_sip_budget_bytes());
	for (int i = 0; i < nd; i++)
		if (!dn[i])
			sift_sip_insert_i64(sip, DatumGetInt64(dd[i]));
	sift_sip_finalize(sip);
	for (int from = 0; from < nf; from += SIFT_VEC_LEN)
	{
		const int	n = Min(SIFT_VEC_LEN, nf - from);

		batch_init(&b, type, (uint16) n);
		memset(b.mask, 0, sizeof(b.mask));
		for (int i = 0; i < n; i++)
		{
			b.k64[i] = DatumGetInt64(fd[from + i]);
			b.k32[i] = (int32) b.k64[i];
			b.valid[i >> 6] |= (uint64) !fn[from + i] << (i & 63);
			b.mask[i >> 6] |= UINT64CONST(1) << (i & 63);
		}
		sift_sip_probe_vec(sip, &b.v, b.mask, NULL);
		for (int i = 0; i < n; i++)
		{
			Datum		row[2] = {Int32GetDatum(from + i + 1), BoolGetDatum((b.mask[i >> 6] >> (i & 63)) & 1)};
			bool		nulls[2] = {false, false};

			tuplestore_putvalues(rsi->setResult, rsi->setDesc, row, nulls);
		}
		batch_free(&b);
	}
	sift_sip_free(sip);
	return (Datum) 0;
}

#endif							/* SIFT_TESTING */
