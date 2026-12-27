#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/f2_root_pg.h"

extern void						  sift_f2s3_ord_withhold_rs(PlannerInfo *root, RelOptInfo *rel);
extern void						  sift_f2s3_ord_pathlist_rs(PlannerInfo *root, RelOptInfo *rel);
static set_rel_pathlist_hook_type prev_pathlist_hook;
static void
ord_withhold_unmatched(PlannerInfo *root, Oid relid pg_attribute_unused(), RelOptInfo *rel)
{
	sift_f2s3_ord_withhold_rs(root, rel);
}
SIFT_REL_INFO_HOOK(ord_plan, ord_withhold_unmatched)
static void
ord_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (prev_pathlist_hook)
		prev_pathlist_hook(root, rel, rti, rte);
	if (SIFT_ROWCOMPARE_INDEX_QUALS)
		sift_f2s3_ord_pathlist_rs(root, rel);
}

void
sift_f2_ord_plan_init(void)
{
	ord_plan_install();
	prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = ord_pathlist;
}

static List *
cost_clauses_on(const IndexPath *path, int col)
{
	List *l = NIL;
	foreach_node(IndexClause, ic, path->indexclauses)
		if (ic->indexcol == col)
			l = lappend(l, ic->rinfo);
	return l;
}

static double
cost_prefix_sel(PlannerInfo *root, const IndexPath *path, const SiftColSchema *sc,
				const uint16 *leaves, int n)
{
	List *p = NIL, *cl;
	for (int i = 0; i < n && (cl = cost_clauses_on(path, sc->cols[leaves[i]].attno - 1)) != NIL;
		 i++)
		p = list_concat(p, cl);
	return p == NIL
			   ? 1.0
			   : clauselist_selectivity(root, p, path->indexinfo->rel->relid, JOIN_INNER, NULL);
}

typedef struct RootPlannerIndexes
{
	IndexOptInfo **indexes;
	PlannerGlobal *glob;
	int			   count;
} RootPlannerIndexes;

SiftStatus
f2r_planner_indexes(PlannerInfo *root, RelOptInfo *r, RootPlannerIndexes *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Oid			   cam = sift_catalog()->col_am;
		int			   n = list_length(r->indexlist), k = 0;
		IndexOptInfo **arr = n > 0 ? palloc_array(IndexOptInfo *, n) : NULL;
		foreach_node(IndexOptInfo, ii, r->indexlist)
			if (ii->relam == cam)
				arr[k++] = ii;
		out->indexes = arr;
		out->glob = root ? root->glob : NULL;
		out->count = k;
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_withhold_order(IndexOptInfo *ii, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Relation idx = ii->hypothetical ? NULL : index_open(ii->indexoid, NoLock);
		if (idx && sift_col_is_scope_journal(idx))
		{
			ii->amhasgettuple = false;
			ii->amhasgetbitmap = false;
			ii->sortopfamily = NULL;
		}
		else if (ii->sortopfamily && (!idx || !sift_f2_native_order_matches(idx)))
			ii->sortopfamily = NULL;
		if (idx)
			index_close(idx, NoLock);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootOrderedPaths
{
	Path		 **paths;
	RestrictInfo **restrictions;
	int			   npaths;
	int			   nrestrictions;
} RootOrderedPaths;

SiftStatus
f2r_ordered_paths(RelOptInfo *r, RootOrderedPaths *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Oid cam = sift_catalog()->col_am;
		int np = list_length(r->pathlist), nr = list_length(r->baserestrictinfo), kp = 0, kr = 0;
		Path		 **ps = np > 0 ? palloc_array(Path *, np) : NULL;
		RestrictInfo **rs = nr > 0 ? palloc_array(RestrictInfo *, nr) : NULL;
		foreach_ptr(Path, p, r->pathlist)
			if (IsA(p, IndexPath) && p->pathkeys && !p->param_info &&
				((const IndexPath *) p)->indexinfo->relam == cam)
				ps[kp++] = p;
		foreach_node(RestrictInfo, ri, r->baserestrictinfo)
			if (!ri->security_level && IsA(ri->clause, RowCompareExpr) &&
				ROWCMP_KIND((const RowCompareExpr *) ri->clause) != ROWCMP_EQ)
				rs[kr++] = ri;
		out->paths = ps;
		out->restrictions = rs;
		out->npaths = kp;
		out->nrestrictions = kr;
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootCompareShape
{
	int	 nargs;
	int	 nkeys;
	bool present;
} RootCompareShape;

void
f2r_compare_shape(const IndexPath *ip, RestrictInfo *ri, RootCompareShape *out)
{
	out->nargs = list_length(((const RowCompareExpr *) ri->clause)->largs);
	out->nkeys = ip->indexinfo->nkeycolumns;
	foreach_node(IndexClause, have, ip->indexclauses)
		if (have->rinfo == ri)
			out->present = true;
}

typedef struct RootCompareTypes
{
	Oid	 left_type;
	Oid	 right_type;
	bool matches;
} RootCompareTypes;

SiftStatus
f2r_compare_types(PlannerInfo *root, RelOptInfo *r, const IndexPath *ip, RestrictInfo *ri, int i,
				  RootCompareTypes *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		const RowCompareExpr *rc = (const RowCompareExpr *) ri->clause;
		int					  st;
		const Node			 *lf = sift_strip_relabel_const(list_nth(rc->largs, i)),
				   *rt = list_nth(rc->rargs, i);
		Oid opno = list_nth_oid(rc->opnos, i), fam = ip->indexinfo->opfamily[i], lo, ro;
		out->left_type = exprType(lf);
		out->right_type = exprType(rt);
		if (IsA(lf, Var) && ((const Var *) lf)->varno == r->relid &&
			!((const Var *) lf)->varlevelsup &&
			((const Var *) lf)->varattno == ip->indexinfo->indexkeys[i] &&
			!contain_volatile_functions((Node *) rt) &&
			!bms_is_member(r->relid, pull_varnos(root, (Node *) rt)) &&
			get_op_opfamily_strategy(opno, fam) != 0)
		{
			get_op_opfamily_properties(opno, fam, false, &st, &lo, &ro);
			out->matches = OidIsValid(get_opfamily_proc(fam, lo, ro, 1));
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_compare_path(PlannerInfo *root, const IndexPath *ip, RestrictInfo *ri, int count,
				 IndexPath **out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		RowCompareExpr *irc = copyObject((RowCompareExpr *) ri->clause);
		IndexClause	   *ic = makeNode(IndexClause);
		List		   *cols = NIL;
		irc->opfamilies = NIL;
		for (int k = 0; k < count; k++)
		{
			irc->opfamilies = lappend_oid(irc->opfamilies, ip->indexinfo->opfamily[k]);
			cols = lappend_int(cols, k);
		}
		ic->rinfo = ri;
		ic->indexquals = list_make1(make_simple_restrictinfo(root, (Expr *) irc));
		ic->lossy = true;
		ic->indexcols = cols;
		*out = create_index_path(root, ip->indexinfo, lappend(list_copy(ip->indexclauses), ic),
								 ip->indexorderbys, ip->indexorderbycols, ip->path.pathkeys,
								 ip->indexscandir, ip->path.pathtype == T_IndexOnlyScan, NULL,
								 1.0, false);
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_add_path(RelOptInfo *r, Path *path, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		add_path(r, path);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootCostInputs
{
	Relation	   irel;
	PlannerGlobal *glob;
	int			   ncols;
	int			   nkeys;
	int			   lead_col;
	int			   nclauses;
	int			   nrest;
	bool		   index_only;
	bool		   has_pathkeys;
	bool		   has_sortopfamily;
	bool		   has_epoch;
	uint32		   buffers;
	uint32		   max_vals;
	uint32		   max_comp;
	double		   random_page_cost;
	double		   cpu_operator_cost;
	double		   cpu_index_tuple_cost;
	double		   seq_page_cost;
	double		   index_pages;
	double		   f_time;
	double		   sel;
	double		   f_mark;
	double		   rel_tuples;
} RootCostInputs;

SiftStatus
f2r_cost_inputs(PlannerInfo *root, IndexPath *path, RootCostInputs *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		IndexOptInfo	 *index = path->indexinfo;
		Relation		  irel = index_open(index->indexoid, AccessShareLock);
		const SiftColRel *r = sift_col_plan_rel(irel);
		const SiftF2Rel	 *f = sift_f2_rel(irel);
		double			  ft = 1.0;
		int				  nr = 0;
		for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
			if (f->spec.time_cols[s] > 0)
				ft =
					Min(ft, cost_prefix_sel(root, path, r->schema,
											&(uint16){ (uint16) (f->spec.time_cols[s] - 1) }, 1));
		if (path->path.pathtype == T_IndexOnlyScan)
		{
			Bitmapset *used = NULL;
			pull_varattnos((Node *) index->rel->reltarget->exprs, index->rel->relid, &used);
			foreach_node(RestrictInfo, ri, index->rel->baserestrictinfo)
				pull_varattnos((Node *) ri->clause, index->rel->relid, &used);
			for (int k = 0; k < index->ncolumns; k++)
				nr +=
					index->indexkeys[k] && !cost_clauses_on(path, k) &&
					bms_is_member(index->indexkeys[k] - FirstLowInvalidHeapAttributeNumber, used);
		}

		out->irel = irel;
		out->glob = root ? root->glob : NULL;
		out->ncols = index->ncolumns;
		out->nkeys = f->nkey;
		out->lead_col = f->nkey > 0 ? r->schema->cols[f->key_cols[0]].attno - 1 : -1;
		out->nclauses = list_length(path->indexclauses);
		out->nrest = nr;
		out->index_only = path->path.pathtype == T_IndexOnlyScan;
		out->has_pathkeys = path->path.pathkeys != NIL;
		out->has_sortopfamily = index->sortopfamily != NULL;
		out->has_epoch = f->epoch_kind != SIFT_EPOCH_NONE;
		out->buffers = NBuffers;
		out->max_vals = sift_limit(point_values, SIFT_POINT_MAX_VALUES);
		out->max_comp = sift_limit(point_comp, SIFT_POINT_MAX_COMP);
		out->random_page_cost = random_page_cost;
		out->cpu_operator_cost = cpu_operator_cost;
		out->cpu_index_tuple_cost = cpu_index_tuple_cost;
		out->seq_page_cost = seq_page_cost;
		out->index_pages = (double) index->pages;
		out->f_time = ft;
		out->sel = sift_col_handed_sel(root, path, true);
		out->f_mark =
			f->nkey > 0 ? cost_prefix_sel(root, path, r->schema, f->key_cols, f->nkey) : 1.0;
		out->rel_tuples = index->rel->tuples;
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_correlation(PlannerInfo *root, IndexPath *path, double *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		IndexOptInfo		*index = path->indexinfo;
		const RangeTblEntry *rte = planner_rt_fetch(index->rel->relid, root);
		HeapTuple			 st =
			SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(rte->relid),
							Int16GetDatum(index->indexkeys[0]), BoolGetDatum(rte->inh));
		double		 lc = 0.0;
		AttStatsSlot sl;
		if (HeapTupleIsValid(st))
		{
			Oid op = get_opfamily_member(index->sortopfamily[0], index->opcintype[0],
										 index->opcintype[0], BTLessStrategyNumber);
			if (get_attstatsslot(&sl, st, STATISTIC_KIND_CORRELATION, op, ATTSTATSSLOT_NUMBERS))
			{
				if (sl.nnumbers == 1)
					lc = index->reverse_sort[0] ? -sl.numbers[0] : sl.numbers[0];
				free_attstatsslot(&sl);
			}
			ReleaseSysCache(st);
		}
		*out = lc;
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootColumnClauses
{
	RestrictInfo **clauses;
	int			   count;
	Oid			   expr_type;
	Oid			   family;
	double		   selectivity;
} RootColumnClauses;

SiftStatus
f2r_column_clauses(PlannerInfo *root, IndexPath *path, int col, RootColumnClauses *out,
				   SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		IndexOptInfo *index = path->indexinfo;
		List		 *clauses = cost_clauses_on(path, col);
		int			  n = list_length(clauses);
		if (n > 0)
		{
			out->clauses = palloc_array(RestrictInfo *, n);
			foreach_node(RestrictInfo, ri, clauses)
				out->clauses[out->count++] = ri;
			out->expr_type =
				exprType((Node *) list_nth_node(TargetEntry, index->indextlist, col)->expr);
			out->family = index->opfamily[col];
			out->selectivity =
				clauselist_selectivity(root, clauses, index->rel->relid, JOIN_INNER, NULL);
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootFilterClause
{
	int	   kind;
	int64  estimate;
	bool   equality;
	bool   is_const;
	bool   use_or;
	bool   nonnull;
	Node  *array;
	uint32 length;
} RootFilterClause;

SiftStatus
f2r_filter_clause(PlannerInfo *root, RestrictInfo *ri, Oid fam, RootFilterClause *out,
				  SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		const Expr *cl = ri->clause;
		if (IsA(cl, ScalarArrayOpExpr))
		{
			const ScalarArrayOpExpr *op = (const ScalarArrayOpExpr *) cl;
			Node					*arr = lsecond(op->args);
			out->kind = 3;
			out->array = arr;
			out->equality = get_op_opfamily_strategy(op->opno, fam) == BTEqualStrategyNumber;
			out->is_const = IsA(arr, Const);
			out->use_or = op->useOr;
			if (out->is_const)
			{
				out->nonnull = !((const Const *) arr)->constisnull;
				out->length = sift_agg_const_array_len(arr);
			}
			out->estimate = estimate_array_length(root, arr);
		}
		else if (IsA(cl, NullTest))
			out->kind = 1;
		else if (IsA(cl, OpExpr))
		{
			out->kind = 2;
			out->equality = get_op_opfamily_strategy(((const OpExpr *) cl)->opno, fam) ==
							BTEqualStrategyNumber;
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

static List *
cost_items(void *const *items, int count)
{
	List *result = NIL;

	for (int j = 0; j < count; j++)
		result = lappend(result, items[j]);
	return result;
}

SiftStatus
f2r_in_lists_cost(IndexPath *path, void *const *items, int count, double *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		IndexOptInfo *index = path->indexinfo;
		List *l = cost_items(items, count);
		*out = sift_agg_in_lists_cost(index, l);
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_num_groups(PlannerInfo *root, IndexPath *path, void *const *items, int count, double *out,
			   SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		IndexOptInfo *index = path->indexinfo;
		List *l = cost_items(items, count);
		*out = estimate_num_groups(root, l, Max(index->rel->tuples, 1.0), NULL, NULL);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootCardRange
{
	bool  has_range;
	int64 min_value;
	int64 max_value;
} RootCardRange;

SiftStatus
f2r_card_range(IndexPath *path, Relation irel, RootCardRange *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		IndexOptInfo			*index = path->indexinfo;
		const SiftCardStatsView *vw =
			index->hypothetical ? NULL : sift_agg_rel_card_view(index->indexoid, false);
		const SiftColCardStats *cs =
			vw ? sift_card_col(vw, sift_f2_rel(irel)->key_cols[0]) : NULL;
		if (cs && (cs->flags & SIFT_CSTAT_HAS_RANGE))
		{
			out->has_range = true;
			out->min_value = cs->min_i64;
			out->max_value = cs->max_i64;
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootArrayValues
{
	double length;
	bool   fits;
	int	   count;
} RootArrayValues;

SiftStatus
f2r_array_values(const Const *constant, int64 *values, int capacity, RootArrayValues *out,
				 SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		ArrayType *at = DatumGetArrayTypeP(constant->constvalue);
		Oid		   et = ARR_ELEMTYPE(at);
		out->length = sift_agg_const_array_len((const Node *) constant);
		if (ord_key_type(et))
		{
			int16  el;
			bool   eb, *nulls;
			char   ea;
			Datum *elems;
			int	   ne;
			get_typlenbyvalalign(et, &el, &eb, &ea);
			deconstruct_array(at, et, el, eb, ea, &elems, &nulls, &ne);
			if (ne <= capacity)
			{
				for (int i = 0; i < ne; i++)
					if (!nulls[i])
						values[out->count++] = ord_value(et, elems[i]);
				out->fits = true;
			}
			pfree(elems);
			pfree(nulls);
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootPointClause
{
	int	   col;
	bool   deterministic;
	Node  *expr;
	Oid	   expr_type;
	uint32 values;
} RootPointClause;

SiftStatus
f2r_point_clause(IndexPath *path, int pos, RootPointClause *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		IndexOptInfo	  *index = path->indexinfo;
		const IndexClause *ic = list_nth_node(IndexClause, path->indexclauses, pos);
		Node *expr = (Node *) list_nth_node(TargetEntry, index->indextlist, ic->indexcol)->expr;
		const Node *cl = (const Node *) ic->rinfo->clause;
		Oid			ec = exprCollation(expr);
		out->col = ic->indexcol;
		out->deterministic = !OidIsValid(ec) || get_collation_isdeterministic(ec);
		out->expr = expr;
		out->expr_type = exprType(expr);
		if (IsA(cl, OpExpr) && get_oprrest(((const OpExpr *) cl)->opno) == F_EQSEL)
			out->values = 1;
		else if (IsA(cl, ScalarArrayOpExpr))
		{
			const ScalarArrayOpExpr *op = (const ScalarArrayOpExpr *) cl;
			if (op->useOr && get_oprrest(op->opno) == F_EQSEL)
				out->values = sift_agg_const_array_len(lsecond(op->args));
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

double
f2r_pages_fetched(PlannerInfo *root, IndexPath *path, double pages, double index_pages)
{
	return index_pages_fetched(pages, Max(path->indexinfo->pages, 1), index_pages, root);
}

void
f2r_cost_visit(void)
{
	sift_phase_visit(sift_resource_id(core_cache_point, amcostestimate_visits, count));
}
