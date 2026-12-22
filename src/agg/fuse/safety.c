/*
 * agg/fuse/safety.c - plan-time and execution-time raising proofs for SiftAggFuse (agg/fuse/keys.h, agg/fuse/fuse.h).
 */
#include "postgres.h"

#include <math.h>

#include "access/relation.h"
#include "access/transam.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "nodes/plannodes.h"
#include "optimizer/clauses.h"
#include "parser/parsetree.h"
#include "tcop/pquery.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/call_raises.h"
#include "agg/ext.h"
#include "agg/expr/pg.h"
#include "agg/fuse/keys.h"
#include "agg/fuse/safety_int.h"
#include "agg/int_bounds.h"
#include "agg/safety.h"
#include "agg/scan_src.h"
#include "agg/sort_raises.h"
#include "agg/vexpr.h"
#include "col/api/rel.h"

static bool
expr_may_raise(PlannerInfo *root, const Node *n)
{
	return sift_agg_fuse_expr_may_raise(root, n);
}

static bool
safe_pct_directarg(const Aggref *a)
{
	const Const *c;
	double		v;

	if (list_length(a->aggdirectargs) != 1)
		return false;
	c = linitial(a->aggdirectargs);
	if (!IsA(c, Const) || c->constisnull || c->consttype != FLOAT8OID)
		return false;
	v = DatumGetFloat8(c->constvalue);
	return isfinite(v) && v >= 0.0 && v <= 1.0;
}

static bool
test_quals_may_raise(PlannerInfo *root, const List *test_quals)
{
	foreach_ptr(List, tq, test_quals)
	{
		foreach_ptr(List, quals, (const List *) linitial(tq))
			foreach_ptr(Node, q, quals)
				if (sift_agg_fuse_virtual_expr_may_raise(root, IsA(q, List) ? linitial((List *) q) : q))
					return true;
		if (sift_agg_fuse_expr_may_raise(root, (const Node *) lsecond(tq)))
			return true;
		foreach_ptr(List, arms, (const List *) lthird(tq))
			foreach_ptr(Node, q, arms)
				if (sift_agg_fuse_virtual_expr_may_raise(root, IsA(q, List) ? linitial((List *) q) : q))
					return true;
	}
	return false;
}

static bool
gen_agg_raises(PlannerInfo *root, const Aggref *a, bool real_vars)
{
	if (real_vars ?
		(expr_may_raise(root, (const Node *) a->args) ||
		 expr_may_raise(root, (const Node *) a->aggdirectargs) ||
		 expr_may_raise(root, (const Node *) a->aggfilter)) :
		(sift_agg_fuse_virtual_expr_may_raise(root, (const Node *) a->args) ||
		 sift_agg_fuse_virtual_expr_may_raise(root, (const Node *) a->aggdirectargs) ||
		 sift_agg_fuse_virtual_expr_may_raise(root, (const Node *) a->aggfilter)) ||
		agg_sort_raises(a->aggorder, a->args) || agg_sort_raises(a->aggdistinct, a->args))
		return true;
	if (a->aggfnoid == F_STRING_AGG_TEXT_TEXT || a->aggfnoid == F_STRING_AGG_BYTEA_BYTEA)
		return false;
	if ((a->aggfnoid == F_PERCENTILE_CONT_FLOAT8_FLOAT8 || a->aggfnoid == F_PERCENTILE_DISC_FLOAT8_ANYELEMENT) &&
		a->aggkind == AGGKIND_ORDERED_SET && safe_pct_directarg(a))
		return false;
	return agg_aggref_raises(a);
}

static bool
spec_exprs_ok(PlannerInfo *root, const SiftAggSpec *spec, bool *date_range_raises)
{
	const SiftAggExt *x = spec->ext;
	const bool	use_written = root != NULL && spec->gen_written != NIL;

	if (date_range_raises != NULL)
		*date_range_raises = false;
	if (sift_agg_fuse_virtual_expr_may_raise(root, (const Node *) spec->vqual) ||
		sift_agg_fuse_virtual_expr_may_raise(root, (const Node *) spec->filter) ||
		sift_agg_fuse_virtual_expr_may_raise(root, (const Node *) spec->indexqual) || spec->affine)
		return false;
	for (int b = 0; b < spec->nbins; b++)
	{
		if (spec->bin[b].status != SDB_OK)
			return false;
		if (date_range_raises != NULL)
			*date_range_raises = true;
	}
	for (int k = 0; k < spec->nderive; k++)
		if (spec->derive[k].kind == SVD_ARITH || spec->derive[k].kind == SVD_NUM_EXPR)
			return false;
	foreach_ptr(List, item, spec->pgexpr)
	{
		if (linitial(item) != NULL && agg_planned_virtual_expr_may_raise_opt(root, linitial(item), true))
			return false;
		if (date_range_raises != NULL && sift_agg_fuse_virtual_expr_may_raise(root, linitial(item)))
			*date_range_raises = true;
	}
	foreach_node(Aggref, a, use_written ? spec->gen_written : spec->genref)
		if (gen_agg_raises(root, a, use_written))
			return false;
	if (x == NULL)
		return true;
	if (sift_agg_fuse_virtual_expr_may_raise(root, (const Node *) x->kexpr) ||
		sift_agg_fuse_virtual_expr_may_raise(root, (const Node *) x->jexpr) ||
		sift_agg_fuse_virtual_expr_may_raise(root, (const Node *) x->resid) ||
		(x->series.lo > 0 && x->series.step == 0))
		return false;
	for (int d = 0; d < x->ndims; d++)
		if (sift_agg_fuse_virtual_expr_may_raise(root, (const Node *) x->on[d]))
			return false;
	if (!x->unnest)
		return true;
	foreach_ptr(Node, q, x->elem_where)
		if (sift_agg_fuse_virtual_expr_may_raise(root, IsA(q, List) ? linitial((List *) q) : q))
			return false;
	return !sift_agg_fuse_virtual_expr_may_raise(root, (const Node *) x->where) &&
		!expr_may_raise(root, (const Node *) x->heap_where) &&
		!sift_agg_fuse_virtual_expr_may_raise(root, (const Node *) x->late_where) &&
		!test_quals_may_raise(root, x->test_quals) &&
		!expr_may_raise(root, (const Node *) x->elem_array) &&
		!expr_may_raise(root, (const Node *) x->stream_arrays);
}

bool
sift_agg_fuse_plan_ok(PlannerInfo *root, const SiftAggSpec *spec, bool *date_range_raises)
{
	return spec_exprs_ok(root, spec, date_range_raises);
}

static bool
col_cast_ok(const SiftAggCol *c, Bitmapset **f8_paths)
{
	if (c->jint)
		return false;
	if (c->jmember > 0)
	{
		if (c->typid == TEXTOID || c->typid == JSONBOID || c->jtype)
			return !c->jsonb_cast;
		if (c->typid != FLOAT8OID || c->jleaf <= 0)
			return false;
		*f8_paths = bms_add_member(*f8_paths, c->jleaf - 1);
		return true;
	}
	if (c->jleaf > 0 && !c->jtype && c->typid != TEXTOID && c->typid != JSONBOID)
	{
		if (c->typid != FLOAT8OID)
			return false;
		*f8_paths = bms_add_member(*f8_paths, c->jleaf - 1);
	}
	return true;
}

static bool
elem_cast_ok(const SiftAggXElem *el, Bitmapset **exact_paths, Bitmapset **f8_paths, bool *needs_uncond)
{
	const int	vleaf = el->fn == SAGG_E_EACH && el->ncols > 1 ? el->col_leaf[1] : el->group_leaf;

	if (el->fn == SAGG_E_UNNEST || el->fn == SAGG_E_PATH || el->fn == SAGG_E_ELEMS_INT)
		return true;
	if (el->group_leaf < 0)
		return false;
	if (el->vread >= SAGG_V_CAST && el->vread != SAGG_V_NUMBER)
	{
		if (el->vread == SAGG_V_CAST && vleaf >= 0)
			*f8_paths = bms_add_member(*f8_paths, vleaf);
		else
			*needs_uncond = true;
	}
	*exact_paths = bms_add_member(*exact_paths, el->group_leaf);
	if ((el->fn == SAGG_E_RECORDSET || el->fn == SAGG_E_MEMBERS || el->fn == SAGG_E_EACH))
		for (int c = 0; c < el->ncols; c++)
			if (!el->col_kind[c] && el->col_leaf[c] >= 0 && el->col_type[c] != TEXTOID && el->col_type[c] != JSONBOID)
			{
				*exact_paths = bms_add_member(*exact_paths, el->col_leaf[c]);
				if ((el->fn == SAGG_E_RECORDSET || (el->fn == SAGG_E_EACH && el->vread == SAGG_V_TEXT)) && el->col_type[c] == FLOAT8OID)
					*f8_paths = bms_add_member(*f8_paths, el->col_leaf[c]);
			}
	return true;
}

static bool
agg_overflow_risk(const SiftAggCall *a)
{
	const SiftAggKind base = sift_agg_kind_base(a->kind);

	return sift_agg_folds_overflow(a) ||
		(a->arg.typid == NUMERICOID &&
		 (base == SAGG_SUM || base == SAGG_AVG || (a->kind >= SAGG_STDDEV_POP && a->kind <= SAGG_VAR_SAMP)));
}

static bool
agg_bounded_f8(const SiftAggSpec *spec, const SiftAggCall *a, const Bitmapset *f8_paths)
{
	if (a->arg.typid != FLOAT8OID || f8_paths == NULL || a->nxcols > 0 || a->arg2.typid != InvalidOid)
		return false;
	if (a->arg.jleaf > 0)
		return bms_is_member(a->arg.jleaf - 1, f8_paths);
	if (a->arg.src == SAGG_SRC_ELEM && spec->ext != NULL && spec->ext->unnest)
	{
		const SiftAggXElem *el = &spec->ext->elem;
		const int	vleaf = el->fn == SAGG_E_RECORDSET && a->arg.slot < el->ncols &&
			!el->col_kind[a->arg.slot] && el->col_type[a->arg.slot] == FLOAT8OID ? el->col_leaf[a->arg.slot] :
			el->fn == SAGG_E_EACH && el->ncols > 1 ? el->col_leaf[1] : el->group_leaf;

		return vleaf >= 0 &&
			(el->fn == SAGG_E_RECORDSET || el->vread == SAGG_V_CAST ||
			 (el->fn == SAGG_E_EACH && el->vread == SAGG_V_TEXT && el->ncols > 1 && el->col_type[1] == FLOAT8OID)) &&
			bms_is_member(vleaf, f8_paths);
	}
	return false;
}

static bool
spec_has_agg_overflow(const SiftAggSpec *spec)
{
	for (int j = 0; j < spec->naggs; j++)
		if (agg_overflow_risk(&spec->agg[j]))
			return true;
	return false;
}

static bool
spec_cols_cast_ok(const SiftAggSpec *spec, Bitmapset **f8_paths)
{
	bool		ok = true;

	for (int i = 0; i < spec->nkeys && ok; i++)
		ok = col_cast_ok(&spec->key[i], f8_paths);
	for (int j = 0; j < spec->naggs && ok; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		ok = col_cast_ok(&a->arg, f8_paths) && col_cast_ok(&a->arg2, f8_paths);
		for (int c = 0; c < a->nxcols && ok; c++)
			ok = col_cast_ok(&a->xcol[c], f8_paths);
	}
	for (int i = 0; i < spec->nfcols && ok; i++)
		ok = col_cast_ok(&spec->fcol[i], f8_paths);
	for (int k = 0; k < spec->nderive && ok; k++)
	{
		const SiftAggDerive *d = &spec->derive[k];

		if (d->kind == SVD_PG_EXPR)
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(spec, d, &it);
			for (int c = 0; c < it.nin && ok; c++)
				if (it.col[c].src == SAGG_SRC_ATTR && sift_agg_vatt_is_json(it.col[c].attno))
				{
					const SiftAggCol vc = sift_agg_spec_vatt_col(spec, it.col[c].attno, it.col[c].typid, it.col[c].scale);

					ok = col_cast_ok(&vc, f8_paths);
				}
		}
		else
		{
			ok = col_cast_ok(&d->src, f8_paths);
			for (int c = 0; c < d->ncond && ok; c++)
				ok = col_cast_ok(&d->cond[c], f8_paths);
		}
	}
	return ok;
}

bool
sift_agg_group_order_may_raise(const SiftAggSpec *spec)
{
	if (spec->nord <= 0)
		return false;
	if (sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) spec->ord_expr))
		return true;
	for (int i = 0; i < spec->nord; i++)
	{
		const int	pos = spec->ord[i].pos;
		const Node *ex = i < list_length(spec->ord_expr) ? (const Node *) list_nth(spec->ord_expr, i) : NULL;
		const Oid	typid = ex != NULL ? exprType(ex) :
			(pos >= 0 && pos < spec->nkeys ? spec->key[pos].typid : InvalidOid);
		const Oid	op = spec->ord[i].sortop;
		Oid			fn;

		if (!OidIsValid(op) || op >= FirstNormalObjectId ||
			!OidIsValid(fn = get_opcode(op)) || fn >= FirstNormalObjectId ||
			!OidIsValid(typid) || agg_type_user_compared(typid))
			return true;
	}
	return false;
}

static bool
spec_may_raise(const SiftAggSpec *spec, uint8 target_raise_mask, bool unnest_covered, bool *skip_kids)
{
	Bitmapset  *f8_paths = NULL;
	bool		dr = false;
	uint8		mask = 0;

	if (skip_kids != NULL)
		*skip_kids = spec->ext == NULL;
	if (spec->may_raise || !spec_exprs_ok(NULL, spec, &dr) || sift_agg_group_order_may_raise(spec) ||
		spec->topk != 0 || spec->ntopk > 0 || spec->topk_count != NIL || spec->skip != NULL ||
		spec->rows || spec->prune != NULL || spec->prune_array != NULL || spec->prune_opt != NIL ||
		OidIsValid(spec->text_indexoid) ||
		!spec_cols_cast_ok(spec, &f8_paths) || f8_paths != NULL ||
		(spec->ext != NULL && spec->ext->unnest && !unnest_covered))
		return (bms_free(f8_paths), true);
	if (spec->date_range_raises || dr)
		mask |= FUSE_RAISE_DATE;
	if (spec_has_agg_overflow(spec))
		mask |= FUSE_RAISE_OVF;
	return (mask & ~target_raise_mask) != 0;
}

bool
sift_agg_fuse_spec_may_raise(const SiftAggSpec *spec, uint8 target_raise_mask, bool *skip_kids)
{
	return spec_may_raise(spec, target_raise_mask, false, skip_kids);
}

static bool
probe_recordset_safe(const SiftAggSpec *keys, const SiftAggScanSrc *fact)
{
	const SiftAggExt *x = keys->ext;
	const SiftAggExt *outer = fact->spec->ext;
	const SiftAggXElem *el = &x->elem;
	const SiftAggXElem *covered = &outer->elem;
	Relation host = fact->index != NULL ? fact->index : fact->heap;
	Bitmapset *paths;
	bool safe;

	if (keys->nparts != 0 || keys->relid != RelationGetRelid(host) || keys->is_table != (fact->index == NULL) ||
		el->fn != SAGG_E_RECORDSET || covered->fn != el->fn || el->attno != covered->attno ||
		el->group_leaf < 0 || el->group_leaf != covered->group_leaf || el->ncols != covered->ncols ||
		el->left != covered->left || el->semi != covered->semi ||
		(el->key == NULL) != (covered->key == NULL) || (el->key != NULL && strcmp(el->key, covered->key) != 0) ||
		x->ntests != 0 || x->nstreams != 0 || fact->ops->jsonb->recordset_exact == NULL ||
		!equal(x->elem_names, outer->elem_names))
		return false;
	for (int c = 0; c < el->ncols; c++)
		if (el->col_leaf[c] < 0 || el->col_leaf[c] != covered->col_leaf[c] ||
			el->col_type[c] != covered->col_type[c] || el->col_kind[c] != covered->col_kind[c] ||
			el->col_valid_type[c] != covered->col_valid_type[c])
			return false;

	/* The arm can prune rows before unnest, so the proof includes the entire probe source. */
	paths = bms_make_singleton(el->group_leaf);
	for (int c = 0; c < el->ncols; c++)
		paths = bms_add_member(paths, el->col_leaf[c]);
	safe = fact->ops->jsonb->recordset_exact(host, keys->is_table, el->group_leaf, paths);
	bms_free(paths);
	return safe;
}

bool
sift_agg_fuse_probe_spec_may_raise(const SiftAggSpec *spec, const SiftAggScanSrc *fact)
{
	const SiftAggExt *x = spec->ext;
	Bitmapset *f8_paths = NULL;

	if (spec_may_raise(spec, 0, fact != NULL, NULL))
		return true;
	if (x == NULL)
		return false;
	if (x->key_raises || x->jexpr_row || x->late_joined || x->test_inits != NIL ||
		sift_agg_fuse_expr_may_raise(NULL, (const Node *) x->first_quals) ||
		sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) x->late_probe))
		return true;
	for (int c = 0; c < x->nrcol; c++)
		if (!col_cast_ok(&x->rcol[c], &f8_paths) || f8_paths != NULL)
			return (bms_free(f8_paths), true);
	if (x->unnest &&
		!((spec->fuse_paths_flags & SIFT_FUSE_PATHS_DONE) != 0 &&
		  (spec->fuse_paths_flags & SIFT_FUSE_PATHS_EXACT_OK) != 0 &&
		  (spec->fuse_paths_flags & (SIFT_FUSE_PATHS_FAIL | SIFT_FUSE_PATHS_UNNEST_RAISE)) == 0) &&
		!probe_recordset_safe(spec, fact))
		return true;
	return false;
}

static void
collect_init_plans(const Plan *p, List **inits)
{
	if (p == NULL)
		return;
	foreach_ptr(SubPlan, sp, p->initPlan)
		if (sp->parParam == NIL && sp->args == NIL)
			*inits = lappend(*inits, sp);
	collect_init_plans(p->lefttree, inits);
	if (!IsA(p, NestLoop))
		collect_init_plans(p->righttree, inits);
	if (IsA(p, SubqueryScan))
		collect_init_plans(((const SubqueryScan *) p)->subplan, inits);
	else if (IsA(p, Append))
		foreach_ptr(Plan, c, ((const Append *) p)->appendplans)
			collect_init_plans(c, inits);
	else if (IsA(p, MergeAppend))
		foreach_ptr(Plan, c, ((const MergeAppend *) p)->mergeplans)
			collect_init_plans(c, inits);
	else if (IsA(p, CustomScan))
		foreach_ptr(Plan, c, ((const CustomScan *) p)->custom_plans)
			collect_init_plans(c, inits);
}

bool
sift_agg_fuse_const_params(EState *estate, const Plan *arm_plan)
{
	const PlannedStmt *planned = estate != NULL ? estate->es_plannedstmt : NULL;
	PlanRaiseWalk w = {.estate = estate,.planned = planned};
	List	   *inits = NIL;
	Bitmapset  *const_params = NULL;
	bool		changed = true,
				ok;

	if (arm_plan == NULL || arm_plan->extParam == NULL)
		return true;
	if (planned == NULL || !sift_agg_fuse_plan_exec_unconditional(&w, planned->planTree, arm_plan, 0, false))
		return (bms_free(w.visiting), false);
	bms_free(w.visiting);
	collect_init_plans(planned->planTree, &inits);
	while (changed)
	{
		changed = false;
		foreach_ptr(SubPlan, sp, inits)
		{
			const Plan *sub = sp->plan_id >= 1 && sp->plan_id <= list_length(planned->subplans) ?
				list_nth(planned->subplans, sp->plan_id - 1) : NULL;

			if (sub == NULL || (sub->extParam != NULL && !bms_is_subset(sub->extParam, const_params)))
				continue;
			foreach_int(pid, sp->setParam)
				if (!bms_is_member(pid, const_params))
				{
					const_params = bms_add_member(const_params, pid);
					changed = true;
				}
		}
	}
	ok = bms_is_subset(arm_plan->extParam, const_params);
	bms_free(const_params);
	list_free(inits);
	return ok;
}

bool
sift_agg_fuse_cursor_exec(const EState *estate, int eflags)
{
	if (agg_eflags_rescannable(eflags) ||
		(estate != NULL && agg_eflags_rescannable(estate->es_top_eflags)))
		return true;
	return PortalIsValid(ActivePortal) &&
		(estate == NULL || (ActivePortal->queryDesc != NULL && ActivePortal->queryDesc->estate == estate)) &&
		(ActivePortal->commandTag == CMDTAG_DECLARE_CURSOR ||
		 (ActivePortal->name != NULL && ActivePortal->name[0] != '\0') ||
		 (ActivePortal->cursorOptions & (CURSOR_OPT_SCROLL | CURSOR_OPT_HOLD |
										 CURSOR_OPT_FAST_PLAN | CURSOR_OPT_BINARY)) != 0);
}

static void
check_source_path_bounds(const SiftAggSpec *spec, const SiftStoreOps *ops, Relation host, bool is_table,
						 const Bitmapset *f8_paths, const Bitmapset *exact_paths, bool col_f8,
						 bool *ok, bool *f8_bounded, bool *exact_ok, bool *unnest_raise, bool *other_raise)
{
	/* Share one memoized snapshot across float8_paths_bounded and paths_exact when called outside planning. */
	const bool	col_plan = sift_col_plan_begin();

	PG_TRY();
	{
		if (f8_paths != NULL)
		{
			if (ops->jsonb != NULL && ops->jsonb->float8_paths_bounded != NULL)
			{
				if (!ops->jsonb->float8_paths_bounded(host, is_table, f8_paths, 0x1p400))
				{
					*f8_bounded = false;
					if (spec->ext == NULL || !spec->ext->unnest)
						*ok = false;
					else
						*unnest_raise = true;
				}
			}
			else
			{
				*f8_bounded = false;
				if (!col_f8 && spec->ext != NULL && spec->ext->unnest)
					*unnest_raise = true;
				else
					*other_raise = true;
			}
		}
		if (*ok && exact_paths != NULL)
		{
			if (!*f8_bounded && *unnest_raise)
				*exact_ok = false;
			else if (ops->jsonb == NULL || ops->jsonb->paths_exact == NULL ||
					 !ops->jsonb->paths_exact(host, is_table, exact_paths))
			{
				*exact_ok = false;
				*unnest_raise = true;
			}
		}
	}
	PG_FINALLY();
	{
		sift_col_plan_end(col_plan);
	}
	PG_END_TRY();
}

void
sift_agg_fuse_plan_paths(SiftAggSpec *spec)
{
	Bitmapset  *f8_paths = NULL,
			   *exact_paths = NULL;
	bool		ok = true,
				col_f8 = false,
				f8_bounded = true,
				exact_ok = true,
				unnest_raise = false,
				other_raise = false;
	const Oid	relid = spec->relid;
	const SiftStoreOps *ops;
	Relation	host;
	uint8		flags = SIFT_FUSE_PATHS_DONE;

	spec->fuse_paths_flags = 0;
	if (spec->nparts > 0 || !OidIsValid(relid))
		return;
	ops = sift_store_ops_for_oid(relid, spec->is_table);
	if (ops == NULL)
		return;
	ok = spec_cols_cast_ok(spec, &f8_paths);
	col_f8 = (f8_paths != NULL);
	if (ok && spec->ext != NULL && spec->ext->unnest)
	{
		ok = elem_cast_ok(&spec->ext->elem, &exact_paths, &f8_paths, &unnest_raise);
		for (int s = 0; s < spec->ext->nstreams && ok; s++)
			ok = elem_cast_ok(&spec->ext->streams[s], &exact_paths, &f8_paths, &unnest_raise);
	}
	if (ok && (f8_paths != NULL || exact_paths != NULL))
	{
		host = relation_open(relid, AccessShareLock);
		if (ops->jsonb != NULL && ops->jsonb->paths_plan_cheap != NULL &&
			!ops->jsonb->paths_plan_cheap(host, spec->is_table))
		{
			relation_close(host, AccessShareLock);
			bms_free(f8_paths);
			bms_free(exact_paths);
			return;
		}
		check_source_path_bounds(spec, ops, host, spec->is_table, f8_paths, exact_paths, col_f8,
								 &ok, &f8_bounded, &exact_ok, &unnest_raise, &other_raise);
		relation_close(host, AccessShareLock);
	}
	if (!ok)
		flags |= SIFT_FUSE_PATHS_FAIL;
	if (f8_bounded)
		flags |= SIFT_FUSE_PATHS_F8_BOUNDED;
	if (exact_ok)
		flags |= SIFT_FUSE_PATHS_EXACT_OK;
	if (unnest_raise)
		flags |= SIFT_FUSE_PATHS_UNNEST_RAISE;
	if (other_raise)
		flags |= SIFT_FUSE_PATHS_OTHER_RAISE;
	spec->fuse_paths_flags = flags;
	bms_free(f8_paths);
	bms_free(exact_paths);
}

bool
sift_agg_fuse_arm_ok(const SiftAggSpec *spec, const SiftAggScanSrc *sources, int nsources,
					 PlanState *arm, int eflags, uint8 *raise_mask_out)
{
	EState	   *estate = arm->state;
	const Plan *arm_plan = arm->plan;
	const PlannedStmt *planned = estate != NULL ? estate->es_plannedstmt : NULL;
	PlanRaiseWalk w = {.estate = estate,.planned = planned,
		.sub_memo = planned != NULL && planned->subplans != NIL ? palloc0(list_length(planned->subplans)) : NULL};
	Bitmapset  *f8_paths = NULL,
			   *exact_paths = NULL;
	bool		ok = true,
				other_raise = false,
				unnest_raise = false,
				col_f8 = false,
				f8_bounded = true,
				exact_ok = true;
	uint8		raise_mask = spec->date_range_raises ? FUSE_RAISE_DATE : 0;

	if (spec->may_raise || sift_agg_fuse_session_dependent(arm) || expr_may_raise(NULL, (const Node *) spec->vqual) ||
		expr_may_raise(NULL, (const Node *) spec->filter) ||
		expr_may_raise(NULL, (const Node *) spec->indexqual))
	{
		if (w.sub_memo != NULL)
			pfree(w.sub_memo);
		return false;
	}
	if (IsA(arm_plan, CustomScan) && spec->ext != NULL)
		foreach_ptr(Plan, cp, ((const CustomScan *) arm_plan)->custom_plans)
			if (sift_agg_fuse_plan_may_raise(&w, cp, 0))
				other_raise = true;
	if (sift_agg_group_order_may_raise(spec))
		other_raise = true;
	if ((spec->fuse_paths_flags & SIFT_FUSE_PATHS_DONE) != 0)
	{
		ok = (spec->fuse_paths_flags & SIFT_FUSE_PATHS_FAIL) == 0;
		f8_bounded = (spec->fuse_paths_flags & SIFT_FUSE_PATHS_F8_BOUNDED) != 0;
		exact_ok = (spec->fuse_paths_flags & SIFT_FUSE_PATHS_EXACT_OK) != 0;
		unnest_raise = (spec->fuse_paths_flags & SIFT_FUSE_PATHS_UNNEST_RAISE) != 0;
		other_raise |= (spec->fuse_paths_flags & SIFT_FUSE_PATHS_OTHER_RAISE) != 0;
	}
	else
	{
		ok = spec_cols_cast_ok(spec, &f8_paths);
		col_f8 = (f8_paths != NULL);
		if (ok && spec->ext != NULL && spec->ext->unnest)
		{
			ok = elem_cast_ok(&spec->ext->elem, &exact_paths, &f8_paths, &unnest_raise);
			for (int s = 0; s < spec->ext->nstreams && ok; s++)
				ok = elem_cast_ok(&spec->ext->streams[s], &exact_paths, &f8_paths, &unnest_raise);
		}
		for (int k = 0; k < nsources && ok; k++)
		{
			const SiftAggScanSrc *s = &sources[k];
			Relation	host = s->index != NULL ? s->index : s->heap;
			const bool	is_table = s->index == NULL;

			check_source_path_bounds(spec, s->ops, host, is_table, f8_paths, exact_paths, col_f8,
									 &ok, &f8_bounded, &exact_ok, &unnest_raise, &other_raise);
		}
	}
	if (ok && f8_bounded && exact_ok && f8_paths == NULL && (spec->fuse_paths_flags & SIFT_FUSE_PATHS_DONE) != 0)
	{
		bool		need_f8 = false;

		for (int j = 0; j < spec->naggs; j++)
			if (agg_overflow_risk(&spec->agg[j]))
				need_f8 = true;
		if (need_f8)
		{
			bool		unused = false;
			Bitmapset  *tmp_exact = NULL;

			spec_cols_cast_ok(spec, &f8_paths);
			if (spec->ext != NULL && spec->ext->unnest)
			{
				elem_cast_ok(&spec->ext->elem, &tmp_exact, &f8_paths, &unused);
				for (int s = 0; s < spec->ext->nstreams; s++)
					elem_cast_ok(&spec->ext->streams[s], &tmp_exact, &f8_paths, &unused);
				bms_free(tmp_exact);
			}
		}
	}
	for (int j = 0; j < spec->naggs && ok; j++)
		if (agg_overflow_risk(&spec->agg[j]) && !(f8_bounded && exact_ok && agg_bounded_f8(spec, &spec->agg[j], f8_paths)))
			raise_mask |= FUSE_RAISE_OVF;
	if (spec->ext != NULL && spec->ext->unnest &&
		sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) spec->ext->late_probe) &&
		(!exact_ok || !f8_bounded || unnest_raise || other_raise))
		unnest_raise = true;
	if (unnest_raise)
		raise_mask |= FUSE_RAISE_UNNEST;
	if (other_raise)
		raise_mask |= FUSE_RAISE_OTHER;
	if (ok && raise_mask != 0)
	{
		w.target_mask = raise_mask;
		ok = planned != NULL &&
			!sift_agg_fuse_cursor_exec(estate, eflags) &&
			sift_agg_fuse_plan_exec_unconditional(&w, planned->planTree, arm_plan, raise_mask, true);
	}
	if (raise_mask_out != NULL)
		*raise_mask_out = raise_mask;
	if (w.sub_memo != NULL)
		pfree(w.sub_memo);
	bms_free(w.visiting);
	bms_free(f8_paths);
	bms_free(exact_paths);
	return ok;
}
