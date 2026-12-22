/*
 * agg/spec_pack.c - the spec of Sift Aggregate as the lists a plan carries (custom_private): the integers of its keys, aggregates, sets, FILTER columns, bins and partitions, then its quals, its FILTER
 * clauses, its quals on jsonb keys and its Ext (agg/ext.h).
 */
/* check-memory: allow-allocs every array here follows the keys and aggregates of one statement, not the rows of the table */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/pg_list.h"

#include "agg/datum.h"
#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/part_prune.h"
#include "agg/plan/ast.h"
#include "agg/plan/rewrite.h"
#include "agg/qual/bqual.h"
#include "agg/scope/marker.h"
#include "agg/scope/route.h"
#include "agg/vexpr.h"
#include "core/errctx.h"

static List *
put_col(List *l, const SiftAggCol *c)
{
	l = lappend_int(lappend_int(lappend_int(l, c->attno), (int) c->typid), c->scale);
	return lappend_int(lappend_int(lappend_int(lappend_int(lappend_int(lappend_int(lappend_int(lappend_int(l, c->jleaf), c->jmember), ((int) c->jtype | (int) c->jsonb_cast << 1 | (int) c->jint << 2)), (int) c->src), c->dim), c->slot), (int) c->collid), c->derive);
}

static SiftAggCol
take_col(const List *l, int *at)
{
	SiftAggCol	c = {.attno = list_nth_int(l, *at),.typid = (Oid) list_nth_int(l, *at + 1),.scale = list_nth_int(l, *at + 2),.jleaf = list_nth_int(l, *at + 3),
	.jmember = list_nth_int(l, *at + 4),.jtype = (list_nth_int(l, *at + 5) & 1) != 0,.jsonb_cast = (list_nth_int(l, *at + 5) & 2) != 0,.jint = (list_nth_int(l, *at + 5) & 4) != 0,.src = (SiftAggSrc) list_nth_int(l, *at + 6),.dim = list_nth_int(l, *at + 7),.slot = list_nth_int(l, *at + 8),
	.collid = (Oid) list_nth_int(l, *at + 9),.derive = list_nth_int(l, *at + 10)};

	*at += 11;
	return c;
}

static List *
put_int64(List *l, int64 v)
{
	return lappend_int(lappend_int(l, (int) (uint32) v), (int) (uint32) ((uint64) v >> 32));
}

static int64
take_int64(const List *l, int *at)
{
	const uint64 v = (uint64) (uint32) list_nth_int(l, *at) | ((uint64) (uint32) list_nth_int(l, *at + 1) << 32);

	*at += 2;
	return (int64) v;
}

static List *
desc_list(const char *desc)
{
	return desc != NULL ? list_make1(makeString(pstrdup(desc))) : NIL;
}

static List *
pack_delimiters(const SiftAggSpec *s)
{
	List	   *delimiters = NIL;

	for (int j = 0; j < s->naggs; j++)
		if (s->agg[j].kind == SAGG_STRING_AGG)
		{
			const text *sep = s->agg[j].sep;

			delimiters = lappend(delimiters, makeConst(TEXTOID, -1, InvalidOid, -1, PointerGetDatum(sep), sep == NULL, false));
		}
	return delimiters;
}

static List *sift_agg_ext_pack(const SiftAggExt *x);

List *
sift_agg_spec_pack(const SiftAggSpec *s)
{
	List	   *ints = list_make4_int((int) s->relid, s->nkeys, s->naggs, s->is_table),
			   *l;

	for (int i = 0; i < s->nkeys; i++)
		ints = put_col(ints, &s->key[i]);
	for (int j = 0; j < s->naggs; j++)
	{
		ints = lappend_int(lappend_int(lappend_int(ints, s->agg[j].kind), (int) s->agg[j].restype), s->agg[j].nxcols);
		ints = lappend_int(lappend_int(put_col(put_col(ints, &s->agg[j].arg), &s->agg[j].arg2), s->agg[j].fclause), s->agg[j].dist_fuse_key);
		for (int c = 0; c < s->agg[j].nxcols; c++)
			ints = put_col(ints, &s->agg[j].xcol[c]);
	}
	ints = lappend_int(ints, s->nsets);
	for (int i = 0; i < s->nsets; i++)
		ints = lappend_int(ints, (int) s->set_mask[i]);
	ints = lappend_int(ints, s->nfuncs);
	for (int f = 0; f < s->nfuncs; f++)
	{
		ints = lappend_int(ints, s->func[f].nargs);
		for (int i = 0; i < s->func[f].nargs; i++)
			ints = lappend_int(ints, s->func[f].key[i]);
	}
	ints = lappend_int(ints, s->nfcols);
	for (int i = 0; i < s->nfcols; i++)
		ints = put_col(ints, &s->fcol[i]);
	ints = lappend_int(ints, s->nbins);
	for (int i = 0; i < s->nbins; i++)
		ints = lappend_int(lappend_int(lappend_int(put_int64(put_int64(lappend_int(ints, s->bin[i].key),
			s->bin[i].stride_us), s->bin[i].origin), s->bin[i].status), s->bin[i].date_source), s->bin[i].out_date);
	ints = lappend_int(ints, s->nparts);
	for (int k = 0; k < s->nparts; k++)
		ints = lappend_int(lappend_int(ints, (int) s->part_index[k]), s->part_is_table[k]);
	ints = lappend_int(ints, s->part_ncols);
	ints = list_concat(ints, list_make5_int(s->par_strategy, s->par_workers, (int) s->text_indexoid, s->constant_groups, s->part_finish));
	ints = put_int64(put_int64(lappend_int(lappend_int(lappend_int(lappend_int(lappend_int(ints, s->tid_range), s->may_raise), s->date_range_raises), s->fuse_paths_flags), s->vqual_ordered), (int64) s->tid_lo), (int64) s->tid_hi);
	ints = lappend_int(lappend_int(lappend_int(ints, (int) s->derived_preagg), s->derived_preagg_cube1), s->derived_quals_implied);
	ints = sift_agg_derive_pack(lappend_int(lappend_int(lappend_int(lappend_int(ints, (int) s->derived_list_preagg), s->derived_dead_left_dim1), s->vqual_prune_n), s->prune_share_ppm), s);
	l = list_make5(ints, s->indexqual, s->filter, s->jsonqual, sift_agg_ext_pack(s->ext));
	l = list_concat(l, list_make5(s->text_queries, s->vqual, s->pgexpr, s->genref, s->topn_desc));
	l = list_concat(l, list_make3(s->agg_desc, s->jmembers, desc_list(s->serial_because)));
	l = lappend(l, s->topk_count);
	l = lappend(l, sift_agg_part_prune_pack(s));
	l = lappend(lappend(lappend(l, s->skip), sift_agg_marker_pack(s->marker)), s->ord_expr);
	l = lappend(lappend(l, pack_delimiters(s)), sift_agg_scope_route_pack(s->route));
	const Size attno_bytes = (Size) s->nparts * s->part_ncols * sizeof(AttrNumber);
	bytea *map = attno_bytes > 0 ? palloc(VARHDRSZ + attno_bytes) : NULL;

	if (map != NULL)
	{
		SET_VARSIZE(map, VARHDRSZ + attno_bytes);
		memcpy(VARDATA(map), s->part_attno, attno_bytes);
	}
	l = lappend(l, map != NULL ? makeConst(BYTEAOID, -1, InvalidOid, -1, PointerGetDatum(map), false, false) : NULL);
	return lappend(lappend(lappend(l, s->exact_numeric_paths), s->fact_quals), s->derived_list_veto);
}

static SiftAggExt *sift_agg_ext_unpack(const List *l);

SiftAggSpec *
sift_agg_spec_unpack(const List *l, ParamListInfo params)
{
	const List *ints = linitial(l);
	SiftAggSpec *s = palloc0(sizeof(SiftAggSpec));
	const List *delimiters = list_nth(l, 18);
	int			sep_at = 0;
	int			at = 4;

	s->relid = (Oid) list_nth_int(ints, 0);
	s->is_table = list_nth_int(ints, 3);
	s->nkeys = list_nth_int(ints, 1);
	s->naggs = list_nth_int(ints, 2);
	s->key = palloc(Max(s->nkeys, 1) * sizeof(SiftAggCol));
	s->agg = palloc(Max(s->naggs, 1) * sizeof(SiftAggCall));
	for (int i = 0; i < s->nkeys; i++)
		s->key[i] = take_col(ints, &at);
	for (int j = 0; j < s->naggs; j++)
	{
		SiftAggCall  *a = &s->agg[j];

		*a = (SiftAggCall) {.kind = list_nth_int(ints, at),.restype = (Oid) list_nth_int(ints, at + 1),.nxcols = list_nth_int(ints, at + 2)};
		at += 3;
		if (a->kind == SAGG_STRING_AGG)
		{
			const Const *sep = list_nth(delimiters, sep_at++);

			a->sep = sep->constisnull ? NULL : DatumGetTextPP(sep->constvalue);
		}
		a->arg = take_col(ints, &at);
		a->arg2 = take_col(ints, &at);
		a->fclause = list_nth_int(ints, at++);
		a->dist_fuse_key = (int16) list_nth_int(ints, at++);
		for (int c = 0; c < a->nxcols; c++)
			a->xcol[c] = take_col(ints, &at);
	}
	s->nsets = list_nth_int(ints, at++);
	s->set_mask = palloc(Max(s->nsets, 1) * sizeof(uint32));
	for (int i = 0; i < s->nsets; i++)
		s->set_mask[i] = (uint32) list_nth_int(ints, at++);
	s->nfuncs = list_nth_int(ints, at++);
	s->func = palloc(Max(s->nfuncs, 1) * sizeof(SiftAggFunc));
	for (int f = 0; f < s->nfuncs; f++)
	{
		s->func[f].nargs = list_nth_int(ints, at++);
		for (int i = 0; i < s->func[f].nargs; i++)
			s->func[f].key[i] = list_nth_int(ints, at++);
	}
	s->nfcols = list_nth_int(ints, at++);
	for (int i = 0; i < s->nfcols; i++)
		s->fcol[i] = take_col(ints, &at);
	s->nbins = list_nth_int(ints, at++);
	for (int i = 0; i < s->nbins; i++)
	{
		s->bin[i].key = list_nth_int(ints, at++);
		s->bin[i].stride_us = take_int64(ints, &at);
		s->bin[i].origin = take_int64(ints, &at);
		s->bin[i].status = (SiftDateBinStatus) list_nth_int(ints, at++);
		s->bin[i].date_source = list_nth_int(ints, at++);
		s->bin[i].out_date = list_nth_int(ints, at++);
	}
	s->nparts = list_nth_int(ints, at++);
	s->part_index = palloc(Max(s->nparts, 1) * sizeof(Oid));
	s->part_is_table = palloc(Max(s->nparts, 1) * sizeof(bool));
	for (int k = 0; k < s->nparts; k++)
	{
		s->part_index[k] = (Oid) list_nth_int(ints, at++);
		s->part_is_table[k] = list_nth_int(ints, at++);
	}
	s->part_ncols = list_nth_int(ints, at++);
	const Const *map = list_nth(l, 20);
	const Size attno_bytes = (Size) s->nparts * s->part_ncols * sizeof(AttrNumber);

	if (map != NULL)
	{
		const bytea *data = DatumGetByteaPP(map->constvalue);

		SIFT_INVARIANT(VARSIZE_ANY_EXHDR(data) == attno_bytes, "invalid Sift partition attribute map length");
		s->part_attno = palloc(attno_bytes);
		memcpy(s->part_attno, VARDATA_ANY(data), attno_bytes);
	}
	s->par_strategy = list_nth_int(ints, at++);
	s->par_workers = list_nth_int(ints, at++);
	s->text_indexoid = (Oid) list_nth_int(ints, at++);
	s->constant_groups = list_nth_int(ints, at++);
	s->part_finish = list_nth_int(ints, at++);
	s->tid_range = list_nth_int(ints, at++);
	s->may_raise = list_nth_int(ints, at++);
	s->date_range_raises = list_nth_int(ints, at++);
	s->fuse_paths_flags = (uint8) list_nth_int(ints, at++);
	s->vqual_ordered = list_nth_int(ints, at++);
	s->tid_lo = (uint64) take_int64(ints, &at);
	s->tid_hi = (uint64) take_int64(ints, &at);
	s->derived_preagg = (Oid) list_nth_int(ints, at++);
	s->derived_preagg_cube1 = list_nth_int(ints, at++);
	s->derived_quals_implied = list_nth_int(ints, at++);
	s->derived_list_preagg = (Oid) list_nth_int(ints, at++);
	s->derived_dead_left_dim1 = (int8) list_nth_int(ints, at++);
	s->vqual_prune_n = list_nth_int(ints, at++);
	s->prune_share_ppm = list_nth_int(ints, at++);
	sift_agg_derive_unpack(s, ints, at);
	s->text_queries = list_nth(l, 5);
	s->indexqual = lsecond(l);
	s->filter = lthird(l);
	s->nfilters = list_length(s->filter);
	s->jsonqual = lfourth(l);
	s->vqual = list_nth(l, 6);
	s->pgexpr = list_nth(l, 7);
	s->genref = list_nth(l, 8);
	s->topn_desc = list_nth(l, 9);
	s->agg_desc = list_nth(l, 10);
	s->jmembers = list_nth(l, 11);
	s->serial_because = list_nth(l, 12) != NIL ? strVal(linitial(list_nth(l, 12))) : NULL;
	s->topk_count = list_nth(l, 13);
	sift_agg_part_prune_unpack(list_nth(l, 14), s);
	s->skip = list_nth(l, 15);
	s->marker = sift_agg_marker_unpack(list_nth(l, 16));
	s->ord_expr = list_nth(l, 17);
	s->route = sift_agg_scope_route_unpack(list_nth(l, 19));
	s->exact_numeric_paths = list_nth(l, 21);
	s->fact_quals = list_nth(l, 22);
	s->derived_list_veto = list_nth(l, 23);
	s->ext = sift_agg_ext_unpack(list_nth(l, 4));
	sift_agg_bind_params(s, params);
	return s;
}

SiftAggExt *
sift_agg_ext_new(void)
{
	return palloc0(sizeof(SiftAggExt));
}

static List *
pack_elem(List *ints, const SiftAggXElem *e)
{
	ints = list_concat(ints, list_make4_int((int) e->fn, e->attno, (int) e->type, e->group_leaf));
	ints = list_concat(ints, list_make5_int(e->left, e->semi, (int) e->vread, e->ncols, (int) e->image));
	for (int c = 0; c < e->ncols; c++)
		ints = list_concat(ints, list_make4_int(e->col_leaf[c], (int) e->col_type[c], e->col_kind[c], (int) e->col_valid_type[c]));
	return ints;
}

static void
unpack_elem(const List *ints, int *at, SiftAggXElem *e)
{
	const int	a = *at;

	*e = (SiftAggXElem) {.fn = (SiftAggElemFn) list_nth_int(ints, a),.attno = list_nth_int(ints, a + 1),.type = (Oid) list_nth_int(ints, a + 2),.group_leaf = list_nth_int(ints, a + 3),
	.left = list_nth_int(ints, a + 4),.semi = list_nth_int(ints, a + 5),.vread = (SiftAggValueRead) list_nth_int(ints, a + 6),.ncols = list_nth_int(ints, a + 7),
	.image = (SiftArrKind) list_nth_int(ints, a + 8)};
	*at = a + 9;
	for (int c = 0; c < e->ncols; c++, *at += 4)
	{
		e->col_leaf[c] = list_nth_int(ints, *at);
		e->col_type[c] = (Oid) list_nth_int(ints, *at + 1);
		e->col_kind[c] = list_nth_int(ints, *at + 2) != 0;
		e->col_valid_type[c] = (Oid) list_nth_int(ints, *at + 3);
	}
}

static List *
sift_agg_ext_pack(const SiftAggExt *x)
{
	List	   *ints;
	List	   *on = NIL;
	List	   *scope_keys = NIL;

	if (x == NULL)
		return NIL;
	ints = list_make1_int(x->ndims);
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];

		ints = lappend_int(lappend_int(lappend_int(lappend_int(lappend_int(lappend_int(ints, (int) xd->mode), xd->first_row), xd->sparse), xd->probed), xd->nkeys), (int) xd->null_safe);
		ints = lappend_int(lappend_int(ints, (int) xd->guard_dims), (int) xd->guard_any_row);
		ints = lappend_int(lappend_int(ints, xd->at_most_one), (int) xd->prow_ref);
		ints = lappend_int(lappend_int(ints, (int) xd->scope_summary_oid), xd->scope_ord);
		ints = lappend_int(ints, (int) (xd->plan_rows > 0.0 ? Min(xd->plan_rows, (double) PG_UINT32_MAX) : 0.0));
		for (int k = 0; k < xd->nkeys; k++)
		{
			ints = lappend_int(lappend_int(lappend_int(lappend_int(ints, xd->fatt[k]), (int) xd->ftype[k]), (int) xd->ktype[k]), xd->kcol[k]);
			ints = list_concat(lappend_int(lappend_int(lappend_int(lappend_int(lappend_int(ints, (int) xd->fsrc[k]), xd->fdim[k]), xd->fslot[k]), (int) xd->kvarno[k]), xd->kx[k]), list_make1_int(xd->kres[k]));
		}
		ints = lappend_int(ints, xd->npay);
		for (int c = 0; c < xd->npay; c++)
			ints = lappend_int(lappend_int(lappend_int(lappend_int(ints, xd->pcol[c]), (int) xd->ptype[c]), (int) xd->pvarno[c]), xd->pres[c]);
	}
	ints = lappend_int(ints, x->nrcol);
	for (int c = 0; c < x->nrcol; c++)
		ints = put_col(ints, &x->rcol[c]);
	ints = lappend_int(lappend_int(lappend_int(lappend_int(lappend_int(lappend_int(list_concat(list_concat(ints, list_make5_int(x->unnest, x->row_tests, x->nstreams, x->ntests, x->late_joined)), list_make5_int(x->quals_first, (int) x->empty_reads, x->nmain, (int) x->probe_empty, x->jexpr_row)), x->key_raises), x->cut_equi_only), x->td_after), (int) x->td_empty_none), (int) x->td_empty_any_row), (int) x->dim_empty_none);
	ints = lappend_int(ints, (int) x->dim_null_skips_fact);
	ints = put_int64(list_concat(ints, list_make2_int(x->series.lo, x->series.hi)), x->series.step);
	ints = list_concat(ints, list_make2_int((int) x->series.type, x->series.left));
	for (int s = 0; s <= x->nstreams; s++)
		ints = pack_elem(ints, sift_agg_ext_stream(x, s));
	for (int t = 0; t < x->ntests; t++)
	{
		const SiftAggXTest *xt = &x->test[t];

		ints = lappend_int(lappend_int(lappend_int(lappend_int(list_concat(ints, list_make5_int(xt->need, xt->nullable, xt->stream, xt->doc_leaf, xt->ncmps)), xt->joined), xt->dim), xt->ndims), xt->stage);
		for (int c = 0; c < xt->ncmps; c++)
			ints = list_concat(ints, list_make5_int(xt->cmp[c].op, xt->cmp[c].elem, xt->cmp[c].outer, (int) xt->cmp[c].outer_type, xt->cmp[c].group));
	}
	for (int d = 0; d < x->ndims; d++)
	{
		on = lappend(on, x->on[d]);
		scope_keys = lappend(scope_keys, x->dim[d].scope_keys);
	}
	return list_concat(lappend(lappend(lappend(list_make5(ints, x->where, x->elem_where, x->elem_names, x->heap_where), x->resid), x->elem_array), x->kexpr),
					   lappend(lappend(lappend(lappend(lappend(list_make5(x->test_quals, on, x->late_probe, x->stream_names, x->stream_arrays), x->jexpr), x->late_where), x->first_quals), x->test_inits), scope_keys));
}

typedef struct SourceVars
{
	const SiftAggSpec *spec;
	int			source;
	bool		table;			/* the source is a sift_table: the columns of the index (INDEX_VAR) are its attributes too */
} SourceVars;

static Node *
source_vars(Node *n, SourceVars *sv)
{
	Var		   *v;

	if (n == NULL || !IsA(n, Var) || (((Var *) n)->varno != SIFT_AGG_BQ_RELID && (!sv->table || ((Var *) n)->varno != INDEX_VAR)))
		return expression_tree_mutator(n, source_vars, sv);
	v = copyObject((Var *) n);
	v->varattno = sift_agg_spec_source_attno(sv->spec, sv->source, v->varattno);
	v->varattnosyn = v->varattno;
	return (Node *) v;
}

/* fn(arg, col) for every column the scan reads: the keys, the arguments of the aggregates, the columns of the FILTER clauses and the sources of the derivations */
static bool
spec_cols(SiftAggSpec *s, bool (*fn) (void *arg, SiftAggCol *c), void *arg)
{
	bool		all = true;

	for (int i = 0; i < s->nkeys; i++)
		all &= fn(arg, &s->key[i]);
	for (int j = 0; j < s->naggs; j++)
	{
		all &= fn(arg, &s->agg[j].arg);
		all &= fn(arg, &s->agg[j].arg2);
		for (int c = 0; c < s->agg[j].nxcols; c++)
			all &= fn(arg, &s->agg[j].xcol[c]);
	}
	for (int i = 0; i < s->nfcols; i++)
		all &= fn(arg, &s->fcol[i]);
	for (int i = 0; i < s->nderive; i++)
	{
		all &= fn(arg, &s->derive[i].src);
		for (int c = 0; c < s->derive[i].ncond; c++)
			all &= fn(arg, &s->derive[i].cond[c]);
	}
	return all;
}

static bool
source_col(void *arg, SiftAggCol *c)
{
	const SourceVars *sv = arg;

	if (c->src == SAGG_SRC_ATTR)
		c->attno = sift_agg_spec_source_attno(sv->spec, sv->source, c->attno);
	return true;
}

/* the inputs of each PostgreSQL expression (agg/expr/pg.c): the result type, then SIFT_AGG_PGX_INTS ints for each, its attribute and its source the first and the fourth */
static List *
source_pgexpr(const List *items, const SourceVars *sv)
{
	List	   *out = NIL;

	foreach_ptr(List, item, items)
	{
		List	   *ints = list_copy(lsecond(item));

		for (int at = 1; at < list_length(ints); at += SIFT_AGG_PGX_INTS)
			if ((SiftAggSrc) list_nth_int(ints, at + 3) == SAGG_SRC_ATTR)
				list_nth_cell(ints, at)->int_value = sift_agg_spec_source_attno(sv->spec, sv->source, list_nth_int(ints, at));
		out = lappend(out, list_make2(linitial(item), ints));
	}
	return out;
}

/* a copy of the n cells of an array the planner grows as it adds them: NULL while it has none */
static void *
copy_cells(const void *cells, int n, Size size)
{
	void	   *copy = palloc(Max(n, 1) * size);

	return n > 0 ? memcpy(copy, cells, n * size) : copy;
}

/* the columns of a sift_table partition as it numbers them */
static void
table_columns(SiftAggSpec *own, SourceVars *sv)
{
	own->key = copy_cells(own->key, own->nkeys, sizeof(SiftAggCol));
	own->agg = copy_cells(own->agg, own->naggs, sizeof(SiftAggCall));
	spec_cols(own, source_col, sv);
	own->indexqual = (List *) source_vars((Node *) own->indexqual, sv);
	own->filter = (List *) source_vars((Node *) own->filter, sv);
	own->pgexpr = source_pgexpr(own->pgexpr, sv);
}

const SiftAggSpec *
sift_agg_spec_of_source(const SiftAggSpec *spec, int source)
{
	SourceVars	sv = {spec, source, spec->nparts > 0 && spec->part_is_table[source]};
	SiftAggSpec *own;

	if (spec->nparts == 0 || (spec->vqual == NIL && spec->fact_quals == NIL && !sv.table))
		return spec;
	own = palloc(sizeof(SiftAggSpec));
	*own = *spec;
	own->vqual = (List *) source_vars((Node *) spec->vqual, &sv);
	own->fact_quals = (List *) source_vars((Node *) spec->fact_quals, &sv);
	if (sv.table)
		table_columns(own, &sv);
	return own;
}

static bool
plain_col(void *arg, SiftAggCol *c)
{
	return c->jleaf == 0 && c->jmember == 0;
}

bool
sift_agg_spec_renames(const SiftAggSpec *spec)
{
	SiftAggSpec	s = *spec;

	return s.ext == NULL && s.jsonqual == NIL && s.jmembers == NIL && !OidIsValid(s.text_indexoid) && spec_cols(&s, plain_col, NULL);
}

static SiftAggExt *
sift_agg_ext_unpack(const List *l)
{
	const List *ints;
	SiftAggExt  *x;
	int			at = 0;

	if (l == NIL)
		return NULL;
	ints = linitial(l);
	x = sift_agg_ext_new();
	x->ndims = list_nth_int(ints, at++);
	for (int d = 0; d < x->ndims; d++)
	{
		SiftAggXDim *xd = &x->dim[d];

		xd->mode = (SiftAggJoinMode) list_nth_int(ints, at++);
		xd->first_row = list_nth_int(ints, at++);
		xd->sparse = list_nth_int(ints, at++);
		xd->probed = list_nth_int(ints, at++);
		xd->nkeys = list_nth_int(ints, at++);
		xd->null_safe = (uint32) list_nth_int(ints, at++);
		xd->guard_dims = (uint32) list_nth_int(ints, at++);
		xd->guard_any_row = (uint32) list_nth_int(ints, at++);
		xd->at_most_one = list_nth_int(ints, at++) != 0;
		xd->prow_ref = (uint32) list_nth_int(ints, at++);
		xd->scope_summary_oid = (Oid) list_nth_int(ints, at++);
		xd->scope_ord = list_nth_int(ints, at++);
		xd->plan_rows = (double) (uint32) list_nth_int(ints, at++);
		for (int k = 0; k < xd->nkeys; k++, at += 10)
		{
			xd->fatt[k] = list_nth_int(ints, at);
			xd->ftype[k] = (Oid) list_nth_int(ints, at + 1);
			xd->ktype[k] = (Oid) list_nth_int(ints, at + 2);
			xd->kcol[k] = (AttrNumber) list_nth_int(ints, at + 3);
			xd->fsrc[k] = (SiftAggSrc) list_nth_int(ints, at + 4);
			xd->fdim[k] = list_nth_int(ints, at + 5);
			xd->fslot[k] = list_nth_int(ints, at + 6);
			xd->kvarno[k] = (Index) list_nth_int(ints, at + 7);
			xd->kx[k] = list_nth_int(ints, at + 8);
			xd->kres[k] = list_nth_int(ints, at + 9);
		}
		xd->npay = list_nth_int(ints, at++);
		for (int c = 0; c < xd->npay; c++, at += 4)
		{
			xd->pcol[c] = (AttrNumber) list_nth_int(ints, at);
			xd->ptype[c] = (Oid) list_nth_int(ints, at + 1);
			xd->pvarno[c] = (Index) list_nth_int(ints, at + 2);
			xd->pres[c] = list_nth_int(ints, at + 3);
		}
	}
	x->nrcol = list_nth_int(ints, at++);
	for (int c = 0; c < x->nrcol; c++)
		x->rcol[c] = take_col(ints, &at);
	x->unnest = list_nth_int(ints, at);
	x->row_tests = list_nth_int(ints, at + 1);
	x->nstreams = list_nth_int(ints, at + 2);
	x->ntests = list_nth_int(ints, at + 3);
	x->late_joined = list_nth_int(ints, at + 4) != 0;
	x->quals_first = list_nth_int(ints, at + 5) != 0;
	x->empty_reads = (SiftAggEmptyReads) list_nth_int(ints, at + 6);
	x->nmain = list_nth_int(ints, at + 7);
	x->probe_empty = (SiftAggEmptyReads) list_nth_int(ints, at + 8);
	x->jexpr_row = list_nth_int(ints, at + 9) != 0;
	x->key_raises = list_nth_int(ints, at + 10) != 0;
	x->cut_equi_only = list_nth_int(ints, at + 11) != 0;
	x->td_after = list_nth_int(ints, at + 12);
	x->td_empty_none = (uint32) list_nth_int(ints, at + 13);
	x->td_empty_any_row = (uint32) list_nth_int(ints, at + 14);
	x->dim_empty_none = (uint32) list_nth_int(ints, at + 15);
	x->dim_null_skips_fact = (uint32) list_nth_int(ints, at + 16);
	at += 17;
	x->series.lo = list_nth_int(ints, at);
	x->series.hi = list_nth_int(ints, at + 1);
	at += 2;
	x->series.step = take_int64(ints, &at);
	x->series.type = (Oid) list_nth_int(ints, at);
	x->series.left = list_nth_int(ints, at + 1) != 0;
	at += 2;
	unpack_elem(ints, &at, &x->elem);
	for (int s = 0; s < x->nstreams; s++)
		unpack_elem(ints, &at, &x->streams[s]);
	for (int t = 0; t < x->ntests; t++)
	{
		SiftAggXTest *xt = &x->test[t];

		*xt = (SiftAggXTest) {.need = list_nth_int(ints, at),.nullable = list_nth_int(ints, at + 1) != 0,.stream = list_nth_int(ints, at + 2),.doc_leaf = list_nth_int(ints, at + 3),
		.ncmps = list_nth_int(ints, at + 4),.joined = list_nth_int(ints, at + 5) != 0,.dim = list_nth_int(ints, at + 6),.ndims = list_nth_int(ints, at + 7),.stage = list_nth_int(ints, at + 8)};
		at += 9;
		for (int c = 0; c < xt->ncmps; c++, at += 5)
			xt->cmp[c] = (SiftAggXCmp) {.op = list_nth_int(ints, at),.elem = list_nth_int(ints, at + 1),.outer = list_nth_int(ints, at + 2),.outer_type = (Oid) list_nth_int(ints, at + 3),
			.group = list_nth_int(ints, at + 4)};
	}
	x->where = lsecond(l);
	x->elem_where = lthird(l);
	x->elem_names = lfourth(l);
	x->heap_where = list_nth(l, 4);
	x->resid = list_nth(l, 5);
	x->elem_array = list_nth(l, 6);
	x->kexpr = list_nth(l, 7);
	x->test_quals = list_nth(l, 8);
	x->jexpr = list_nth(l, 13);
	for (int d = 0; d < x->ndims; d++)
		x->on[d] = list_nth(list_nth(l, 9), d);
	x->late_probe = list_nth(l, 10);
	x->late_where = list_nth(l, 14);
	x->first_quals = list_nth(l, 15);
	x->stream_names = list_nth(l, 11);
	x->stream_arrays = list_nth(l, 12);
	x->test_inits = list_length(l) > 16 ? list_nth(l, 16) : NIL;
	if (list_length(l) > 17)
	{
		List   *skeys = list_nth(l, 17);

		for (int d = 0; d < x->ndims; d++)
			x->dim[d].scope_keys = list_nth(skeys, d);
	}
	return x;
}

static AttrNumber
column_position(const Plan *plan, Index varno, AttrNumber attno)
{
	foreach_node(TargetEntry, te, plan->targetlist)
	{
		const Var  *v = sift_agg_plain_var((const Node *) te->expr);

		if (v != NULL && v->varattno == attno && (varno == 0 || v->varno == varno))
			return te->resno;
	}
	SIFT_INVARIANT(false, "a column of a dimension of the star join is in the output of its plan");
	return 0;
}

SiftAggCol
sift_agg_xdim_key_col(const SiftAggXDim *xd, int k)
{
	return (SiftAggCol) {.attno = xd->fatt[k],.typid = xd->ftype[k],.scale = sift_agg_type_native(xd->ftype[k]) ? 0 : SIFT_AGG_SCALE_DATUM,.src = xd->fsrc[k],.dim = xd->fdim[k],.slot = xd->fslot[k]};
}

void
sift_agg_ext_resolve(SiftAggExt *x, const List *custom_plans)
{
	for (int d = 0; d < x->ndims; d++)
	{
		SiftAggXDim *xd = &x->dim[d];
		const Plan *plan = list_nth(custom_plans, d);

		for (int k = 0; k < xd->nkeys; k++)
			xd->kcol[k] = xd->kres[k] > 0 ? (AttrNumber) xd->kres[k] : column_position(plan, xd->kvarno[k], xd->kcol[k]);
		for (int c = 0; c < xd->npay; c++)
			xd->pcol[c] = xd->pres[c] > 0 ? (AttrNumber) xd->pres[c] : column_position(plan, xd->pvarno[c], xd->pcol[c]);
	}
}
