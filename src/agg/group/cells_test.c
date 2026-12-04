/*
 * agg/group/cells_test.c - test-only SQL function sift._test_dist_cells, compiled only with SIFT_TESTING: the distinct values of pre-aggregated cells (agg/group/cells.c) for one
 * COUNT(DISTINCT) of an int8 argument, or for two over the same argument (a fused group, agg/group/dist_tiered.c), fed in batches of the size asked for. A NULL element of vals is a NaN,
 * one more distinct value; keys NULL feeds a set of no keys. It gives each group with its counts.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "catalog/pg_type_d.h"
#include "fmgr.h"
#include "funcapi.h"
#include "utils/array.h"
#include "utils/tuplestore.h"

#include "agg/group/int.h"
#include "core/compat.h"

PG_FUNCTION_INFO_V1(sift_test_dist_cells);

static SiftAggSpec *
make_spec(bool keyed, bool fused)
{
	SiftAggSpec *spec = palloc0(sizeof(SiftAggSpec));

	spec->nkeys = keyed ? 1 : 0;
	spec->key = palloc0(sizeof(SiftAggCol));
	spec->key[0] = (SiftAggCol) {.attno = 1,.typid = INT4OID};
	spec->naggs = fused ? 2 : 1;
	spec->agg = palloc0(spec->naggs * sizeof(SiftAggCall));
	for (int j = 0; j < spec->naggs; j++)
		spec->agg[j] = (SiftAggCall) {.kind = SAGG_COUNT_DISTINCT,.arg = {.attno = 2,.typid = INT8OID},.restype = INT8OID};
	return spec;
}

static TupleDesc
group_desc(const SiftAggSpec *spec)
{
	TupleDesc	desc = CreateTemplateTupleDesc(spec->nkeys + spec->naggs);

	if (spec->nkeys > 0)
		TupleDescInitEntry(desc, 1, "k", INT4OID, -1, 0);
	for (int j = 0; j < spec->naggs; j++)
		TupleDescInitEntry(desc, spec->nkeys + 1 + j, "n", INT8OID, -1, 0);
	sift_tupdesc_finalize(desc);
	return BlessTupleDesc(desc);
}

static SiftVec
vec_of(SiftVecType type)
{
	return (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO),
		.valid = palloc0(SIFT_VEC_WORDS * sizeof(uint64)),.nan = palloc0(SIFT_VEC_WORDS * sizeof(uint64)),.dense = true,.type = type};
}

/* (vals int8[], keys int4[], batch int4, fused bool): (k, n, n2) of each group */
Datum
sift_test_dist_cells(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	Datum	   *vals,
			   *keys = NULL;
	bool	   *vnull,
			   *knull = NULL;
	int			n;
	const int	batch = Min(PG_GETARG_INT32(2), SIFT_VEC_LEN);
	SiftAggSpec *spec = make_spec(!PG_ARGISNULL(1), PG_GETARG_BOOL(3));
	SiftAggGroup *g = sift_agg_group_new(spec, CurrentMemoryContext, group_desc(spec));
	SiftVec		kv = vec_of(SVEC_I32),
				av = vec_of(SVEC_I64);
	SiftVec    *keyvec[1] = {&kv};
	SiftVec   **argvec = palloc(sift_agg_spec_nvec(spec) * sizeof(SiftVec *));
	SiftBatchSel bs;
	Datum		values[3];
	bool		nulls[3];

	deconstruct_array(PG_GETARG_ARRAYTYPE_P(0), INT8OID, sizeof(int64), FLOAT8PASSBYVAL, TYPALIGN_DOUBLE, &vals, &vnull, &n);
	if (spec->nkeys > 0)
		deconstruct_array_builtin(PG_GETARG_ARRAYTYPE_P(1), INT4OID, &keys, &knull, &n);
	for (int v = 0; v < sift_agg_spec_nvec(spec); v++)
		argvec[v] = &av;
	kv.all_valid = true;
	for (int at = 0; at < n; at += batch)
	{
		const uint16 m = (uint16) Min(batch, n - at);

		bs = (SiftBatchSel) {.n_raw = m,.n_active = m,.all_active = true};
		memset(av.valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
		memset((uint64 *) av.nan, 0, SIFT_VEC_WORDS * sizeof(uint64));
		for (uint16 r = 0; r < m; r++)
		{
			bs.mask[r >> 6] |= UINT64CONST(1) << (r & 63);
			((int32 *) kv.data)[r] = keys != NULL ? DatumGetInt32(keys[at + r]) : 0;
			((int64 *) av.data)[r] = vnull[at + r] ? 0 : DatumGetInt64(vals[at + r]);
			((uint64 *) (vnull[at + r] ? av.nan : av.valid))[r >> 6] |= UINT64CONST(1) << (r & 63);
		}
		kv.len = av.len = m;
		for (int j = 0; j < spec->naggs; j++)
			sift_agg_group_update_dist_cells(g, j, &bs, keyvec, argvec, false);
	}
	InitMaterializedSRF(fcinfo, 0);
	sift_agg_group_finish(g);
	while (sift_agg_group_next(g, values, nulls))
	{
		Datum		out[3] = {spec->nkeys > 0 ? values[0] : (Datum) 0, values[spec->nkeys], spec->naggs > 1 ? values[spec->nkeys + 1] : (Datum) 0};
		bool		on[3] = {spec->nkeys == 0 || nulls[0], nulls[spec->nkeys], spec->naggs < 2};

		tuplestore_putvalues(rsi->setResult, rsi->setDesc, out, on);
	}
	PG_RETURN_NULL();
}

#endif							/* SIFT_TESTING */
