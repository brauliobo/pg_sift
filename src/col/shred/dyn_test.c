/*
 * col/shred/dyn_test.c - test-only SQL helper exercising Format 2.1 dynamic JSONB shredding & pruning.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "catalog/pg_type.h"
#include "funcapi.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"

#include "col/shred/dyn.h"

PG_FUNCTION_INFO_V1(sift_test_dyn_jsonb_roundtrip);

/*
 * (docs jsonb[], max_subcols int4, granule_rows int4, probe_key text,
 *  probe_lo int8, probe_hi int8, probe_val int8, probe_str text)
 * -> (n_distinct_keys int4, n_subcols int4, mixed_type_subcols int4, blob_values int4,
 *     raw_input_bytes int8, subcol_bytes int8, residual_bytes int8, wire_bytes int8,
 *     reconstructed_ok bool, zone_pruned_granules int4, skip_pruned_granules int4)
 */
Datum
sift_test_dyn_jsonb_roundtrip(PG_FUNCTION_ARGS)
{
	ArrayType  *arr = PG_GETARG_ARRAYTYPE_P(0);
	int32		max_subcols = PG_GETARG_INT32(1);
	int32		gran_rows = PG_GETARG_INT32(2);
	text	   *probe_key_t = PG_GETARG_TEXT_PP(3);
	int64		probe_lo = PG_GETARG_INT64(4);
	int64		probe_hi = PG_GETARG_INT64(5);
	int64		probe_val = PG_GETARG_INT64(6);
	text	   *probe_str_t = PG_GETARG_TEXT_PP(7);
	Datum	   *elems = NULL;
	bool	   *nulls = NULL;
	int			nelems = 0;
	SiftDynConfig cfg = {
		.max_subcols = max_subcols > 0 ? (uint32) max_subcols : SIFT_DYN_SUBCOL_DEFAULT,
		.min_rows_promote = 2,
		.granule_rows = gran_rows > 0 ? (uint32) gran_rows : 64,
		.blob_threshold = SIFT_DYN_BLOB_THRESHOLD
	};
	SiftDynBuilder *b;
	SiftDynPart *part;
	SiftDynPart *wire_part;
	SiftDynStats st;
	void	   *wire = NULL;
	uint64		wire_len = 0;
	bool		reconstructed_ok = true;
	int32		zone_pruned = 0;
	int32		skip_pruned = 0;
	int			subcol;
	ReturnSetInfo *rsinfo = (ReturnSetInfo *) fcinfo->resultinfo;
	TupleDesc	td;
	Datum		v[11];
	bool		n[11] = {false};

	if (rsinfo == NULL || !IsA(rsinfo, ReturnSetInfo))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("set-valued function called in context that cannot accept a set")));
	InitMaterializedSRF(fcinfo, 0);
	td = rsinfo->setDesc;

	deconstruct_array(arr, JSONBOID, -1, false, TYPALIGN_INT, &elems, &nulls, &nelems);

	b = sift_dyn_builder_create(&cfg);
	for (int i = 0; i < nelems; i++)
	{
		if (nulls[i])
		{
			sift_dyn_builder_begin_row(b);
			sift_dyn_builder_end_row(b);
		}
		else
		{
			Jsonb	   *jb = DatumGetJsonbP(elems[i]);

			sift_dyn_builder_add_jsonb(b, jb);
		}
	}

	part = sift_dyn_builder_finish(b);
	sift_dyn_builder_free(b);

	wire = sift_dyn_serialize(part, &wire_len);
	wire_part = sift_dyn_deserialize(wire, wire_len);
	st = sift_dyn_part_stats(wire_part);

	/* Verify exact JSONB reconstruction after SEC_DYN_JSONB serialize/deserialize roundtrip */
	for (int i = 0; i < nelems && reconstructed_ok; i++)
	{
		if (nulls[i])
			continue;
		Jsonb	   *orig = DatumGetJsonbP(elems[i]);
		Jsonb	   *got = sift_dyn_reconstruct_jsonb(wire_part, (uint32) i);

		if (got == NULL || !DatumGetBool(DirectFunctionCall2(jsonb_eq, JsonbPGetDatum(orig), JsonbPGetDatum(got))))
			reconstructed_ok = false;
	}

	/* Verify per-granule zone map + bloom skip pruning on probe_key (even with mixed types & >4 KB blobs) */
	subcol = sift_dyn_find_subcol(wire_part, VARDATA_ANY(probe_key_t), (uint32) VARSIZE_ANY_EXHDR(probe_key_t));
	if (subcol >= 0)
	{
		const char *ps = VARDATA_ANY(probe_str_t);
		uint32		pslen = (uint32) VARSIZE_ANY_EXHDR(probe_str_t);

		for (uint32 g = 0; g < st.ngranules; g++)
		{
			const SiftDynZone *z = sift_dyn_subcol_zone(wire_part, subcol, g);

			if (!sift_dyn_zone_may_match_i64(z, probe_lo, probe_hi))
				zone_pruned++;
			if (!sift_dyn_skip_may_match_i64(z, probe_val) || (pslen > 0 && !sift_dyn_skip_may_match_str(z, ps, pslen)))
				skip_pruned++;
		}
	}

	sift_dyn_part_free(wire_part);
	sift_dyn_part_free(part);
	if (wire != NULL)
		pfree(wire);

	v[0] = Int32GetDatum((int32) st.n_distinct_keys);
	v[1] = Int32GetDatum((int32) st.n_subcols);
	v[2] = Int32GetDatum((int32) st.mixed_type_subcols);
	v[3] = Int32GetDatum((int32) st.blob_values);
	v[4] = Int64GetDatum((int64) st.raw_input_bytes);
	v[5] = Int64GetDatum((int64) st.subcol_bytes);
	v[6] = Int64GetDatum((int64) st.residual_bytes);
	v[7] = Int64GetDatum((int64) wire_len);
	v[8] = BoolGetDatum(reconstructed_ok);
	v[9] = Int32GetDatum(zone_pruned);
	v[10] = Int32GetDatum(skip_pruned);

	tuplestore_putvalues(rsinfo->setResult, td, v, n);
	return (Datum) 0;
}

#endif
