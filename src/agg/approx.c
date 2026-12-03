/*
 * agg/approx.c - sift.approx_count_distinct(x): the aggregate behind the opt-in approximate distinct count (docs/USAGE.md "Approximate distinct counts"). An
 * ordinary aggregate over any type with a hash operator class: the state is a HyperLogLog sketch (col/hll.h) of the extended hash of each value, so the
 * normal plan, the parallel plan and SiftAgg (which hashes the same way, or reads the sketches a unit stores) give the same number. count(DISTINCT) is
 * not touched by it: nothing rewrites one into the other.
 */
#include "postgres.h"

#include "catalog/pg_aggregate.h"
#include "catalog/pg_type_d.h"
#include "fmgr.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"
#include "utils/typcache.h"
#include "utils/uuid.h"

#include "agg/cube.h"
#include "agg/gen/gen.h"
#include "col/hll.h"
#include "core/damage.h"

PG_FUNCTION_INFO_V1(sift_approx_trans);
PG_FUNCTION_INFO_V1(sift_approx_combine);
PG_FUNCTION_INFO_V1(sift_approx_serial);
PG_FUNCTION_INFO_V1(sift_approx_deserial);
PG_FUNCTION_INFO_V1(sift_approx_final);

typedef enum ApproxHashKind
{
	APPROX_HASH_GENERIC = 0,
	APPROX_HASH_I16,
	APPROX_HASH_I32,
	APPROX_HASH_I64,
	APPROX_HASH_TEXT,
	APPROX_HASH_UUID
} ApproxHashKind;

typedef struct ApproxHash
{
	ApproxHashKind kind;
	Oid			collid;
	FmgrInfo	fn;
} ApproxHash;

static ApproxHashKind
approx_hash_kind(Oid typid, Oid collid)
{
	switch (typid)
	{
		case INT2OID:
			return APPROX_HASH_I16;
		case INT4OID:
		case DATEOID:
			return APPROX_HASH_I32;
		case INT8OID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			return APPROX_HASH_I64;
		case TEXTOID:
		case VARCHAROID:
			return (!OidIsValid(collid) || get_collation_isdeterministic(collid)) ? APPROX_HASH_TEXT : APPROX_HASH_GENERIC;
		case UUIDOID:
			return APPROX_HASH_UUID;
		default:
			return APPROX_HASH_GENERIC;
	}
}

static inline uint64
approx_hash_datum(const ApproxHash *ah, Datum d)
{
	switch (ah->kind)
	{
		case APPROX_HASH_I16:
			return sift_hll_hash_i32((int32) DatumGetInt16(d));
		case APPROX_HASH_I32:
			return sift_hll_hash_i32(DatumGetInt32(d));
		case APPROX_HASH_I64:
			return sift_hll_hash_i64(DatumGetInt64(d));
		case APPROX_HASH_TEXT:
			{
				text	   *t = DatumGetTextPP(d);

				return sift_hll_hash_bytes(VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
			}
		case APPROX_HASH_UUID:
			return sift_hll_hash_bytes(DatumGetUUIDP(d)->data, UUID_LEN);
		default:
			return DatumGetUInt64(FunctionCall2Coll((FmgrInfo *) &ah->fn, ah->collid, d, UInt64GetDatum(0)));
	}
}

static MemoryContext
approx_cxt(FunctionCallInfo fcinfo)
{
	MemoryContext aggcxt;

	if (!AggCheckCallContext(fcinfo, &aggcxt))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("the support functions of sift.approx_count_distinct run only inside the aggregate"), errhint("Call sift.approx_count_distinct(x).")));
	return aggcxt;
}

static SiftHll *
approx_state(FunctionCallInfo fcinfo)
{
	MemoryContext aggcxt = approx_cxt(fcinfo);
	SiftHll    *h;

	if (!PG_ARGISNULL(0))
		return (SiftHll *) PG_GETARG_POINTER(0);
	h = MemoryContextAlloc(aggcxt, sizeof(SiftHll));
	sift_hll_init(h, aggcxt);
	return h;
}

Datum
sift_approx_trans(PG_FUNCTION_ARGS)
{
	SiftHll    *h = approx_state(fcinfo);
	ApproxHash *ah = fcinfo->flinfo->fn_extra;

	if (!PG_ARGISNULL(1))
	{
		if (ah == NULL)
		{
			Oid			typid = get_fn_expr_argtype(fcinfo->flinfo, 1);
			Oid			collid = PG_GET_COLLATION();
			ApproxHashKind kind = approx_hash_kind(typid, collid);

			ah = MemoryContextAllocZero(fcinfo->flinfo->fn_mcxt, sizeof(ApproxHash));
			ah->kind = kind;
			ah->collid = collid;
			if (kind == APPROX_HASH_GENERIC)
			{
				TypeCacheEntry *tc = lookup_type_cache(typid, TYPECACHE_HASH_EXTENDED_PROC_FINFO);

				if (!OidIsValid(tc->hash_extended_proc))
					ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("could not identify an extended hash function for type %s", format_type_be(typid)),
									errhint("sift.approx_count_distinct needs a type with a hash operator class.")));
				fmgr_info_copy(&ah->fn, &tc->hash_extended_proc_finfo, fcinfo->flinfo->fn_mcxt);
			}
			fcinfo->flinfo->fn_extra = ah;
		}
		sift_hll_add(h, approx_hash_datum(ah, PG_GETARG_DATUM(1)));
	}
	PG_RETURN_POINTER(h);
}

Datum
sift_approx_combine(PG_FUNCTION_ARGS)
{
	SiftHll    *a,
			   *b;

	if (PG_ARGISNULL(1))
	{
		if (PG_ARGISNULL(0))
			PG_RETURN_NULL();
		PG_RETURN_POINTER(PG_GETARG_POINTER(0));
	}
	b = (SiftHll *) PG_GETARG_POINTER(1);
	if (PG_ARGISNULL(0))
	{
		MemoryContext aggcxt = approx_cxt(fcinfo);

		a = MemoryContextAlloc(aggcxt, sizeof(SiftHll));
		sift_hll_init(a, aggcxt);
	}
	else
		a = (SiftHll *) PG_GETARG_POINTER(0);
	sift_hll_merge(a, b);
	PG_RETURN_POINTER(a);
}

Datum
sift_approx_serial(PG_FUNCTION_ARGS)
{
	SiftHll    *h = (SiftHll *) PG_GETARG_POINTER(0);
	StringInfoData out;

	initStringInfo(&out);
	(void) sift_hll_encode(h, &out);
	PG_RETURN_BYTEA_P(cstring_to_text_with_len(out.data, out.len));
}

Datum
sift_approx_deserial(PG_FUNCTION_ARGS)
{
	bytea	   *b = PG_GETARG_BYTEA_PP(0);
	MemoryContext aggcxt = approx_cxt(fcinfo);
	SiftHll    *h;

	h = MemoryContextAlloc(aggcxt, sizeof(SiftHll));
	sift_hll_init(h, aggcxt);
	if (VARSIZE_ANY_EXHDR(b) > 0)
	{
		if (!sift_hll_check((const uint8 *) VARDATA_ANY(b), VARSIZE_ANY_EXHDR(b)))
			/* check-errors: allow a state value given to the function, not the data of an index */
			SIFT_DAMAGE_OTHER_DATA(errmsg("malformed sift.approx_count_distinct state"));
		sift_hll_merge_blob(h, (const uint8 *) VARDATA_ANY(b));
	}
	PG_RETURN_POINTER(h);
}

Datum
sift_approx_final(PG_FUNCTION_ARGS)
{
	if (PG_ARGISNULL(0))
		PG_RETURN_INT64(0);
	PG_RETURN_INT64(sift_hll_estimate((SiftHll *) PG_GETARG_POINTER(0)));
}

static bool
approx_fn(Oid aggfnoid)
{
	HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(aggfnoid));
	FmgrInfo	fi;

	SIFT_INVARIANT(HeapTupleIsValid(tup), "cache lookup failed for aggregate %u", aggfnoid);
	fmgr_info(((Form_pg_aggregate) GETSTRUCT(tup))->aggtransfn, &fi);
	ReleaseSysCache(tup);
	return fi.fn_addr == sift_approx_trans;
}

bool
sift_agg_agg_sketch(const SiftAggSpec *spec, const SiftAggCall *a)
{
	const Aggref *ref;
	int			at = 0;

	if (a->kind != SAGG_GEN_PG || a->fclause != 0 || a->nxcols != 0 || a->arg.src != SAGG_SRC_ATTR || a->arg.jleaf > 0 || a->arg.derive > 0)
		return false;
	for (const SiftAggCall *b = spec->agg; b < a; b++)
		at += group_is_gen(b);
	ref = list_nth_node(Aggref, spec->genref, at);
	return list_length(ref->args) == 1 && ref->aggdistinct == NIL && ref->aggorder == NIL && IsA(linitial_node(TargetEntry, ref->args)->expr, Var) &&
		(!OidIsValid(ref->inputcollid) || get_collation_isdeterministic(ref->inputcollid)) && approx_fn(ref->aggfnoid);
}

void
sift_agg_sketch_acc(const uint8 *blob, MemoryContext cx, AggAcc *out)
{
	SiftHll    *h = MemoryContextAlloc(cx, sizeof(SiftHll));

	sift_hll_init(h, cx);
	sift_hll_merge_blob(h, blob);
	*out = (AggAcc) {.n = AGGGEN_INIT,.v0 = (uint64) PointerGetDatum(h)};
}

bool
sift_approx_vec_ok(const AggGenAgg *ga)
{
	if (ga->transfn.fn_addr != sift_approx_trans || ga->sorted || ga->nargs != 1 || !ga->arg[0].varies || ga->arg[0].expr != NULL)
		return false;
	return approx_hash_kind(ga->col[ga->arg[0].col].typid, ga->ref->inputcollid) != APPROX_HASH_GENERIC;
}

static inline SiftHll *
approx_ensure_acc(AggGenAgg *ga, AggAcc *acc)
{
	SiftHll    *h;

	if (acc->n & AGGGEN_INIT)
	{
		if (acc->n & AGGGEN_NULL)
		{
			MemoryContext cx = ga->cx->ecxt_per_tuple_memory;

			h = MemoryContextAlloc(cx, sizeof(SiftHll));
			sift_hll_init(h, cx);
			acc->v0 = (uint64) PointerGetDatum(h);
			acc->n = AGGGEN_INIT;
			return h;
		}
		return (SiftHll *) DatumGetPointer((Datum) acc->v0);
	}
	h = MemoryContextAlloc(ga->cx->ecxt_per_tuple_memory, sizeof(SiftHll));
	sift_hll_init(h, ga->cx->ecxt_per_tuple_memory);
	acc->v0 = (uint64) PointerGetDatum(h);
	acc->n = AGGGEN_INIT;
	return h;
}

static inline uint64
approx_hash_vec(const SiftVec *v, Oid typid, uint16 r)
{
	switch (v->type)
	{
		case SVEC_I32:
			return sift_hll_hash_i32(((const int32 *) v->data)[r]);
		case SVEC_I64:
			{
				const int64 x = ((const int64 *) v->data)[r];

				return (typid == INT2OID || typid == INT4OID || typid == DATEOID) ? sift_hll_hash_i32((int32) x) : sift_hll_hash_i64(x);
			}
		case SVEC_STRVIEW:
			{
				const SiftStrView *s = &((const SiftStrView *) v->data)[r];

				return sift_hll_hash_bytes(sift_strview_bytes(s), s->len);
			}
		case SVEC_DICT32:
			{
				const SiftGranuleDict *d = v->dict;
				const uint32 code = ((const uint32 *) v->data)[r];

				return sift_hll_hash_bytes(d->bytes + d->off[code], d->off[code + 1] - d->off[code]);
			}
		case SVEC_UUID:
			{
				uint8		b[UUID_LEN];

				sift_uuid16_bytes(&((const SiftUuid16 *) v->data)[r], b);
				return sift_hll_hash_bytes(b, UUID_LEN);
			}
		default:
			{
				const ApproxHash ah = {.kind = approx_hash_kind(typid, InvalidOid)};

				return approx_hash_datum(&ah, ((const Datum *) v->data)[r]);
			}
	}
}

void
sift_approx_fold_vec_row(AggGenAgg *ga, AggAcc *acc, const SiftVec *v, uint16 r)
{
	if (!is_valid(v, r))
		return;
	sift_hll_add(approx_ensure_acc(ga, acc), approx_hash_vec(v, ga->col[ga->arg[0].col].typid, r));
}

void
sift_approx_fold_vec_plain(AggGenAgg *ga, AggAcc *acc, const SiftVec *v, const uint64 *mk, uint16 n)
{
	const Oid	typid = ga->col[ga->arg[0].col].typid;
	SiftHll    *h = NULL;

	if (mk == NULL && v->all_valid)
	{
		if (n == 0)
			return;
		h = approx_ensure_acc(ga, acc);
		if (v->type == SVEC_I32)
		{
			const int32 *p = (const int32 *) v->data;

			for (uint16 r = 0; r < n; r++)
				sift_hll_add(h, sift_hll_hash_i32(p[r]));
			return;
		}
		if (v->type == SVEC_I64 && !(typid == INT2OID || typid == INT4OID || typid == DATEOID))
		{
			const int64 *p = (const int64 *) v->data;

			for (uint16 r = 0; r < n; r++)
				sift_hll_add(h, sift_hll_hash_i64(p[r]));
			return;
		}
		if (v->type == SVEC_DICT32)
		{
			const SiftGranuleDict *d = v->dict;
			const uint32 *codes = (const uint32 *) v->data;

			for (uint16 r = 0; r < n; r++)
			{
				const uint32 c = codes[r];

				sift_hll_add(h, sift_hll_hash_bytes(d->bytes + d->off[c], d->off[c + 1] - d->off[c]));
			}
			return;
		}
		for (uint16 r = 0; r < n; r++)
			sift_hll_add(h, approx_hash_vec(v, typid, r));
		return;
	}
	for (uint16 w = 0; w < (uint16) ((n + 63) / 64); w++)
	{
		uint64		bits = mk != NULL ? mk[w] : ~UINT64CONST(0);

		if (!v->all_valid)
			bits &= v->valid[w];
		if ((uint32) (w + 1) * 64 > n)
			bits &= (UINT64CONST(1) << (n & 63)) - 1;
		while (bits != 0)
		{
			const uint16 r = (uint16) (w * 64 + __builtin_ctzll(bits));

			bits &= bits - 1;
			if (h == NULL)
				h = approx_ensure_acc(ga, acc);
			sift_hll_add(h, approx_hash_vec(v, typid, r));
		}
	}
}
