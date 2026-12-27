#include "postgres.h"

#include "port/pg_bitutils.h"
#include "utils/datum.h"
#include "utils/builtins.h"
#include "agg/group/ffi.h"

#include "agg/ffi.h"
#include "agg/expr/pg.h"
#include "core/ffi.h"
#include "host_pg/ffi_pg.h"

extern SiftStatus sift_pgexpr_eval_mask(SiftAggPgExpr *x, const SiftVec *const *inputs,
										MemoryContext result, const uint64 *mask, int first, int nw, SiftErrBuf *err);

static inline Datum
pgexpr_input(const SiftVec *v, uint16 r, Oid typid, int scale, bool *isnull)
{
	if (v->nan || typid == NUMERICOID)
		return sift_agg_vec_datum(v, r, typid, scale, isnull);
	*isnull = !is_valid(v, r);
	if (*isnull)
		return (Datum)0;
	switch (v->type)
	{
		case SVEC_DATUM:
			return ((const Datum *)v->data)[r];
		case SVEC_BOOL:
		case SVEC_I32:
		case SVEC_I64:
		{
			int64 x = sift_vec_int(v, r);

			if (typid == INT2OID)
				return (Datum)(uint16)x;
			if (typid == INT4OID || typid == DATEOID)
				return (Datum)(uint32)x;
			return typid == BOOLOID ? BoolGetDatum(x != 0) : (Datum)x;
		}
		case SVEC_F64:
		{
			double x = ((const double *)v->data)[r];

			return typid == FLOAT4OID ? sift_f4_datum(x) : Float8GetDatum(x);
		}
		case SVEC_STRVIEW:
		case SVEC_DICT32:
		{
			const uint8 *bytes;
			uint32 len;

			sift_rs_rows_text_at(v, r, &bytes, &len);
			return PointerGetDatum(cstring_to_text_with_len((const char *)bytes, (int)len));
		}
		default:
			return sift_agg_vec_datum(v, r, typid, scale, isnull);
	}
}

SiftStatus
sift_pgexpr_eval_mask(SiftAggPgExpr *x, const SiftVec *const *inputs,
					  MemoryContext result, const uint64 *mask, int first, int nw, SiftErrBuf *err)
{
	SiftStatus	st;
	ExprContext *ec = x->econtext;
	TupleTableSlot *slot = x->slot;
	MemoryContext caller = CurrentMemoryContext;

	SIFT_HOST_TRY(err, st)
	{
		for (int w = 0; w < nw; w++)
		{
			for (uint64 bits = mask[w]; bits; bits &= bits - 1)
			{
				uint16		r = first + w * 64 + pg_rightmost_one_pos64(bits);
				Datum		value;

				MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
				ExecClearTuple(slot);
				for (int i = 0; i < x->nin; i++)
					slot->tts_values[i] = pgexpr_input(inputs[i], r, x->in[i].typid,
															 x->in[i].scale, &slot->tts_isnull[i]);
				ExecStoreVirtualTuple(slot);
				value = ExecEvalExpr(x->state, ec, &x->isnull[r]);
				if (!x->eval_byval && !x->isnull[r])
				{
					MemoryContextSwitchTo(result);
					value = datumCopy(value, false, x->eval_typlen);
				}
				x->vals[r] = value;
				MemoryContextSwitchTo(caller);
				ResetExprContext(ec);
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
