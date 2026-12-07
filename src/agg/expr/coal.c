/*
 * agg/expr/coal.c - vectorized COALESCE fast path and batch/row derivation for PG expressions (agg/expr/pg.h).
 */
#include "postgres.h"

#include "access/detoast.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"

#include "agg/datum.h"
#include "agg/expr/pg.h"

static bool
coal_types_match(Oid a, Oid b)
{
	return a == b || ((a == TEXTOID || a == VARCHAROID) && (b == TEXTOID || b == VARCHAROID));
}

static const Node *
coal_unrelabel(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
	{
		const RelabelType *rt = (const RelabelType *) n;
		const Oid	at = getBaseType(exprType((const Node *) rt->arg));
		const Oid	res = getBaseType(rt->resulttype);

		if (!coal_types_match(at, res))
			return NULL;
		n = (const Node *) rt->arg;
	}
	return n;
}

void
sift_agg_coal_plan_init(SiftAggPgExpr *x, const Expr *e)
{
	const CoalesceExpr *ce;
	Oid			rtype;
	bool		all_simple = true;

	if (!IsA(e, CoalesceExpr))
		return;
	ce = (const CoalesceExpr *) e;
	rtype = getBaseType(ce->coalescetype);
	if (ce->args == NIL || rtype != getBaseType(exprType((const Node *) e)))
		return;
	foreach_ptr(Node, raw, ce->args)
	{
		const Node *a = coal_unrelabel(raw);
		SiftCoalesceArg *ca;

		if (a == NULL || x->coal.nargs >= SIFT_AGG_MAX_COLS)
		{
			all_simple = false;
			break;
		}
		ca = &x->coal.arg[x->coal.nargs];
		if (IsA(a, Const))
		{
			const Const *c = (const Const *) a;

			if (!c->constisnull && !coal_types_match(getBaseType(c->consttype), rtype))
			{
				all_simple = false;
				break;
			}
			ca->is_const = true;
			ca->constisnull = c->constisnull;
			ca->constval = c->constvalue;
			if (!c->constisnull && !x->eval_byval && sift_agg_class(getBaseType(c->consttype)) == SAGG_C_TEXT)
				ca->constval = PointerGetDatum(pg_detoast_datum_packed((struct varlena *) DatumGetPointer(c->constvalue)));
			x->coal.nargs++;
			if (!c->constisnull)
				break;
		}
		else if (IsA(a, Var))
		{
			const Var  *v = (const Var *) a;
			const int	idx = v->varattno - 1;

			if (v->varno != SIFT_AGG_PGX_RELID || v->varlevelsup != 0 ||
				v->varattno < 1 || v->varattno > x->nin ||
				x->in[idx].scale != 0 || !coal_types_match(x->in[idx].typid, rtype))
			{
				all_simple = false;
				break;
			}
			ca->is_const = false;
			ca->in_idx = idx;
			x->coal.nargs++;
		}
		else
		{
			all_simple = false;
			break;
		}
	}
	if (x->coal.nargs > 0)
	{
		x->coal.active = true;
		x->coal.all_simple = all_simple;
	}
}

static inline Datum
vec_datum_in_result(const SiftAggPgExpr *x, const SiftVec *sv, int idx, uint16 r, bool nan)
{
	MemoryContext old = MemoryContextSwitchTo(x->result_cx);
	Datum		d = nan ? sift_agg_numeric_nan() : sift_agg_native_datum(sv, r, x->in[idx].typid, x->in[idx].scale);

	if (sv->type == SVEC_DATUM)
		d = datumCopy(d, false, x->eval_typlen);
	MemoryContextSwitchTo(old);
	return d;
}

void
sift_agg_coal_eval(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs)
{
	const uint16 nwords = (bs->n_raw + 63) / 64;
	uint64		rem[SIFT_VEC_WORDS];

	memcpy(rem, bs->mask, nwords * sizeof(uint64));
	for (int a = 0; a < x->coal.nargs; a++)
	{
		const SiftCoalesceArg *ca = &x->coal.arg[a];
		bool		any = false;

		for (uint16 w = 0; w < nwords; w++)
			any |= rem[w] != 0;
		if (!any)
			return;
		if (ca->is_const)
		{
			if (ca->constisnull)
				continue;
			for (uint16 w = 0; w < nwords; w++)
				for (uint64 bits = rem[w]; bits != 0; bits &= bits - 1)
				{
					const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));

					x->isnull[r] = false;
					if (!x->eval_byval)
					{
						MemoryContext old = MemoryContextSwitchTo(x->result_cx);

						x->vals[r] = datumCopy(ca->constval, false, x->eval_typlen);
						MemoryContextSwitchTo(old);
					}
					else
						x->vals[r] = ca->constval;
				}
			return;
		}
		{
			const SiftVec *sv = in[ca->in_idx];

			for (uint16 w = 0; w < nwords; w++)
				for (uint64 bits = rem[w]; bits != 0; bits &= bits - 1)
				{
					const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));
					const bool	nan = sift_vec_nan_at(sv, r);

					if (!nan && !sift_vec_valid_at(sv, r))
						continue;
					rem[w] &= ~(UINT64CONST(1) << (r & 63));
					x->isnull[r] = false;
					x->vals[r] = !x->eval_byval ? vec_datum_in_result(x, sv, ca->in_idx, r, nan) :
						sift_agg_native_datum(sv, r, x->in[ca->in_idx].typid, x->in[ca->in_idx].scale);
				}
		}
	}
	for (uint16 w = 0; w < nwords; w++)
		for (uint64 bits = rem[w]; bits != 0; bits &= bits - 1)
		{
			const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));

			if (x->coal.all_simple)
			{
				x->isnull[r] = true;
				x->vals[r] = (Datum) 0;
			}
			else
				sift_agg_pgexpr_eval_one(x, in, r);
		}
}

void
sift_agg_coal_put_const(const SiftAggPgExpr *x, Datum val, uint16 r, SiftVxOut *out)
{
	if (x->res_native)
		sift_agg_result_put(x->restype, out->data, r, val);
	else
		((Datum *) out->data)[r] = val;
}

static void
coal_put_vec(const SiftAggPgExpr *x, const SiftVec *sv, uint64 take, uint16 w, SiftVxOut *out)
{
	const bool	native = x->res_native;

	if (sv->type == SVEC_DATUM)
	{
		MemoryContext old = MemoryContextSwitchTo(x->result_cx != NULL ? x->result_cx : x->econtext->ecxt_per_tuple_memory);

		for (uint64 bits = take; bits != 0; bits &= bits - 1)
		{
			const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));

			sift_agg_coal_put_const(x, ((const Datum *) sv->data)[r], r, out);
		}
		MemoryContextSwitchTo(old);
		return;
	}
	for (uint64 bits = take; bits != 0; bits &= bits - 1)
	{
		const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));

		if (native && sv->type == SVEC_STRVIEW)
			((SiftStrView *) out->data)[r] = ((const SiftStrView *) sv->data)[r];
		else if (native && sv->type == SVEC_DICT32)
		{
			const SiftGranuleDict *d = sv->dict;
			const uint32 c = ((const uint32 *) sv->data)[r];

			((SiftStrView *) out->data)[r] = sift_vx_strview((const uint8 *) (d->bytes + d->off[c]), d->off[c + 1] - d->off[c]);
		}
		else if (native && sv->type == SVEC_F64)
			((double *) out->data)[r] = ((const double *) sv->data)[r];
		else if (native && (sv->type == SVEC_I64 || sv->type == SVEC_I32 || sv->type == SVEC_BOOL))
			((int64 *) out->data)[r] = sv->type == SVEC_I32 ? ((const int32 *) sv->data)[r] :
				sv->type == SVEC_BOOL ? ((const uint8 *) sv->data)[r] : ((const int64 *) sv->data)[r];
	}
}

static bool
coal_can_put_vec(const SiftAggPgExpr *x, const SiftVec *sv)
{
	return sv->nan == NULL && (x->res_native ?
		(sv->type == SVEC_STRVIEW || sv->type == SVEC_DICT32 || sv->type == SVEC_F64 ||
		 sv->type == SVEC_I64 || sv->type == SVEC_I32 || sv->type == SVEC_BOOL || sv->type == SVEC_DATUM) :
		(sv->type == SVEC_DATUM && sv->typid == x->restype));
}

void
sift_agg_coal_derive(SiftAggPgExpr *x, const SiftVec *const *in, const SiftBatchSel *bs, SiftVxOut *out)
{
	const uint16 nwords = (bs->n_raw + 63) / 64;
	uint64		rem[SIFT_VEC_WORDS];
	uint16		rem_n = 0;
	bool		all_valid = bs->all_active;
	bool		fallback = false;

	if (x->result_cx != NULL)
		MemoryContextReset(x->result_cx);
	memset(out->valid, 0, sizeof(out->valid));
	memcpy(rem, bs->mask, nwords * sizeof(uint64));
	for (int a = 0; a < x->coal.nargs; a++)
	{
		const SiftCoalesceArg *ca = &x->coal.arg[a];
		bool		any = false;

		for (uint16 w = 0; w < nwords; w++)
			any |= rem[w] != 0;
		if (!any)
			break;
		if (ca->is_const)
		{
			MemoryContext old;

			if (ca->constisnull)
				continue;
			old = MemoryContextSwitchTo(x->result_cx != NULL ? x->result_cx : x->econtext->ecxt_per_tuple_memory);
			for (uint16 w = 0; w < nwords; w++)
			{
				out->valid[w] |= rem[w];
				for (uint64 bits = rem[w]; bits != 0; bits &= bits - 1)
					sift_agg_coal_put_const(x, ca->constval, (uint16) (w * 64 + __builtin_ctzll(bits)), out);
				rem[w] = 0;
			}
			MemoryContextSwitchTo(old);
			break;
		}
		{
			const SiftVec *sv = in[ca->in_idx];

			if (!coal_can_put_vec(x, sv))
			{
				fallback = true;
				break;
			}
			for (uint16 w = 0; w < nwords; w++)
			{
				const uint64 take = rem[w] & (sv->all_valid ? ~UINT64CONST(0) : sv->valid[w]);

				if (take == 0)
					continue;
				out->valid[w] |= take;
				rem[w] &= ~take;
				coal_put_vec(x, sv, take, w, out);
			}
		}
	}
	for (uint16 w = 0; w < nwords; w++)
		for (uint64 bits = rem[w]; bits != 0; bits &= bits - 1)
			rem_n++;
	if (rem_n > 0)
	{
		if (x->coal.all_simple && !fallback)
			all_valid = false;
		else
		{
			SiftBatchSel rem_bs = {.n_raw = bs->n_raw,.n_active = rem_n};

			memcpy(rem_bs.mask, rem, nwords * sizeof(uint64));
			sift_agg_pgexpr_eval_rows(x, in, &rem_bs);
			sift_agg_pgexpr_derive_put(x, rem, nwords, out, &all_valid);
		}
	}
	sift_agg_pgexpr_derive_end(x, bs, all_valid, out);
}

void
sift_agg_pgexpr_derive_begin(SiftAggPgExpr *x, SiftVxOut *out)
{
	CHECK_FOR_INTERRUPTS();
	sift_agg_pgexpr_resolve(x);
	if (x->result_cx != NULL)
		MemoryContextReset(x->result_cx);
	memset(out->valid, 0, sizeof(out->valid));
}

void
sift_agg_pgexpr_derive_row(SiftAggPgExpr *x, const SiftVec *const *in, uint16 r, SiftVxOut *out, bool *all_valid)
{
	const uint64 bit = UINT64CONST(1) << (r & 63);
	MemoryContext old;

	if (x->coal.active)
	{
		bool		fallback = false;

		for (int a = 0; a < x->coal.nargs; a++)
		{
			const SiftCoalesceArg *ca = &x->coal.arg[a];

			if (ca->is_const)
			{
				if (ca->constisnull)
					continue;
				out->valid[r >> 6] |= bit;
				old = MemoryContextSwitchTo(x->result_cx != NULL ? x->result_cx : x->econtext->ecxt_per_tuple_memory);
				sift_agg_coal_put_const(x, ca->constval, r, out);
				MemoryContextSwitchTo(old);
				return;
			}
			{
				const SiftVec *sv = in[ca->in_idx];

				if (!coal_can_put_vec(x, sv))
				{
					fallback = true;
					break;
				}
				if (!sift_vec_valid_at(sv, r))
					continue;
				out->valid[r >> 6] |= bit;
				coal_put_vec(x, sv, bit, r >> 6, out);
				return;
			}
		}
		if (x->coal.all_simple && !fallback)
		{
			*all_valid = false;
			return;
		}
	}
	sift_agg_pgexpr_eval_one(x, in, r);
	if (x->isnull[r])
	{
		*all_valid = false;
		return;
	}
	out->valid[r >> 6] |= bit;
	old = MemoryContextSwitchTo(x->result_cx != NULL ? x->result_cx : x->econtext->ecxt_per_tuple_memory);
	sift_agg_coal_put_const(x, x->vals[r], r, out);
	MemoryContextSwitchTo(old);
}

void
sift_agg_pgexpr_derive_end(SiftAggPgExpr *x, const SiftBatchSel *bs, bool all_valid, SiftVxOut *out)
{
	const bool	native = x->res_native;
	const Oid	restype = x->restype;

	out->vec = (SiftVec) {.data = out->data,.valid = out->valid,.len = bs->n_raw,.all_valid = all_valid,.dense = true,
	.type = native ? sift_agg_result_vec_type(restype) : SVEC_DATUM,.typid = native ? InvalidOid : restype,.typlen = x->res_typlen,.typbyval = x->res_typbyval};
}
