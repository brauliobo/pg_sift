/*
 * host_pg/agg_exec_leaf_two.c - PG executor leaf ops for two-level hash & fold.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "catalog/pg_type_d.h"
#include "common/int.h"
#include "executor/executor.h"
#include "executor/tuptable.h"
#include "fmgr.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/typcache.h"

#include "agg/budget.h"
#include "agg/datum.h"
#include "agg/exec/int.h"
#include "agg/expr/num.h"
#include "agg/expr/pg.h"
#include "agg/filter/pg.h"
#include "agg/group/int.h"
#include "agg/spill.h"
#include "agg/two/fold.h"
#include "agg/two/hash.h"
#include "agg/two/int.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "host_pg/ffi_pg.h"

typedef struct SiftAggLeafArgs
{
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
} SiftAggLeafArgs;

typedef struct R3HashRow
{
	MinimalTuple tuple;
	uint64		hash;
	bool		matched;
	int64		next;
	Datum	   *key;
	bool	   *isnull;
} R3HashRow;

typedef struct R3TwoHashPg
{
	ExprState **cell_key;
	ExprState **spine_key;
	FmgrInfo   *eq;
	FmgrInfo   *spine_eq;
	FmgrInfo   *cell_hash;
	FmgrInfo   *spine_hash;
	ExprState  *match;
	ExprContext *econtext;
} R3TwoHashPg;

typedef struct R3TwoHash
{
	int			nkeys;
	R3TwoHashPg *pg_keys;
	Oid		   *coll;
	bool	   *null_safe;
	int16	   *key_len;
	bool	   *key_byval;
	Oid		   *spine_typid;
	int16	   *cell_len;
	bool	   *cell_byval;
	bool		left;
	bool		allow_spill;
	bool		unique_keys;
	bool		has_match;
	TupleTableSlot *slot;
	R3HashRow  *row;
	int64		nrows;
	Size		bytes;
	uint64		budget;
	MemoryContext cx;
	MemoryContext rows_cx;
	MemoryContext eval_cx;
	MemoryContext probe_cx;
	SiftSpillSet *spill;
	SiftSpillSet *cell_spill;
	uint32		nparts;
	uint8	   *buf;
	uint32		buf_cap;
	uint8	   *cell_buf;
	uint32		cell_cap;
	uint8	   *record;
	Size		record_cap;
	Datum	   *keys;
	bool	   *key_nulls;
	int64	   *bucket;
	uint64		mask;
	Datum	   *probe;
	bool	   *probe_null;
	uint64		probe_hash;
	int64		at;
} R3TwoHash;



extern SiftStatus sift_rs_two_hash_join_spilled(TwoHash *h, TupleTableSlot *cell_slot, TupleTableSlot *none_slot, SiftTwoPairFn emit, void *arg, SiftErrBuf *err);
extern uint64 sift_agg_leaf_query_two(uint32 op, const void *p0, const void *p1, int64 i0);
extern void sift_agg_leaf_op_two(uint32 op, SiftAggLeafArgs *a, MemoryContext saved_cx);

static uint64
th_keys_hash(const R3TwoHash *h, ExprState **keys, FmgrInfo *fns, Datum *out, bool *isnull)
{
	uint64		hash = 0;

	for (int k = 0; k < h->nkeys; k++)
	{
		out[k] = ExecEvalExpr(keys[k], h->pg_keys->econtext, &isnull[k]);
		hash = sift_fold64(hash, (uint64) (isnull[k] ? 0u : DatumGetUInt32(FunctionCall1Coll(&fns[k], h->coll[k], out[k]))));
	}
	return sift_fmix64(hash);
}

static bool
th_can_match(const R3TwoHash *h, const bool *isnull)
{
	for (int k = 0; k < h->nkeys; k++)
		if (isnull[k] && !h->null_safe[k])
			return false;
	return true;
}

static bool
th_spine_eq_raw(const R3TwoHash *h, const R3HashRow *r0, const R3HashRow *r1)
{
	if (r0->hash != r1->hash)
		return false;
	for (int k = 0; k < h->nkeys; k++)
	{
		if (r0->isnull[k] || r1->isnull[k])
		{
			if (!(h->null_safe[k] && r0->isnull[k] && r1->isnull[k]))
				return false;
			continue;
		}
		if (!OidIsValid(h->pg_keys->spine_eq[k].fn_oid))
			continue;
		if (!DatumGetBool(FunctionCall2Coll(&h->pg_keys->spine_eq[k], h->coll[k], r0->key[k], r1->key[k])))
			return false;
	}
	return true;
}


uint64
sift_agg_leaf_query_two(uint32 op, const void *p0, const void *p1, int64 i0)
{
	(void) i0;
	switch (op)
	{
		case 32:
			{
				R3TwoHash  *h = (R3TwoHash *) p0;

				MemoryContextReset(h->eval_cx);
				ResetExprContext(h->pg_keys->econtext);
				return 0;
			}
		case 33:
			{
				R3TwoHash  *h = (R3TwoHash *) p0;

				ExecDropSingleTupleTableSlot(h->slot);
				ResetExprContext(h->pg_keys->econtext);
				MemoryContextDelete(h->rows_cx);
				MemoryContextDelete(h->eval_cx);
				MemoryContextDelete(h->probe_cx);
				return 0;
			}
		case 34:
			return (uint64) (uintptr_t) ExecStoreMinimalTuple((MinimalTuple) p1, ((R3TwoHash *) p0)->slot, false);
		default:
			return 0;
	}
}

void
sift_agg_leaf_op_two(uint32 op, SiftAggLeafArgs *a, MemoryContext saved_cx)
{
	switch (op)
	{
			case 66: /* LOP_TH_INIT */
				{
					List	   *dim = (List *) a->p[0];
					List	   *cell_keys = lsecond(dim),
							   *spine_keys = lthird(dim),
							   *ops_list = lfourth(dim);
					List	   *ops = linitial(ops_list),
							   *colls = lsecond(ops_list),
							   *null_safe = lthird(ops_list);
					R3TwoHash  *h = (R3TwoHash *) a->p[4];
					R3TwoHashPg *pg;
					int			nk = list_length(cell_keys);

					MemoryContextSwitchTo((MemoryContext) a->p[3]);
					pg = palloc0(sizeof(R3TwoHashPg));
					h->left = (intVal(linitial(dim)) == TWO_DIM_SPINE_LEFT);
					h->budget = sift_hash_budget();
					h->rows_cx = sift_mem_allocset_create((MemoryContext) a->p[3], "sift spine rows");
					h->eval_cx = AllocSetContextCreate((MemoryContext) a->p[3], "sift spine keys", ALLOCSET_SMALL_SIZES);
					h->probe_cx = AllocSetContextCreate((MemoryContext) a->p[3], "sift spine probe", ALLOCSET_SMALL_SIZES);
					h->nkeys = nk;
					h->pg_keys = pg;
					pg->econtext = (ExprContext *) a->p[2];
					pg->cell_key = palloc(nk * sizeof(ExprState *));
					pg->spine_key = palloc(nk * sizeof(ExprState *));
					pg->eq = palloc0(nk * sizeof(FmgrInfo));
					pg->spine_eq = palloc0(nk * sizeof(FmgrInfo));
					pg->cell_hash = palloc(nk * sizeof(FmgrInfo));
					pg->spine_hash = palloc(nk * sizeof(FmgrInfo));
					h->coll = palloc(nk * sizeof(Oid));
					h->null_safe = palloc(nk * sizeof(bool));
					h->key_len = palloc(nk * sizeof(int16));
					h->key_byval = palloc(nk * sizeof(bool));
					h->spine_typid = palloc(nk * sizeof(Oid));
					h->cell_len = palloc(nk * sizeof(int16));
					h->cell_byval = palloc(nk * sizeof(bool));
					h->probe = palloc(nk * sizeof(Datum));
					h->probe_null = palloc(nk * sizeof(bool));
					h->keys = palloc0(nk * sizeof(Datum));
					h->key_nulls = palloc(nk * sizeof(bool));
					for (int k = 0; k < nk; k++)
					{
						const Oid	op = list_nth_oid(ops, k);
						Oid			lhs,
									rhs,
									rhs_eq = InvalidOid;

						pg->cell_key[k] = ExecInitExpr(list_nth(cell_keys, k), NULL);
						pg->spine_key[k] = ExecInitExpr(list_nth(spine_keys, k), NULL);
						h->spine_typid[k] = exprType(list_nth(spine_keys, k));
						get_typlenbyval(h->spine_typid[k], &h->key_len[k], &h->key_byval[k]);
						get_typlenbyval(exprType(list_nth(cell_keys, k)), &h->cell_len[k], &h->cell_byval[k]);
						fmgr_info(get_opcode(op), &pg->eq[k]);
						if (get_compatible_hash_operators(op, NULL, &rhs_eq))
							fmgr_info(get_opcode(rhs_eq), &pg->spine_eq[k]);
						SIFT_INVARIANT(get_op_hash_functions(op, &lhs, &rhs), "an equality of the spine of a two-level aggregate has no hash function");
						fmgr_info(lhs, &pg->cell_hash[k]);
						fmgr_info(rhs, &pg->spine_hash[k]);
						h->coll[k] = list_nth_oid(colls, k);
						h->null_safe[k] = (list_nth_int(null_safe, k) != 0);
					}
					pg->match = ExecInitQual(lfourth(ops_list), NULL);
					h->has_match = (pg->match != NULL);
					h->slot = MakeSingleTupleTableSlot(ExecGetResultType((PlanState *) a->p[1]), &TTSOpsMinimalTuple);
				}
				break;
			case 67: /* LOP_TH_EVAL_SPINE */
				{
					R3TwoHash  *h = (R3TwoHash *) a->p[0];
					TupleTableSlot *s = (TupleTableSlot *) a->p[1];

					MemoryContextSwitchTo(h->eval_cx);
					h->pg_keys->econtext->ecxt_outertuple = s;
					a->u[0] = th_keys_hash(h, h->pg_keys->spine_key, h->pg_keys->spine_hash, h->keys, h->key_nulls);
					if (!h->left && !th_can_match(h, h->key_nulls))
						a->u[3] = 0;
					else
					{
						MinimalTuple mt = ExecCopySlotMinimalTuple(s);
						Size		b = sizeof(R3HashRow) + mt->t_len + h->nkeys * (sizeof(Datum) + sizeof(bool)) + 4 * sizeof(int64);

						for (int k = 0; k < h->nkeys; k++)
							if (!h->key_nulls[k] && !h->key_byval[k])
								b = add_size(b, datumGetSize(h->keys[k], false, h->key_len[k]));
						a->p[2] = mt;
						a->u[1] = mt->t_len;
						a->u[2] = (uint64) b;
						a->u[3] = 1;
					}
				}
				break;
			case 68: /* LOP_TH_SAVE_ROW */
				{
					R3TwoHash  *h = (R3TwoHash *) a->p[0];
					R3HashRow  *dst = (R3HashRow *) a->p[2];

					MemoryContextSwitchTo(h->rows_cx);
					dst->tuple = palloc((Size) a->u[0]);
					memcpy(dst->tuple, a->p[1], (Size) a->u[0]);
					dst->key = palloc(h->nkeys * sizeof(Datum));
					dst->isnull = palloc(h->nkeys * sizeof(bool));
					memcpy(dst->isnull, h->key_nulls, h->nkeys * sizeof(bool));
					for (int k = 0; k < h->nkeys; k++)
						dst->key[k] = h->key_nulls[k] ? (Datum) 0 : datumCopy(h->keys[k], h->key_byval[k], h->key_len[k]);
				}
				break;
			case 69: /* LOP_TH_EQ */
				if (a->u[0] == 0)
					a->u[1] = (uint64) th_spine_eq_raw((const R3TwoHash *) a->p[0], (const R3HashRow *) a->p[1], (const R3HashRow *) a->p[2]);
				else if (a->u[0] == 1)
				{
					const R3TwoHash *h = (const R3TwoHash *) a->p[0];
					const R3HashRow *r = (const R3HashRow *) a->p[1];
					bool		eq = (r->hash == h->probe_hash);

					for (int k = 0; eq && k < h->nkeys; k++)
					{
						if (h->probe_null[k] || r->isnull[k])
							eq = (h->null_safe[k] && h->probe_null[k] && r->isnull[k]);
						else
							eq = DatumGetBool(FunctionCall2Coll(&h->pg_keys->eq[k], h->coll[k], h->probe[k], r->key[k]));
					}
					a->u[1] = (uint64) eq;
				}
				else
				{
					R3TwoHash  *h = (R3TwoHash *) a->p[0];

					h->pg_keys->econtext->ecxt_outertuple = ExecStoreMinimalTuple((MinimalTuple) a->p[1], h->slot, false);
					a->u[1] = (uint64) ExecQual(h->pg_keys->match, h->pg_keys->econtext);
					ResetExprContext(h->pg_keys->econtext);
				}
				break;
			case 70: /* LOP_TH_PROBE_EVAL */
				{
					R3TwoHash  *h = (R3TwoHash *) a->p[0];

					MemoryContextReset(h->probe_cx);
					MemoryContextSwitchTo(h->probe_cx);
					h->pg_keys->econtext->ecxt_scantuple = (TupleTableSlot *) a->p[1];
					h->probe_hash = th_keys_hash(h, h->pg_keys->cell_key, h->pg_keys->cell_hash, h->probe, h->probe_null);
					for (int k = 0; k < h->nkeys; k++)
						if (!h->probe_null[k] && !h->cell_byval[k])
							h->probe[k] = datumCopy(h->probe[k], false, h->cell_len[k]);
					a->u[0] = (uint64) th_can_match(h, h->probe_null);
					ResetExprContext(h->pg_keys->econtext);
				}
				break;
			case 71: /* LOP_TH_SPILL_ROW */
				{
					R3TwoHash  *h = (R3TwoHash *) a->p[0];
					const R3HashRow *r = (const R3HashRow *) a->p[1];
					const uint32 part = sift_spill_level_part(r->hash, 0, h->nparts);
					Size		sz = r->tuple->t_len;
					char	   *at;

					for (int k = 0; k < h->nkeys; k++)
						sz = add_size(sz, datumEstimateSpace(r->key[k], r->isnull[k], h->key_byval[k], h->key_len[k]));
					if (sz > h->record_cap)
					{
						h->record = h->record ? repalloc_huge(h->record, sz) : MemoryContextAllocHuge(h->cx, sz);
						h->record_cap = sz;
					}
					memcpy(h->record, r->tuple, r->tuple->t_len);
					at = (char *) h->record + r->tuple->t_len;
					for (int k = 0; k < h->nkeys; k++)
						datumSerialize(r->key[k], r->isnull[k], h->key_byval[k], h->key_len[k], &at);
					sift_spill_put(h->spill, part, r->hash, h->record, sz);
				}
				break;
			case 72: /* LOP_TH_PUT_CELL */
				{
					R3TwoHash  *h = (R3TwoHash *) a->p[0];
					TupleTableSlot *cell = (TupleTableSlot *) a->p[1];

					MemoryContextReset(h->probe_cx);
					MemoryContextSwitchTo(h->probe_cx);
					h->pg_keys->econtext->ecxt_scantuple = cell;
					h->probe_hash = th_keys_hash(h, h->pg_keys->cell_key, h->pg_keys->cell_hash, h->probe, h->probe_null);
					if (th_can_match(h, h->probe_null))
					{
						bool		sf = false;
						MinimalTuple mtup = ExecFetchSlotMinimalTuple(cell, &sf);

						MemoryContextSwitchTo(h->cx);
						if (h->cell_spill == NULL)
							h->cell_spill = sift_spill_create(h->cx, h->nparts);
						sift_spill_put(h->cell_spill, sift_spill_level_part(h->probe_hash, 0, h->nparts), h->probe_hash, mtup, mtup->t_len);
						if (sf)
							pfree(mtup);
					}
					ResetExprContext(h->pg_keys->econtext);
				}
				break;
			case 73: /* LOP_TH_RESTORE_ROW */
				{
					R3TwoHash  *h = (R3TwoHash *) a->p[0];
					R3HashRow  *dst = (R3HashRow *) a->p[1];
					MinimalTuple mtup = (MinimalTuple) h->buf;
					char	   *at = (char *) h->buf + mtup->t_len;

					MemoryContextSwitchTo(h->rows_cx);
					dst->hash = a->u[0];
					dst->matched = false;
					dst->next = -1;
					dst->tuple = palloc(mtup->t_len);
					memcpy(dst->tuple, mtup, mtup->t_len);
					dst->key = palloc(h->nkeys * sizeof(Datum));
					dst->isnull = palloc(h->nkeys * sizeof(bool));
					for (int k = 0; k < h->nkeys; k++)
						dst->key[k] = datumRestore(&at, &dst->isnull[k]);
				}
				break;
			case 74: /* LOP_TH_CALL_EMIT */
				((SiftTwoPairFn) a->p[0])(a->p[1], (TupleTableSlot *) a->p[2], (TupleTableSlot *) a->p[3]);
				break;
			case 75: /* LOP_TH_SPILL_OP */
				if (a->u[0] == 0)
					a->p[1] = sift_spill_create((MemoryContext) a->p[0], (uint32) a->u[1]);
				else if (a->u[0] == 1)
					sift_spill_rewind((SiftSpillSet *) a->p[0], (uint32) a->u[1]);
				else if (a->u[0] == 2)
				{
					uint64		h = 0;
					uint32		len = 0;

					a->u[4] = (uint64) sift_spill_get_in((SiftSpillSet *) a->p[0], (uint32) a->u[1], &h, (uint8 **) a->p[1], (uint32 *) a->p[2], &len);
					a->u[2] = h;
					a->u[3] = len;
				}
				else
					sift_spill_put((SiftSpillSet *) a->p[0], (uint32) a->u[1], a->u[2], a->p[1], (uint32) a->u[3]);
				break;
			case 76: /* LOP_TF_PUT_STRVIEW */
				sift_agg_result_put(TEXTOID, a->p[0], (uint16) a->u[0], datumCopy((Datum) a->u[1], false, -1));
				break;
			case 77: /* LOP_TF_FLUSH */
				{
					SiftBatchSel *bs = (SiftBatchSel *) a->p[1];
					const uint16 n = (uint16) a->u[0];

					memset(bs->mask, 0, sizeof(bs->mask));
					for (uint16 w = 0; w < n / 64; w++)
						bs->mask[w] = ~UINT64CONST(0);
					if (n % 64 != 0)
						bs->mask[n / 64] = (UINT64CONST(1) << (n % 64)) - 1;
					bs->n_raw = bs->n_active = n;
					bs->all_active = true;
					bs->has_sel = false;
					sift_agg_group_update((SiftAggGroup *) a->p[0], bs, (SiftVec *const *) a->p[2], (SiftVec *const *) a->p[3]);
					MemoryContextReset((MemoryContext) a->p[4]);
					ResetExprContext((ExprContext *) a->p[5]);
				}
				break;
			case 78: /* LOP_TF_EVAL_EXPR */
				{
					ExprContext *ec = (ExprContext *) a->p[0];
					bool		isnull = false;

					if (a->p[1] != NULL)
						ec->ecxt_scantuple = (TupleTableSlot *) a->p[1];
					if (a->p[2] != NULL || a->p[1] != NULL)
						ec->ecxt_outertuple = (TupleTableSlot *) a->p[2];
					a->u[1] = (uint64) ExecEvalExpr((ExprState *) a->p[3], ec, &isnull);
					a->u[2] = (uint64) isnull;
					if (a->u[0] != 0)
						ResetExprContext(ec);
				}
				break;
			case 79: /* LOP_TF_SLOT_GETATTR */
				{
					bool		isnull = false;

					a->u[0] = (uint64) slot_getattr((TupleTableSlot *) a->p[0], (int) a->i[0], &isnull);
					a->u[1] = (uint64) isnull;
				}
				break;
			case 80: /* LOP_TF_ALLOC_OUTER_SPEC */
				{
					const SiftAggSpec *spec = (const SiftAggSpec *) a->p[0];
					SiftAggSpec *os = MemoryContextAlloc((MemoryContext) a->p[1], sizeof(SiftAggSpec));
					SiftAggCall *oa = MemoryContextAlloc((MemoryContext) a->p[1], Max(spec->naggs, 1) * sizeof(SiftAggCall));

					*os = *spec;
					memcpy(oa, spec->agg, Max(os->naggs, 1) * sizeof(SiftAggCall));
					a->p[2] = os;
					a->p[3] = oa;
				}
				break;
			case 81: /* LOP_TF_RUN_RAW */
				{
					SiftAggState *ist = (SiftAggState *) a->p[0];
					SiftAggScanSrc *src = (SiftAggScanSrc *) a->p[1];
					MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two raw pass");

					MemoryContextSwitchTo(cx);
					if (ist->star != NULL)
						sift_agg_star_open_raw(ist->star);
					do
					{
						src->ops->jsonb->unnest_run(src->spec, (SiftAggGroup *) a->p[2], src->heap, src->index,
													 (ScanKey) a->p[3], (int) a->i[0], (Snapshot) a->p[4], src->router, &ist->stats, ist->star);
						MemoryContextReset(cx);
					} while (ist->star != NULL && sift_agg_star_next_raw(ist->star));
					MemoryContextSwitchTo(saved_cx);
					MemoryContextDelete(cx);
				}
				break;
		default:
			SIFT_INVARIANT(false, "unknown agg leaf op %u", op);
			break;
	}
}

bool
sift_two_hash_unique_for_exprs(TwoHash *h_in, List *exprs, const Oid *colls)
{
	R3TwoHash  *h = (R3TwoHash *) h_in;
	const int	n = list_length(exprs);
	int			nv = 0;
	MemoryContext tmp_cx, old;
	ExprState **es;
	FmgrInfo   *eq, *hfn;
	Oid		   *coll;
	int16	   *len;
	bool	   *byval;
	bool		unique = true;

	if (h->spill != NULL)
		return false;
	if (h->unique_keys)
		return true;
	if (n <= 0)
		return false;
	tmp_cx = AllocSetContextCreate(h->cx, "sift spine unique", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(h->eval_cx);
	es = palloc_array(ExprState *, n);
	eq = palloc_array(FmgrInfo, n);
	hfn = palloc_array(FmgrInfo, n);
	coll = palloc_array(Oid, n);
	len = palloc_array(int16, n);
	byval = palloc_array(bool, n);
	for (int k = 0; k < n; k++)
	{
		Expr	   *e = (Expr *) list_nth(exprs, k);
		const Oid	typid = exprType((Node *) e);
		TypeCacheEntry *tc = lookup_type_cache(typid, TYPECACHE_EQ_OPR_FINFO | TYPECACHE_HASH_PROC_FINFO);

		if (!OidIsValid(tc->eq_opr_finfo.fn_oid) || !OidIsValid(tc->hash_proc_finfo.fn_oid))
			continue;
		es[nv] = ExecInitExpr(e, NULL);
		eq[nv] = tc->eq_opr_finfo;
		hfn[nv] = tc->hash_proc_finfo;
		coll[nv] = colls[k];
		get_typlenbyval(typid, &len[nv], &byval[nv]);
		nv++;
	}
	if (nv == 0)
		unique = false;
	for (uint64 b = 0; unique && b <= h->mask; b++)
	{
		int64		m = 0, bi = 0;

		if (h->bucket[b] < 0 || h->row[h->bucket[b]].next < 0)
			continue;
		for (int64 i = h->bucket[b]; i >= 0; i = h->row[i].next)
			m++;
		if (m == 2 && !th_spine_eq_raw(h, &h->row[h->bucket[b]], &h->row[h->row[h->bucket[b]].next]))
			continue;
		MemoryContextSwitchTo(tmp_cx);
		{
			const uint64 hnb = pg_nextpower2_64((uint64) m * 2), hmask = hnb - 1;
			int64	   *ht = palloc_array(int64, hnb), *next = palloc_array(int64, m), *brows = palloc_array(int64, m); /* check-memory: allow bounded by unit, granule, plan, or directory size */
			uint64	   *chash = palloc_array(uint64, m);
			Datum	   *vals = palloc_array(Datum, (Size) m * nv);
			bool	   *nulls = palloc_array(bool, (Size) m * nv);

			for (int64 i = h->bucket[b]; i >= 0; i = h->row[i].next)
				brows[bi++] = i;
			memset(ht, -1, (Size) hnb * sizeof(*ht));
			for (int64 p = 0; unique && p < m; p++)
			{
				const R3HashRow *r = &h->row[brows[p]];
				Datum	   *vp = &vals[(Size) p * nv];
				bool	   *np = &nulls[(Size) p * nv];
				uint64		eh = 0;

				h->pg_keys->econtext->ecxt_outertuple = ExecStoreMinimalTuple(r->tuple, h->slot, false);
				for (int k = 0; k < nv; k++)
				{
					Datum d = ExecEvalExpr(es[k], h->pg_keys->econtext, &np[k]);

					vp[k] = np[k] ? (Datum) 0 : (byval[k] ? d : datumCopy(d, false, len[k]));
					eh = sift_fold64(eh, (uint64) (np[k] ? 0u : DatumGetUInt32(FunctionCall1Coll(&hfn[k], coll[k], vp[k]))));
				}
				ResetExprContext(h->pg_keys->econtext);
				chash[p] = sift_fmix64(sift_fold64(r->hash, eh));
				for (int64 q = ht[chash[p] & hmask]; q >= 0; q = next[q])
				{
					bool same = chash[q] == chash[p] && th_spine_eq_raw(h, r, &h->row[brows[q]]);

					for (int k = 0; same && k < nv; k++)
					{
						if (np[k] || nulls[(Size) q * nv + k])
							same = np[k] == nulls[(Size) q * nv + k];
						else
							same = DatumGetBool(FunctionCall2Coll(&eq[k], coll[k], vp[k], vals[(Size) q * nv + k]));
					}
					if (same) {
						unique = false;
						break;
					}
				}
				next[p] = ht[chash[p] & hmask];
				ht[chash[p] & hmask] = p;
			}
		}
		MemoryContextReset(tmp_cx);
		MemoryContextSwitchTo(h->eval_cx);
	}
	ExecClearTuple(h->slot);
	MemoryContextSwitchTo(old);
	MemoryContextReset(h->eval_cx);
	MemoryContextDelete(tmp_cx);
	return unique;
}


void
sift_two_hash_join_spilled(TwoHash *h, TupleDesc cell_desc, SiftTwoPairFn emit, void *arg)
{
	TupleTableSlot *cell_slot = cell_desc != NULL ? MakeSingleTupleTableSlot(cell_desc, &TTSOpsMinimalTuple) : NULL;
	TupleTableSlot *none_slot = ((R3TwoHash *) h)->left && cell_desc != NULL ? ExecStoreAllNullTuple(MakeSingleTupleTableSlot(cell_desc, &TTSOpsVirtual)) : NULL;

	PG_TRY();
	{
		SIFT_RS_CALL(NULL, sift_rs_two_hash_join_spilled(h, cell_slot, none_slot, emit, arg, &_sift_eb));
	}
	PG_FINALLY();
	{
		if (none_slot != NULL)
			ExecDropSingleTupleTableSlot(none_slot);
		if (cell_slot != NULL)
			ExecDropSingleTupleTableSlot(cell_slot);
	}
	PG_END_TRY();
}


void
group_filter_init(SiftAggGroup *g)
{
	const SiftAggSpec *spec = g->spec;

	g->nfilters = spec->nfilters;
	if (g->nfilters == 0)
		return;
	g->fmasks = sift_fmasks_create(g->cx, g->nfilters);
	g->clause = MemoryContextAlloc(g->cx, sizeof(SiftClause) * g->nfilters);
	for (int f = 0; f < g->nfilters; f++)
		if (!sift_agg_clause_bind(g->cx, list_nth(spec->filter, f), spec, &g->clause[f]))
			SIFT_INVARIANT(false, "the FILTER clause %d of the aggregate scan of relation %u is not compiled", f, spec->relid);
	group_derive_init(g);
}

void
sift_agg_derived_eval(SiftAggDerived *dv, const SiftBatchSel *bs)
{
	if (dv->d->kind == SVD_PG_EXPR)
		sift_agg_pgexpr_derive(dv->pg, dv->pgin, bs, &dv->out);
	else if (dv->d->kind == SVD_NUM_EXPR)
		sift_vn_derive(dv->d, dv->cond, dv->prefix ? &dv->prefix->out.vec : NULL,
					   dv->prefix ? dv->prefix->d->ncond : 0, bs, &dv->out);
	else
		sift_vx_derive(dv->d, dv->src, dv->cond, bs, &dv->out);
}

void
sift_agg_derive_batch(SiftAggGroup *g, SiftAggDerived *derived, int nderive, const SiftBatchSel *bs, SiftVec *const *argvec)
{
	MemoryContext old;
	bool		later = false;

	group_filter_invalidate(g);
	for (int k = 0; k < nderive; k++)
		if (g != NULL && g->dclause[k] != 0)
			later = true;
		else
			sift_agg_derived_eval(&derived[k], bs);
	if (!later)
		return;
	old = MemoryContextSwitchTo(g->cx);
	group_filter_eval(g, bs, argvec);
	group_filter_cache(g, bs);
	MemoryContextSwitchTo(old);
	for (int k = 0; k < nderive; k++)
		if (g->dclause[k] != 0)
		{
			SiftBatchSel rows;

			sift_fmasks_union_rows(g->fmasks, g->dclause[k], bs, &rows);
			sift_agg_derived_eval(&derived[k], &rows);
		}
}

