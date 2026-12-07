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
	ExprState  *state[SCOPE_DIM_GROUPS_MAX];
	TupleTableSlot *slot[SCOPE_DIM_GROUPS_MAX];
	ExprContext *ectx[SCOPE_DIM_GROUPS_MAX];
	Oid			in_type[SCOPE_DIM_GROUPS_MAX];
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
	bool		found;
	Oid			typid;
	int32		typmod;
	Oid			collid;
} InputVarFind;

static bool
find_input_var_walk(Node *n, InputVarFind *f)
{
	if (n == NULL || f->found)
		return f->found;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varno == INDEX_VAR && v->varattno == 1)
		{
			f->found = true;
			f->typid = v->vartype;
			f->typmod = v->vartypmod;
			f->collid = v->varcollid;
			return true;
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
		if (sp->group_dim_joins[s] == -2)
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
			if (sp->group_dim_joins[s] != -2)
				continue;
			if (cached->state[s] == NULL)
				return false;
			ext->derived_state[s] = cached->state[s];
			ext->derived_slot[s] = cached->slot[s];
			ext->derived_ectx[s] = cached->ectx[s];
			ext->derived_in_type[s] = cached->in_type[s];
		}
		return true;
	}
	old = MemoryContextSwitchTo(estate->es_query_cxt);
	cached = palloc0(sizeof(*cached));
	cached->css = css;
	cached->cb = (MemoryContextCallback) {.func = derived_dim_cache_gone,.arg = cached};
	cached->next = derived_dim_cache;
	derived_dim_cache = cached;
	MemoryContextRegisterResetCallback(estate->es_query_cxt, &cached->cb);
	for (int s = 0; s < sp->ngroup_dims; s++)
	{
		Expr	   *de;
		InputVarFind iv = {0};
		TupleDesc	desc;
		const int	idx = sp->group_dim_attrs[s];

		if (sp->group_dim_joins[s] != -2)
			continue;
		if (idx < 0 || idx >= list_length(sp->dim_strs))
		{
			ok = false;
			break;
		}
		de = (Expr *) list_nth(sp->dim_strs, idx);
		find_input_var_walk((Node *) de, &iv);
		if (!iv.found)
		{
			ok = false;
			break;
		}
		desc = CreateTemplateTupleDesc(1);
		TupleDescInitEntry(desc, 1, NULL, iv.typid, iv.typmod, 0);
		if (OidIsValid(iv.collid))
			TupleDescInitEntryCollation(desc, 1, iv.collid);
		sift_tupdesc_finalize(desc);
		cached->slot[s] = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
		cached->ectx[s] = CreateExprContext(estate);
		cached->ectx[s]->ecxt_scantuple = cached->slot[s];
		cached->state[s] = ExecInitExpr(de, &css->ss.ps);
		cached->in_type[s] = iv.typid;
		ext->derived_state[s] = cached->state[s];
		ext->derived_slot[s] = cached->slot[s];
		ext->derived_ectx[s] = cached->ectx[s];
		ext->derived_in_type[s] = cached->in_type[s];
	}
	MemoryContextSwitchTo(old);
	return ok;
}

static inline Size
dim_prep_rec_size(const SiftScopeShape *s, uint32 nk)
{
	return (Size) (nk + 1) * sizeof(int64) +
		(Size) s->nmeas * (sizeof(SiftScopeGroupM) + (s->minmax ? sizeof(SiftScopeGroupExt) : 0));
}

static bool
int64_of_datum(Oid typid, Datum d, int64 *out)
{
	switch (typid)
	{
		case INT2OID:
			*out = DatumGetInt16(d);
			return true;
		case INT4OID:
			*out = DatumGetInt32(d);
			return true;
		case INT8OID:
			*out = DatumGetInt64(d);
			return true;
		default:
			return false;
	}
}

bool
sift_f2_scope_dim_ext_needed(CustomScanState *css, const ScopeSpec *sp)
{
	(void) css;
	if (!sp->has_dim_usage)
		return false;
	if (sp->map_each || sp->ndim_joins > 0 || sp->ngroup_dims > 1 || sp->nkey_rel_groups > 0)
		return true;
	for (int s = 0; s < sp->ngroup_dims; s++)
		if (sp->group_dim_joins[s] == -2)
			return true;
	for (int j = 0; j < sp->naggs; j++)
	{
		if (sp->agg[j].kind == SAGG_MIN || sp->agg[j].kind == SAGG_MAX)
			return true;
		if ((sp->agg[j].fclause & SCOPE_FCLAUSE_DIM_TAG_MASK) != 0)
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
	int			n_flt = 0;
	TupleDesc	td = ext != NULL ? ExecGetResultType(dps) : NULL;
	const int	natts = td != NULL ? td->natts : 1;
	const int	n_out = ext != NULL ? sp->dim_join_nout[join_idx] : 0;
	const int	flt_base = 2 + n_out;
	int64	   *keys = palloc((Size) max_keys * sizeof(int64));
	ExtDimOrder *ord = ext != NULL ? palloc((Size) max_keys * sizeof(ExtDimOrder)) : NULL;
	Datum	   *vals = n_out > 0 ? palloc((Size) max_keys * n_out * sizeof(Datum)) : NULL;
	bool	   *nulls = n_out > 0 ? palloc0((Size) max_keys * n_out * sizeof(bool)) : NULL;
	bool	  **row_match = NULL;
	int64	  **fkeys = NULL;
	int		   *fn = NULL;
	int16		out_len[SCOPE_DIM_GROUPS_MAX];
	bool		out_byval[SCOPE_DIM_GROUPS_MAX];
	int			n = 0,
				u = 0;

	if (ext != NULL)
	{
		for (int j = 0; j < sp->naggs; j++)
		{
			const int	fc = sp->agg[j].fclause;

			if ((fc & SCOPE_FCLAUSE_DIM_TAG_MASK) == SCOPE_FCLAUSE_DIM_JOIN_FLT &&
				SCOPE_FCLAUSE_DIM_NEG(fc) == join_idx)
				n_flt = Max(n_flt, SCOPE_FCLAUSE_DIM_IDX(fc) + 1);
		}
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
		if (!int64_of_datum(typid, d, &v))
			return 0;
		if (ext != NULL && retry_active &&
			!sift_f2_scope_sorted_has_i64(ext->active_fks[join_idx], ext->n_active_fks[join_idx], v))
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
		ext->n_out[join_idx] = n_out;
		ext->pk_mask[join_idx] = cap - 1;
		ext->pk_keys[join_idx] = palloc(cap * sizeof(int64));
		ext->pk_used[join_idx] = palloc0(cap * sizeof(uint8));
		ext->pk_vals[join_idx] = palloc0(cap * n_out * sizeof(Datum));
		ext->pk_nulls[join_idx] = palloc0(cap * n_out * sizeof(bool));
		for (int i = 0; i < n; i++)
		{
			uint32		h = (uint32) sift_fmix64((uint64) keys[i]) & ext->pk_mask[join_idx];

			while (ext->pk_used[join_idx][h] && ext->pk_keys[join_idx][h] != keys[i])
				h = (h + 1) & ext->pk_mask[join_idx];
			ext->pk_used[join_idx][h] = 1;
			ext->pk_keys[join_idx][h] = keys[i];
			for (int c = 0; c < n_out; c++)
			{
				ext->pk_vals[join_idx][h * n_out + c] = vals[i * n_out + c];
				ext->pk_nulls[join_idx][h * n_out + c] = nulls[i * n_out + c];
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
	ext->njoin_flt[join_idx] = n_flt;
	ext->join_flt_keys[join_idx] = fkeys;
	ext->join_flt_nkeys[join_idx] = fn;
	*keys_out = keys;
	*nkeys_out = u;
	return 1;
}

static int
dim_prepare_common(CustomScanState *css, const ScopeSpec *sp, SiftF2Scope *sc,
				   SiftScopeDimExec *dx, SiftScopeDimExt *ext, bool retry_active)
{
	const List *exprs = ((CustomScan *) css->ss.ps.plan)->custom_exprs;
	int			n_sets = 0;
	int			expr_at;
	bool		done_out[SCOPE_DIM_JOINS_MAX][SCOPE_DIM_GROUPS_MAX];
	Datum		done_val[SCOPE_DIM_JOINS_MAX][SCOPE_DIM_GROUPS_MAX];
	bool		done_null[SCOPE_DIM_JOINS_MAX][SCOPE_DIM_GROUPS_MAX];
	int			next_flt[SCOPE_DIM_JOINS_MAX] = {0};

	if (ext == NULL || !retry_active)
	{
		memset(dx, 0, sizeof(*dx));
		if (ext != NULL)
			memset(ext, 0, sizeof(*ext));
	}
	else
	{
		memset(dx->join_keys, 0, sizeof(dx->join_keys));
		memset(dx->njoin_keys, 0, sizeof(dx->njoin_keys));
	}
	if (ext != NULL)
		ext->use_ext = true;
	for (int k = 0; k < sp->ndim_joins; k++)
	{
		int			rc;

		if (1 + k >= list_length(css->custom_ps))
			return 0;
		rc = prepare_one_dim_join((PlanState *) list_nth(css->custom_ps, 1 + k), sp,
								  &dx->join_keys[k], &dx->njoin_keys[k], ext, k, retry_active);
		if (rc <= 0)
			return rc;
	}
	if (ext != NULL)
	{
		for (int s = 0; s < sp->ngroup_dims; s++)
		{
			TypeCacheEntry *tc = lookup_type_cache(sp->group_dim_types[s],
												   TYPECACHE_EQ_OPR_FINFO | TYPECACHE_HASH_PROC_FINFO);

			if (!OidIsValid(tc->eq_opr_finfo.fn_oid) || !OidIsValid(tc->hash_proc_finfo.fn_oid))
				return 0;
			ext->out_types[s] = sp->group_dim_types[s];
			ext->out_colls[s] = sp->group_dim_colls[s];
			get_typlenbyval(sp->group_dim_types[s], &ext->out_typlens[s], &ext->out_typbyvals[s]);
			ext->out_eq[s] = &tc->eq_opr_finfo;
			ext->out_hash[s] = &tc->hash_proc_finfo;
		}
	}
	for (int f = 0; f < sp->ndim_filters; f++)
	{
		const ScopeDimFilter *flt = &sp->dim_filters[f];

		if (flt->op == SDFLT_IN_SET)
			n_sets++;
		else if (flt->op == SDFLT_EQ_STR)
		{
			const char *s = strVal(list_nth(sp->dim_strs, flt->str_idx));
			const int64 code = sift_scope_dict_find(&sc->meta, s, (uint32) strlen(s));

			dx->str_code[f] = code >= 0 ? code : -1;
			dx->str_missing[f] = code < 0;
		}
	}
	sift_f2_scope_dim_sets_prepare(css, sp, sc, dx);
	if (ext != NULL)
	{
		expr_at = sp->key_given + sp->nlo + sp->nhi + n_sets;
		memset(done_out, 0, sizeof(done_out));
		for (int s = 0; s < sp->ngroup_dims; s++)
		{
			const int	jk = sp->group_dim_joins[s];
			const int	attr_idx = sp->group_dim_attrs[s] - 2;

			if (jk < 0 || !sp->dim_join_left[jk] || attr_idx < 0 || attr_idx >= SCOPE_DIM_GROUPS_MAX)
				continue;
			if (!done_out[jk][attr_idx])
			{
				Expr	   *ne = expr_at < list_length(exprs) ? (Expr *) list_nth(exprs, expr_at++) : NULL;

				done_out[jk][attr_idx] = true;
				if (ne != NULL)
				{
					bool		nn = false;
					Datum		nv = ExecEvalExprSwitchContext(ExecInitExpr(ne, &css->ss.ps),
																 css->ss.ps.ps_ExprContext, &nn);

					done_null[jk][attr_idx] = nn;
					done_val[jk][attr_idx] = nn ? (Datum) 0 : datumCopy(nv, ext->out_typbyvals[s], ext->out_typlens[s]);
				}
				else
					done_null[jk][attr_idx] = true;
			}
			ext->null_nulls[s] = done_null[jk][attr_idx];
			ext->null_vals[s] = done_val[jk][attr_idx];
		}
		for (int k = 0; k < sp->ndim_joins; k++)
			if (sp->dim_join_left[k] && ext->njoin_flt[k] > 0)
				ext->join_flt_null[k] = palloc0(ext->njoin_flt[k] * sizeof(bool));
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
			else if (tag == SCOPE_FCLAUSE_DIM_JOIN_FLT)
			{
				const int	jk = SCOPE_FCLAUSE_DIM_NEG(fc);
				const int	slot = SCOPE_FCLAUSE_DIM_IDX(fc);

				if (sp->dim_join_left[jk] && slot == next_flt[jk])
				{
					Expr	   *fe = expr_at < list_length(exprs) ? (Expr *) list_nth(exprs, expr_at++) : NULL;

					if (fe != NULL)
					{
						bool		fn = false;
						Datum		fd = ExecEvalExprSwitchContext(ExecInitExpr(fe, &css->ss.ps),
																	 css->ss.ps.ps_ExprContext, &fn);

						ext->join_flt_null[jk][slot] = (!fn && DatumGetBool(fd));
					}
					next_flt[jk]++;
				}
			}
		}
		if (!derived_dims_prepare(css, sp, ext))
			return 0;
	}
	dx->prepared = true;
	dx->ok = true;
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
	int			dim = sp->dim_join_dim[k];
	int64	   *fks;
	int			nfks = 0,
				u = 0;

	for (int f = 0; f < sp->ndim_filters && dim < 0; f++)
		if (sp->dim_filters[f].op == SDFLT_JOIN_KEYS && sp->dim_filters[f].ival == k)
			dim = sp->dim_filters[f].dim;
	for (int s = 0; s < sp->ngroup_dims && dim < 0; s++)
		if (sp->group_dim_joins[s] == k)
			dim = sp->group_dims[s];
	for (int j = 0; j < sp->naggs && dim < 0; j++)
		if ((sp->agg[j].fclause & SCOPE_FCLAUSE_DIM_TAG_MASK) == SCOPE_FCLAUSE_DIM_JOIN_FLT &&
			SCOPE_FCLAUSE_DIM_NEG(sp->agg[j].fclause) == k)
			dim = SCOPE_FCLAUSE_DIM_DIM(sp->agg[j].fclause);
	if (dim < 0)
	{
		if (sp->dim_join_check_dup[k])
			return false;
		ext->active_fks[k] = NULL;
		ext->n_active_fks[k] = 0;
		return true;
	}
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
		if (sp->use_rollup >= 0)
		{
			if ((uint32) sp->use_rollup >= cube->shape.nrollups)
				return false;
			sd = &cube->rollup[sp->use_rollup];
			nk = sd->nk;
			for (uint32 i = 0; i < nk; i++)
				if (cube->shape.rollup[sp->use_rollup].dim[i] == (uint8) dim)
					slot = (int) i;
		}
		if (slot < 0)
		{
			if ((uint32) dim >= cube->shape.ndims)
				return false;
			sd = &cube->dim[dim];
			nk = 1;
			slot = 0;
		}
		if (sd->overflow || slot < 0)
			return false;
		rsz = dim_prep_rec_size(&cube->shape, nk);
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
	ext->active_fks[k] = fks;
	ext->n_active_fks[k] = u;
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
