#include "postgres.h"

#include "port/pg_bitutils.h"
#include "utils/datum.h"

#include "agg/datum.h"
#include "agg/expr/pg.h"
#include "host_pg/ffi_pg.h"

extern SiftStatus sift_pgexpr_eval_mask(SiftAggPgExpr *x, const SiftVec *const *inputs,
										MemoryContext result, const uint64 *mask, int first, int nw, SiftErrBuf *err);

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
					slot->tts_values[i] = sift_agg_vec_datum(inputs[i], r, x->in[i].typid,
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
