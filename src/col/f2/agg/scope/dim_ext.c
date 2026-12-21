/*
 * col/f2/agg/scope/dim_ext.c - prepare-time dimension join loading, active-FK
 * collection, and filter/output resolution for scope summary execution.
 */
/* check-memory: allow-allocs bounded to <= SIFT_SCOPE_DIM_EXT_MAX_KEYS join keys and <= SIFT_SCOPE_ROLLUP_TUPLES groups */
#include "postgres.h"

#include <stdlib.h>

#include "access/tupdesc.h"
#include "catalog/pg_type.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "col/f2/agg/scope/topn_ext.h"
#include "col/f2/scope/int.h"
#include "core/cmp.h"
#include "core/compat.h"
#include "core/hash.h"

typedef struct ExtDimOrder
{
	int64		pk;
	int			row;
} ExtDimOrder;

typedef struct DerivedDimCache
{
	CustomScanState *css;
	SiftScopeDerivedDim *dims;
	MemoryContextCallback cb;
	struct DerivedDimCache *next;
} DerivedDimCache;

static DerivedDimCache *derived_dim_cache;

static void
derived_dim_cache_gone(void *arg)
{
	DerivedDimCache **pp = &derived_dim_cache;

	for (; *pp != NULL; pp = &(*pp)->next)
		if (*pp == (DerivedDimCache *) arg)
		{
			*pp = (*pp)->next;
			return;
		}
}

typedef struct InputVarFind
{
	int			ninputs;
	int			max_dim;
	SiftScopeDerivedInput inputs[32];
	bool		bad;
} InputVarFind;

static bool
find_input_var_walk(Node *n, InputVarFind *f)
{
	if (n == NULL || f->bad)
		return f->bad;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varno == INDEX_VAR && v->varattno >= 1)
		{
			const int	d = v->varattno - 1;

			if (d >= 32)
				return f->bad = true;
			for (int i = 0; i < f->ninputs; i++)
				if (f->inputs[i].dim == d)
					return false;
			if (f->ninputs >= lengthof(f->inputs))
				return f->bad = true;
			f->inputs[f->ninputs++] = (SiftScopeDerivedInput) {
				.dim = d,
				.in_type = v->vartype,
				.in_typmod = v->vartypmod,
				.in_collid = v->varcollid
			};
			if (d > f->max_dim)
				f->max_dim = d;
			return false;
		}
		return false;
	}
	return expression_tree_walker(n, find_input_var_walk, f);
}

static bool
derived_dims_prepare(CustomScanState *css, const ScopeSpec *sp, SiftScopeDimExt *ext)
{
	bool		has_derived = false;
	DerivedDimCache *cached = NULL;
	EState	   *estate = css->ss.ps.state;
	MemoryContext old;
	bool		ok = true;

	for (int s = 0; s < sp->ngroup_dims; s++)
		if (sp->dim_groups[s].join == -2)
			has_derived = true;
	if (!has_derived)
		return true;
	if (estate == NULL || estate->es_query_cxt == NULL)
		return false;
	for (DerivedDimCache *e = derived_dim_cache; e != NULL; e = e->next)
		if (e->css == css)
		{
			cached = e;
			break;
		}
	if (cached != NULL)
	{
		for (int s = 0; s < sp->ngroup_dims; s++)
		{
			if (sp->dim_groups[s].join != -2)
				continue;
			if (cached->dims[s].state == NULL)
				return false;
		}
		ext->derived = cached->dims;
		return true;
	}
	old = MemoryContextSwitchTo(estate->es_query_cxt);
	cached = palloc0(sizeof(*cached));
	cached->css = css;
	cached->dims = palloc0_array(SiftScopeDerivedDim, sp->ngroup_dims);
	cached->cb = (MemoryContextCallback) {.func = derived_dim_cache_gone,.arg = cached};
	cached->next = derived_dim_cache;
	derived_dim_cache = cached;
	MemoryContextRegisterResetCallback(estate->es_query_cxt, &cached->cb);
	for (int s = 0; s < sp->ngroup_dims; s++)
	{
		Expr	   *de;
		InputVarFind iv = {0};
		TupleDesc	desc;
		const int	idx = sp->dim_groups[s].attr;

		if (sp->dim_groups[s].join != -2)
			continue;
		if (idx < 0 || idx >= list_length(sp->dim_strs))
		{
			ok = false;
			break;
		}
		de = (Expr *) list_nth(sp->dim_strs, idx);
		find_input_var_walk((Node *) de, &iv);
		if (iv.bad || iv.ninputs == 0)
		{
			ok = false;
			break;
		}
		desc = CreateTemplateTupleDesc(iv.max_dim + 1);
		for (int a = 0; a <= iv.max_dim; a++)
			TupleDescInitEntry(desc, (AttrNumber) (a + 1), NULL, INT4OID, -1, 0);
		for (int i = 0; i < iv.ninputs; i++)
		{
			const AttrNumber att = (AttrNumber) (iv.inputs[i].dim + 1);

			TupleDescInitEntry(desc, att, NULL, iv.inputs[i].in_type, iv.inputs[i].in_typmod, 0);
			if (OidIsValid(iv.inputs[i].in_collid))
				TupleDescInitEntryCollation(desc, att, iv.inputs[i].in_collid);
		}
		sift_tupdesc_finalize(desc);
		cached->dims[s].slot = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
		cached->dims[s].ectx = CreateExprContext(estate);
		cached->dims[s].ectx->ecxt_scantuple = cached->dims[s].slot;
		cached->dims[s].state = ExecInitExpr(de, &css->ss.ps);
		cached->dims[s].ninputs = iv.ninputs;
		cached->dims[s].inputs = palloc_array(SiftScopeDerivedInput, iv.ninputs);
		memcpy(cached->dims[s].inputs, iv.inputs, (Size) iv.ninputs * sizeof(SiftScopeDerivedInput));
	}
	ext->derived = cached->dims;
	MemoryContextSwitchTo(old);
	return ok;
}

bool
sift_f2_scope_dim_ext_needed(CustomScanState *css, const ScopeSpec *sp)
{
	(void) css;
	if (sp->nlookups > 0)
		return true;
	if (!sp->has_dim_usage)
		return false;
	if (sp->map_each || sp->ndim_joins > 0 || sp->ngroup_dims > 1 || sp->nkey_rel_groups > 0)
		return true;
	for (int s = 0; s < sp->ngroup_dims; s++)
		if (sp->dim_groups[s].join == -2)
			return true;
	for (int j = 0; j < sp->naggs; j++)
	{
		if (sp->agg[j].kind == SAGG_MIN || sp->agg[j].kind == SAGG_MAX)
			return true;
		if ((sp->agg[j].fclause & SCOPE_FCLAUSE_DIM_TAG_MASK) != 0 ||
			(sp->agg[j].fclause >= 1 && sp->agg[j].fclause <= 63))
			return true;
		if (sp->agg[j].kind != SAGG_COUNT_STAR &&
			(sp->agg[j].arg.typid == NUMERICOID || sp->agg[j].restype == NUMERICOID ||
			 sift_agg_class(sp->agg[j].restype) == SAGG_C_F64))
			return true;
	}
	return false;
}

static int
ext_dim_order_cmp(const void *a, const void *b)
{
	const int64 x = ((const ExtDimOrder *) a)->pk;
	const int64 y = ((const ExtDimOrder *) b)->pk;

	return (x > y) - (x < y);
}

static int
prepare_one_dim_join(PlanState *dps, const ScopeSpec *sp, int64 **keys_out, int *nkeys_out,
					 SiftScopeDimExt *ext, int join_idx, bool retry_active)
{
	const int	max_keys = ext != NULL ? SIFT_SCOPE_DIM_EXT_MAX_KEYS : SIFT_SCOPE_DIM_JOIN_MAX_KEYS;
	const int	n_flt = ext != NULL ? sp->dim_joins[join_idx].nfilters : 0;
	TupleDesc	td = ext != NULL ? ExecGetResultType(dps) : NULL;
	const int	natts = td != NULL ? td->natts : 1;
	const int	n_out = ext != NULL ? sp->dim_joins[join_idx].nout : 0;
	const int	flt_base = 2 + n_out;
	int64	   *keys = palloc((Size) max_keys * sizeof(int64));
	ExtDimOrder *ord = ext != NULL ? palloc((Size) max_keys * sizeof(ExtDimOrder)) : NULL;
	Datum	   *vals = n_out > 0 ? palloc((Size) max_keys * n_out * sizeof(Datum)) : NULL;
	bool	   *nulls = n_out > 0 ? palloc0((Size) max_keys * n_out * sizeof(bool)) : NULL;
	bool	  **row_match = NULL;
	int64	  **fkeys = NULL;
	int		   *fn = NULL;
	int16	   *out_len = n_out > 0 ? palloc_array(int16, n_out) : NULL;
	bool	   *out_byval = n_out > 0 ? palloc_array(bool, n_out) : NULL;
	int			n = 0,
				u = 0;

	if (ext != NULL)
	{
		if (natts < 1 + n_out + n_flt)
			return 0;
		for (int c = 0; c < n_out; c++)
		{
			Form_pg_attribute attr = TupleDescAttr(td, 1 + c);

			out_len[c] = attr->attlen;
			out_byval[c] = attr->attbyval;
		}
		if (n_flt > 0)
		{
			row_match = palloc(n_flt * sizeof(bool *));
			fkeys = palloc(n_flt * sizeof(int64 *));
			fn = palloc0(n_flt * sizeof(int));
			for (int s = 0; s < n_flt; s++)
			{
				row_match[s] = palloc0((Size) max_keys * sizeof(bool));
				fkeys[s] = palloc((Size) max_keys * sizeof(int64));
			}
		}
		if (retry_active)
		{
			MemoryContext old = MemoryContextSwitchTo(dps->state->es_query_cxt);

			ExecReScan(dps);
			MemoryContextSwitchTo(old);
		}
	}
	for (;;)
	{
		TupleTableSlot *slot = sift_f2_scope_child_next(dps);
		bool		isnull = false;
		Datum		d;
		Oid			typid;
		int64		v;

		CHECK_FOR_INTERRUPTS();
		if (TupIsNull(slot))
			break;
		d = slot_getattr(slot, 1, &isnull);
		typid = TupleDescAttr(slot->tts_tupleDescriptor, 0)->atttypid;
		if (isnull)
			continue;
		if (!sift_col_int_datum(typid, d, &v))
			return 0;
		if (ext != NULL && retry_active &&
			!sift_f2_scope_sorted_has_i64(ext->joins[join_idx].active_fks, ext->joins[join_idx].n_active_fks, v))
			continue;
		if (n >= max_keys)
			return (ext != NULL && !retry_active) ? -1 : 0;
		keys[n] = v;
		if (ord != NULL)
			ord[n] = (ExtDimOrder) {.pk = v,.row = n};
		for (int c = 0; c < n_out; c++)
		{
			bool		onull = false;
			Datum		od = slot_getattr(slot, 2 + c, &onull);

			nulls[n * n_out + c] = onull;
			vals[n * n_out + c] = onull ? (Datum) 0 : datumCopy(od, out_byval[c], out_len[c]);
		}
		for (int s = 0; s < n_flt; s++)
		{
			bool		fnull = false;
			Datum		fd = slot_getattr(slot, flt_base + s, &fnull);

			row_match[s][n] = (!fnull && DatumGetBool(fd));
		}
		n++;
	}
	if (ext == NULL)
	{
		if (n > 1)
			qsort(keys, n, sizeof(int64), sift_cmp_i64);
		for (int i = 0; i < n; i++)
			if (u == 0 || keys[u - 1] != keys[i])
				keys[u++] = keys[i];
		*keys_out = keys;
		*nkeys_out = u;
		return 1;
	}
	if (n > 1)
		qsort(ord, n, sizeof(ExtDimOrder), ext_dim_order_cmp);
	for (int i = 1; i < n; i++)
		if (ord[i].pk == ord[i - 1].pk)
			return 0;
	if (n_out > 0)
	{
		uint32		cap = 16;

		while (cap < (uint32) Max(n, 1) * 2)
			cap *= 2;
		ext->joins[join_idx].n_out = n_out;
		ext->joins[join_idx].pk_mask = cap - 1;
		ext->joins[join_idx].pk_keys = palloc(cap * sizeof(int64));
		ext->joins[join_idx].pk_used = palloc0(cap * sizeof(uint8));
		ext->joins[join_idx].pk_vals = palloc0(cap * n_out * sizeof(Datum));
		ext->joins[join_idx].pk_nulls = palloc0(cap * n_out * sizeof(bool));
		for (int i = 0; i < n; i++)
		{
			uint32		h = (uint32) sift_fmix64((uint64) keys[i]) & ext->joins[join_idx].pk_mask;

			while (ext->joins[join_idx].pk_used[h] && ext->joins[join_idx].pk_keys[h] != keys[i])
				h = (h + 1) & ext->joins[join_idx].pk_mask;
			ext->joins[join_idx].pk_used[h] = 1;
			ext->joins[join_idx].pk_keys[h] = keys[i];
			for (int c = 0; c < n_out; c++)
			{
				ext->joins[join_idx].pk_vals[h * n_out + c] = vals[i * n_out + c];
				ext->joins[join_idx].pk_nulls[h * n_out + c] = nulls[i * n_out + c];
			}
		}
	}
	for (int i = 0; i < n; i++)
	{
		const int64 pk = ord[i].pk;
		const int	row = ord[i].row;

		if (u == 0 || keys[u - 1] != pk)
			keys[u++] = pk;
		for (int s = 0; s < n_flt; s++)
			if (row_match[s][row] && (fn[s] == 0 || fkeys[s][fn[s] - 1] != pk))
				fkeys[s][fn[s]++] = pk;
	}
	ext->joins[join_idx].filter_keys = fkeys;
	ext->joins[join_idx].filter_nkeys = fn;
	*keys_out = keys;
	*nkeys_out = u;
	return 1;
}

static int
dim_prepare_common(CustomScanState *css, const ScopeSpec *sp, SiftF2Scope *sc,
				   SiftScopeDimExec *dx, SiftScopeDimExt *ext, bool retry_active)
{
	const List *exprs = ((CustomScan *) css->ss.ps.plan)->custom_exprs;
	SiftScopeInputLayout layout;
	int			expr_at;

	sift_agg_scope_input_layout(sp, list_length(css->custom_ps), list_length(exprs), &layout);
	if (!retry_active)
	{
		dx->joins = palloc0_array(SiftScopeJoinKeys, sp->ndim_joins);
		dx->filters = palloc0_array(SiftScopeFilterExec, sp->ndim_filters);
		if (ext != NULL)
		{
			ext->joins = palloc0_array(SiftScopeJoinExt, sp->ndim_joins);
			ext->groups = palloc0_array(SiftScopeDimGroupExec, sp->ngroup_dims);
			ext->use_ext = true;
		}
	}
	for (int k = 0; k < sp->ndim_joins; k++)
	{
		const int	rc = prepare_one_dim_join((PlanState *) list_nth(css->custom_ps, layout.ps_dim_joins.at + k), sp,
											  &dx->joins[k].keys, &dx->joins[k].nkeys, ext, k, retry_active);

		if (rc <= 0)
			return rc;
	}
	if (ext != NULL)
	{
		for (int s = 0; s < sp->ngroup_dims; s++)
		{
			TypeCacheEntry *tc = lookup_type_cache(sp->dim_groups[s].type,
												   TYPECACHE_EQ_OPR_FINFO | TYPECACHE_HASH_PROC_FINFO);

			if (!OidIsValid(tc->eq_opr_finfo.fn_oid) || !OidIsValid(tc->hash_proc_finfo.fn_oid))
				return 0;
			ext->groups[s].coll = sp->dim_groups[s].coll;
			get_typlenbyval(sp->dim_groups[s].type, &ext->groups[s].typlen, &ext->groups[s].typbyval);
			ext->groups[s].eq = &tc->eq_opr_finfo;
			ext->groups[s].hash = &tc->hash_proc_finfo;
		}
	}
	for (int f = 0; f < sp->ndim_filters; f++)
	{
		const ScopeDimFilter *flt = &sp->dim_filters[f];

		if (flt->op == SDFLT_EQ_STR)
		{
			const char *s = strVal(list_nth(sp->dim_strs, flt->str_idx));
			const int64 code = sift_scope_dict_find(&sc->meta, s, (uint32) strlen(s));

			dx->filters[f].str_code = code >= 0 ? code : -1;
			dx->filters[f].str_missing = code < 0;
		}
	}
	sift_f2_scope_dim_sets_prepare(css, sp, sc, dx);
	if (ext != NULL)
	{
		expr_at = layout.expr_dim_nulls.at;
		for (int s = 0; s < sp->ngroup_dims; s++)
		{
			const int	jk = sp->dim_groups[s].join;
			SiftScopeDimGroupExec *group = &ext->groups[s];
			Expr	   *ne;
			Datum		val;

			if (jk < 0 || !sp->dim_joins[jk].left)
				continue;
			ne = list_nth(exprs, expr_at++);
			val = ExecEvalExprSwitchContext(ExecInitExpr(ne, &css->ss.ps), css->ss.ps.ps_ExprContext, &group->null_isnull);
			group->null_val = group->null_isnull ? (Datum) 0 : datumCopy(val, group->typbyval, group->typlen);
		}
		SIFT_INVARIANT(expr_at == layout.expr_dim_nulls.at + layout.expr_dim_nulls.n, "scope dim_null_exprs count mismatch");
		for (int k = 0; k < sp->ndim_joins; k++)
			if (sp->dim_joins[k].left && sp->dim_joins[k].nfilters > 0)
				ext->joins[k].filter_nulls = palloc0_array(bool, sp->dim_joins[k].nfilters);
		ext->fclause_code = palloc0(Max(sp->naggs, 1) * sizeof(int64));
		ext->fclause_missing = palloc0(Max(sp->naggs, 1) * sizeof(bool));
		for (int j = 0; j < sp->naggs; j++)
		{
			const int	fc = sp->agg[j].fclause;
			const int	tag = fc & SCOPE_FCLAUSE_DIM_TAG_MASK;

			if (tag == SCOPE_FCLAUSE_DIM_EQ_STR)
			{
				const char *s = strVal(list_nth(sp->dim_strs, SCOPE_FCLAUSE_DIM_IDX(fc)));
				const int64 code = sift_scope_dict_find(&sc->meta, s, (uint32) strlen(s));

				ext->fclause_code[j] = code >= 0 ? code : -1;
				ext->fclause_missing[j] = code < 0;
			}
			else if (tag == SCOPE_FCLAUSE_DIM_EQ_INT)
			{
				const char *s = strVal(list_nth(sp->dim_strs, SCOPE_FCLAUSE_DIM_IDX(fc)));

				ext->fclause_code[j] = pg_strtoint64(s);
			}
		}
		expr_at = layout.expr_dim_flt_nulls.at;
		foreach_ptr(List, ref, sp->join_filter_refs)
		{
			const int	jk = linitial_int(ref);
			const int	slot = lsecond_int(ref);
			bool	   *nulls = ext->joins[jk].filter_nulls;

			if (nulls != NULL)
			{
				Expr	   *fe = list_nth(exprs, expr_at++);
				bool		fn;
				Datum		fd = ExecEvalExprSwitchContext(ExecInitExpr(fe, &css->ss.ps), css->ss.ps.ps_ExprContext, &fn);

				nulls[slot] = !fn && DatumGetBool(fd);
			}
		}
		SIFT_INVARIANT(expr_at == layout.expr_dim_flt_nulls.at + layout.expr_dim_flt_nulls.n, "scope dim_flt_null_exprs count mismatch");
		if (!derived_dims_prepare(css, sp, ext))
			return 0;
	}
	return 1;
}

bool
sift_f2_scope_dim_prepare(CustomScanState *css, const ScopeSpec *sp, SiftF2Scope *sc, SiftScopeDimExec *dx)
{
	return dim_prepare_common(css, sp, sc, dx, NULL, false) > 0;
}

int
sift_f2_scope_dim_ext_prepare(CustomScanState *css, const ScopeSpec *sp, SiftF2Scope *sc,
							  SiftScopeDimExec *dx, SiftScopeDimExt *ext, bool retry_active)
{
	return dim_prepare_common(css, sp, sc, dx, ext, retry_active);
}

static bool
collect_active_dim_fks(const ScopeSpec *sp, const SiftScopeCubeAcc *cubes, int ncubes, int k, SiftScopeDimExt *ext)
{
	const int	dim = sp->dim_joins[k].dim;
	int64	   *fks;
	int			nfks = 0,
				u = 0;

	if ((sp->dim_mask & (UINT32_C(1) << dim)) == 0)
		return true;
	fks = palloc(SIFT_SCOPE_DIM_EXT_MAX_KEYS * sizeof(int64));
	for (int ci = 0; ci < ncubes; ci++)
	{
		const SiftScopeCubeAcc *cube = &cubes[ci];
		const SiftScopeDim *sd = NULL;
		int			slot = -1;
		uint32		nk = 0;
		Size		rsz;

		CHECK_FOR_INTERRUPTS();
		if (cube->row_count == 0)
			continue;
		{
			int			dim_slot[SIFT_SCOPE_DIMS_CAP];

			if (sp->use_rollup >= 0)
			{
				if (!sift_f2_scope_select_dim(cube, sp->use_rollup, 0, &sd, &nk, NULL, dim_slot))
					return false;
				slot = dim_slot[dim];
			}
			if (slot < 0)
			{
				if (!sift_f2_scope_select_dim(cube, -1, UINT32_C(1) << dim, &sd, &nk, NULL, dim_slot))
					return false;
				slot = dim_slot[dim];
			}
		}
		if (slot < 0)
			return false;
		rsz = sift_rec_size(&cube->shape, nk);
		for (uint32 i = 0; i < sd->ngroups; i++)
		{
			const char *rec = sd->groups + (Size) i * rsz;
			const int64 *keys = (const int64 *) rec;
			const uint64 cnt = *(const uint64 *) (rec + (Size) nk * sizeof(int64));

			CHECK_FOR_INTERRUPTS();
			if (cnt == 0 || keys[slot] == SIFT_SCOPE_DIM_NULL)
				continue;
			if (nfks >= SIFT_SCOPE_DIM_EXT_MAX_KEYS)
				return false;
			fks[nfks++] = keys[slot];
		}
	}
	if (nfks > 1)
		qsort(fks, nfks, sizeof(int64), sift_cmp_i64);
	for (int i = 0; i < nfks; i++)
		if (u == 0 || fks[u - 1] != fks[i])
			fks[u++] = fks[i];
	ext->joins[k].active_fks = fks;
	ext->joins[k].n_active_fks = u;
	return true;
}

bool
sift_f2_scope_collect_active_fks(const ScopeSpec *sp, const SiftScopeCubeAcc *cubes, int ncubes, SiftScopeDimExt *ext)
{
	for (int k = 0; k < sp->ndim_joins; k++)
		if (!collect_active_dim_fks(sp, cubes, ncubes, k, ext))
			return false;
	return true;
}
