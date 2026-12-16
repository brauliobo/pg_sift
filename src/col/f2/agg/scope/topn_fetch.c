/*
 * col/f2/agg/scope/topn_fetch.c - the columns of the newest rows of a ring that no leaf of the index holds (SELECT f.* of a Top-N of a scope key): each row fetched from the heap by the unique
 * btree key a leaf holds, under the snapshot of the statement, at most one fetch a row. The fetched row is the one the ring names when its order values are the ring's; any other answer
 * hands the statement to the join.
 */
/* check-memory: allow-allocs Top-K rows bounded by SCOPE_TOPK_MAX (<= 1000) */
#include "postgres.h"

#include "access/genam.h"
#include "access/nbtree.h"
#include "access/relation.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/pg_type.h"
#include "executor/executor.h"
#include "executor/tuptable.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "agg/agg.h"
#include "col/api/rel.h"
#include "col/f2/agg/scope/topn_ext.h"
#include "col/f2/store/store.h"
#include "core/compat.h"
#include "core/float4.h"

Datum
sift_f2_scope_cell_datum(const SiftColDef *d, Oid typid, const SiftF2ScopeCell *c)
{
	switch (sift_agg_class(typid))
	{
		case SAGG_C_I32:
			return Int32GetDatum((int32) c->i);
		case SAGG_C_I64:
			return typid == NUMERICOID ? sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) c->i,.hi = c->i < 0 ? -1 : 0}, d->scale) : Int64GetDatum(c->i);
		case SAGG_C_F64:
			return typid == FLOAT4OID ? sift_f4_datum(c->f) : Float8GetDatum(c->f);
		case SAGG_C_BOOL:
			return BoolGetDatum(c->i != 0);
		default:
			return PointerGetDatum(cstring_to_text_with_len(c->s, c->len));
	}
}

/* The heap attribute of the row is the value of the cell of leaf at */
static bool
same_value(const SiftScopeFetch *f, TupleTableSlot *slot, int col, const SiftF2ScopeCell *c, int at)
{
	const SiftColSchema *sch = f->sp->is_table ? sift_f2_store_open(f->rel)->schema : sift_col_rel(f->rel)->schema;
	const AttrNumber att = f->sp->is_table ? (AttrNumber) col : f->rel->rd_index->indkey.values[col - 1];
	const Form_pg_attribute a = TupleDescAttr(slot->tts_tupleDescriptor, att - 1);
	bool		isnull;
	const Datum v = slot_getattr(slot, att, &isnull);

	return !isnull && !c->isnull &&
		datum_image_eq(v, sift_f2_scope_cell_datum(&sch->cols[f->leaves[at]], a->atttypid, c), a->attbyval, a->attlen);
}

static void
fill_row(const SiftScopeFetch *f, TupleTableSlot *slot, Datum *vals, bool *nulls)
{
	slot_getallattrs(slot);
	for (int j = 0; j < f->out->nkeys; j++)
		if (f->out->key[j].attno == SCOPE_COL_HEAP)
		{
			const AttrNumber att = castNode(Var, list_nth_node(TargetEntry, f->tlist, j)->expr)->varattno;
			const Form_pg_attribute a = TupleDescAttr(slot->tts_tupleDescriptor, att - 1);

			nulls[j] = slot->tts_isnull[att - 1];
			vals[j] = nulls[j] ? (Datum) 0 : datumCopy(slot->tts_values[att - 1], a->attbyval, a->attlen);
		}
}

bool
sift_f2_scope_topk_fetch(SiftScopeFetch *f, const SiftF2ScopeCell *cells, int start, int out_start, int n,
						 Datum **vals, bool **nulls, uint64 *fetches, const char **why)
{
	const SiftColSchema *sch = f->sp->is_table ? sift_f2_store_open(f->rel)->schema : sift_col_rel(f->rel)->schema;
	const int	key_at = f->nleaves - (f->sp->tie_col > 0 ? 3 : 2);
	Relation	heap;
	Relation	uix;
	Oid			ktype;
	Oid			eq;
	TupleTableSlot *slot;
	IndexScanDesc scan;
	bool		ok;

	for (int d = 0; d < f->sp->ntopk_dims; d++)
		if (OidIsValid(f->sp->topk_dims[d].pk_index) && f->sp->topk_dims[d].fk_col == 0)
		{
			f->dims[d].vals = palloc(Max(n, 1) * sizeof(Datum));
			f->dims[d].nulls = palloc0(Max(n, 1) * sizeof(bool));
		}
	if (start >= n)
		return true;
	heap = f->sp->is_table ? f->rel : table_open(f->rel->rd_index->indrelid, AccessShareLock);
	uix = index_open(f->sp->fetch_index, AccessShareLock);
	ktype = uix->rd_opcintype[0];
	eq = get_opcode(get_opfamily_member(uix->rd_opfamily[0], ktype, ktype, BTEqualStrategyNumber));
	slot = table_slot_create(heap, NULL);
	scan = sift_index_beginscan(heap, uix, f->snap, 1);
	ok = OidIsValid(eq);
	for (int k = start; k < n && ok; k++)
	{
		const SiftF2ScopeCell *c = &cells[k * f->nleaves + key_at];
		ScanKeyData key;

		ok = !c->isnull;
		if (!ok)
			break;
		ScanKeyInit(&key, 1, BTEqualStrategyNumber, eq, sift_f2_scope_cell_datum(&sch->cols[f->leaves[key_at]], ktype, c));
		index_rescan(scan, &key, 1, NULL, 0);
		ok = index_getnext_slot(scan, ForwardScanDirection, slot) && same_value(f, slot, f->sp->fetch_col, c, key_at) &&
			same_value(f, slot, f->sp->ring_col, c + 1, key_at + 1) && (f->sp->tie_col == 0 || same_value(f, slot, f->sp->tie_col, c + 2, key_at + 2));
		(*fetches)++;
		if (ok)
		{
			if (k >= out_start)
				fill_row(f, slot, vals[k], nulls[k]);
			else
				slot_getallattrs(slot);
			for (int d = 0; d < f->sp->ntopk_dims; d++)
				if (f->dims[d].vals != NULL && (k >= out_start || !f->sp->topk_dims[d].left))
				{
					const AttrNumber att = f->sp->topk_dims[d].fk_att;
					const Form_pg_attribute a = TupleDescAttr(slot->tts_tupleDescriptor, att - 1);

					f->dims[d].nulls[k] = slot->tts_isnull[att - 1];
					f->dims[d].vals[k] = f->dims[d].nulls[k] ? (Datum) 0 : datumCopy(slot->tts_values[att - 1], a->attbyval, a->attlen);
				}
		}
	}
	index_endscan(scan);
	ExecDropSingleTupleTableSlot(slot);
	index_close(uix, NoLock);
	if (!f->sp->is_table)
		table_close(heap, NoLock);
	if (!ok)
		*why = "a row of the ring is not the row its unique key fetches";
	return ok;
}

static bool
convert_int_fk(Oid from_type, Datum d, Oid to_type, Datum *out)
{
	int64		v;

	switch (from_type)
	{
		case INT2OID:
			v = DatumGetInt16(d);
			break;
		case INT4OID:
			v = DatumGetInt32(d);
			break;
		case INT8OID:
			v = DatumGetInt64(d);
			break;
		default:
			return false;
	}
	switch (to_type)
	{
		case INT2OID:
			if (v < PG_INT16_MIN || v > PG_INT16_MAX)
				return false;
			*out = Int16GetDatum((int16) v);
			return true;
		case INT4OID:
			if (v < PG_INT32_MIN || v > PG_INT32_MAX)
				return false;
			*out = Int32GetDatum((int32) v);
			return true;
		case INT8OID:
			*out = Int64GetDatum(v);
			return true;
		default:
			return false;
	}
}

bool
sift_f2_scope_topk_enrich(CustomScanState *css, const ScopeSpec *sp, Relation rel, const SiftF2ScopeCell *cells,
						  const int *leaves, int nleaves, int out_start, int n, const SiftScopeFetch *f,
						  Datum **vals, bool **nulls, const char **why)
{
	const SiftColSchema *sch = sp->is_table ? sift_f2_store_open(rel)->schema : sift_col_rel(rel)->schema;
	ExprContext *ec = css->ss.ps.ps_ExprContext;
	TupleTableSlot *saved = ec->ecxt_scantuple;
	bool		ok = true;

	for (int d = 0; d < sp->ntopk_dims && ok; d++)
	{
		Oid			uix_oid = sp->topk_dims[d].pk_index;
		const int	r0 = sp->topk_dims[d].left ? out_start : 0;
		Relation	uix,
					dim_heap;
		Oid			ktype,
					eq;
		TupleTableSlot *dim_slot,
				   *null_slot;
		IndexScanDesc scan;
		List	   *qual_states;
		int			col_idx[SIFT_AGG_MAX_KEYS];
		ExprState  *out_states[SIFT_AGG_MAX_KEYS];
		int16		out_len[SIFT_AGG_MAX_KEYS];
		bool		out_byval[SIFT_AGG_MAX_KEYS];
		int			nout = 0;

		if (!OidIsValid(uix_oid) || r0 >= n)
			continue;
		uix = index_open(uix_oid, AccessShareLock);
		dim_heap = table_open(uix->rd_index->indrelid, AccessShareLock);
		ktype = uix->rd_opcintype[0];
		eq = get_opcode(get_opfamily_member(uix->rd_opfamily[0], ktype, ktype, BTEqualStrategyNumber));
		if (!OidIsValid(eq))
		{
			index_close(uix, NoLock);
			table_close(dim_heap, NoLock);
			*why = "the dimension unique key has no equality operator";
			return false;
		}
		dim_slot = table_slot_create(dim_heap, NULL);
		null_slot = table_slot_create(dim_heap, NULL);
		ExecStoreAllNullTuple(null_slot);
		/* These expressions read dimension slots, whose layout is independent of the custom scan's output slot. */
		qual_states = ExecInitExprList(sp->topk_dims[d].quals, NULL);
		for (int j = 0; j < f->out->nkeys; j++)
		{
			const int	eidx = scope_col_idx(f->out->key[j].attno, SCOPE_COL_TOPK_DIM);
			const List *pair;

			if (eidx < 0)
				continue;
			pair = list_nth(sp->topk_dim_exprs, eidx);
			if (intVal(linitial(pair)) != d)
				continue;
			col_idx[nout] = j;
			out_states[nout] = ExecInitExpr((Expr *) lsecond(pair), NULL);
			get_typlenbyval(f->out->key[j].typid, &out_len[nout], &out_byval[nout]);
			nout++;
		}
		scan = sift_index_beginscan(dim_heap, uix, f->snap, 1);
		for (int r = r0; r < n && ok; r++)
		{
			Datum		fk_d = (Datum) 0;
			bool		fk_null = true;
			Datum		kdatum = (Datum) 0;
			bool		matched = false;

			if (sp->topk_dims[d].fk_col > 0)
			{
				const SiftF2ScopeCell *c = &cells[r * nleaves + f->dims[d].leaf_pos];

				if (c->isnull && c->tag != 0)
				{
					*why = "a column of a row holds a value its leaf keeps aside";
					ok = false;
					break;
				}
				fk_null = c->isnull;
				if (!fk_null)
					fk_d = sift_f2_scope_cell_datum(&sch->cols[leaves[f->dims[d].leaf_pos]], sp->topk_dims[d].fk_type, c);
			}
			else if (f->dims[d].vals != NULL)
			{
				fk_null = f->dims[d].nulls[r];
				fk_d = f->dims[d].vals[r];
			}
			if (!fk_null && convert_int_fk(sp->topk_dims[d].fk_type, fk_d, ktype, &kdatum))
			{
				ScanKeyData skey;

				ScanKeyInit(&skey, 1, BTEqualStrategyNumber, eq, kdatum);
				index_rescan(scan, &skey, 1, NULL, 0);
				if (index_getnext_slot(scan, ForwardScanDirection, dim_slot))
				{
					bool		pass = true;

					slot_getallattrs(dim_slot);
					ec->ecxt_scantuple = dim_slot;
					foreach_ptr(ExprState, qs, qual_states)
					{
						bool		qn = false;
						Datum		qd = ExecEvalExprSwitchContext(qs, ec, &qn);

						if (qn || !DatumGetBool(qd))
						{
							pass = false;
							break;
						}
					}
					matched = pass;
				}
			}
			if (!matched && !sp->topk_dims[d].left)
			{
				*why = "a row of the ring has no matching dimension row";
				ok = false;
				break;
			}
			if (r < out_start)
				continue;
			ec->ecxt_scantuple = matched ? dim_slot : null_slot;
			for (int i = 0; i < nout; i++)
			{
				bool		on = false;
				Datum		od = ExecEvalExprSwitchContext(out_states[i], ec, &on);
				const int	j = col_idx[i];

				nulls[r][j] = on;
				vals[r][j] = on ? (Datum) 0 : datumCopy(od, out_byval[i], out_len[i]);
			}
		}
		ec->ecxt_scantuple = saved;
		index_endscan(scan);
		ExecDropSingleTupleTableSlot(dim_slot);
		ExecDropSingleTupleTableSlot(null_slot);
		index_close(uix, NoLock);
		table_close(dim_heap, NoLock);
	}
	return ok;
}

static bool
topk_tuples(const ScopeSpec *sp, const SiftAggSpec *scan_spec, Relation rel, SiftKeyMap *km,
			const SiftF2ScopeCell *cells, const int64 *row_keys, int n, const int *leaves, int nleaves,
			Datum ***vals_out, bool ***nulls_out, int *nrows_out, int *cap_out, const char **why)
{
	const SiftColSchema *sch = sp->is_table ? sift_f2_store_open(rel)->schema : sift_col_rel(rel)->schema;
	const int	nk = scan_spec->nkeys;
	Datum	  **vals = palloc(Max(n, 1) * sizeof(Datum *));
	bool	  **nulls = palloc(Max(n, 1) * sizeof(bool *));

	for (int k = 0; k < n; k++)
	{
		int			lf = 0;

		vals[k] = palloc(Max(nk, 1) * sizeof(Datum));
		nulls[k] = palloc(Max(nk, 1) * sizeof(bool));
		for (int j = 0; j < nk; j++)
		{
			nulls[k][j] = scan_spec->key[j].attno != SCOPE_COL_KEY;
			vals[k][j] = scan_spec->key[j].attno == SCOPE_COL_KEY ? sift_scope_key_datum(sp->key_type, km, row_keys[k]) : (Datum) 0;
			if (scan_spec->key[j].attno <= 0)
				continue;
			{
				const SiftF2ScopeCell *c = &cells[k * nleaves + lf];

				if (c->isnull && c->tag != 0)
				{
					*why = "a column of a row holds a value its leaf keeps aside";
					return false;
				}
				nulls[k][j] = c->isnull;
				vals[k][j] = c->isnull ? (Datum) 0 : sift_f2_scope_cell_datum(&sch->cols[leaves[lf]], scan_spec->key[j].typid, c);
				lf++;
			}
		}
	}
	*vals_out = vals;
	*nulls_out = nulls;
	*nrows_out = *cap_out = n;
	return true;
}

static int
topk_leaf(const SiftF2Scope *sc, int leaf, bool *patched)
{
	*patched |= sc->patched_leaves != NULL && sc->patched_leaves[leaf];
	return leaf;
}

bool
sift_f2_scope_topk_run(CustomScanState *css, const ScopeSpec *sp_in, const SiftAggSpec *scan_spec,
					   Relation rel, SiftF2Scope *sc, SiftKeyMap *km, ExprState *limit_expr, ExprState *offset_expr,
					   const SiftScopeMonthWindow *w, const int64 *keys, uint32 nkeys,
					   Datum ***vals_out, bool ***nulls_out, int *nrows_out, int *cap_out,
					   uint64 *heap_fetches, const char **fallback)
{
	ScopeSpec	sp = *sp_in;
	const int	nk = scan_spec->nkeys;
	const int  *first = sp.is_table ? sift_f2_store_open(rel)->att_first : sift_col_rel(rel)->first;
	bool		patched = sp.tie_col > 0 && sc->patched_leaves != NULL && sc->patched_leaves[first[sp.tie_col]];
	int		   *leaves = palloc_array(int, nk + sp.ntopk_dims + 3);
	int			nleaves = 0,
				n = 0,
				out_start;
	int64		limit = sp.limit,
				offset = sp.offset;
	bool		inner_heap_fk = false;
	SiftF2ScopeCell *cells = NULL;
	int64	   *row_keys = NULL;
	SiftScopeFetch f = {.rel = rel,.sp = &sp,.out = scan_spec,.leaves = leaves,
		.tlist = ((CustomScan *) css->ss.ps.plan)->custom_scan_tlist,.snap = css->ss.ps.state->es_snapshot,
		.dims = palloc0_array(SiftScopeFetchDim, sp.ntopk_dims)};

	if (sp.excl_col == 0 && (sc->meta.hdr.flags & SIFT_SMETA_NULL_FILTERED))
	{
		*fallback = "the summary leaves out the rows of a column the statement does not exclude";
		return false;
	}
	if (limit_expr != NULL)
	{
		bool		isnull;

		limit = DatumGetInt64(ExecEvalExprSwitchContext(limit_expr, css->ss.ps.ps_ExprContext, &isnull));
		if (isnull || limit < 1 || limit > SCOPE_TOPK_MAX)
		{
			*fallback = "the LIMIT is NULL or out of the range a ring keeps";
			return false;
		}
	}
	if (offset_expr != NULL)
	{
		bool		isnull;

		offset = DatumGetInt64(ExecEvalExprSwitchContext(offset_expr, css->ss.ps.ps_ExprContext, &isnull));
		if (isnull)
			offset = 0;
	}
	if (offset < 0 || limit < 1 || offset > SCOPE_TOPK_MAX - limit)
	{
		*fallback = "the LIMIT + OFFSET is out of the range a ring keeps";
		return false;
	}
	sp.limit = (int) (limit + offset);
	sp.offset = (int) offset;
	for (int j = 0; j < nk; j++)
		if (scan_spec->key[j].attno > 0)
			leaves[nleaves++] = topk_leaf(sc, first[scan_spec->key[j].attno], &patched);
	for (int d = 0; d < sp.ntopk_dims; d++)
		if (OidIsValid(sp.topk_dims[d].pk_index))
		{
			if (sp.topk_dims[d].fk_col > 0)
			{
				f.dims[d].leaf_pos = nleaves;
				leaves[nleaves++] = topk_leaf(sc, first[sp.topk_dims[d].fk_col], &patched);
			}
			else if (!sp.topk_dims[d].left)
				inner_heap_fk = true;
		}
	if (OidIsValid(sp.fetch_index))
		for (int j = 0; j < (sp.tie_col > 0 ? 3 : 2); j++)
			leaves[nleaves++] = topk_leaf(sc, first[j == 0 ? sp.fetch_col : j == 1 ? sp.ring_col : sp.tie_col], &patched);
	if (patched)
	{
		*fallback = "stored top rows need updated column values";
		return false;
	}
	f.nleaves = nleaves;
	if (!sift_agg_scope_topn_multi(sc, &sp, w, keys, nkeys, sp.tie_col > 0 ? first[sp.tie_col] : 0, leaves, nleaves, &cells, &row_keys, &n, fallback) ||
		!topk_tuples(&sp, scan_spec, rel, km, cells, row_keys, n, leaves, nleaves, vals_out, nulls_out, nrows_out, cap_out, fallback))
		return false;
	out_start = Min(sp.offset, n);
	if (OidIsValid(sp.fetch_index) && !sift_f2_scope_topk_fetch(&f, cells, inner_heap_fk ? 0 : out_start, out_start, n, *vals_out, *nulls_out, heap_fetches, fallback))
		return false;
	return sp.ntopk_dims == 0 || sift_f2_scope_topk_enrich(css, &sp, rel, cells, leaves, nleaves, out_start, n, &f, *vals_out, *nulls_out, fallback);
}
