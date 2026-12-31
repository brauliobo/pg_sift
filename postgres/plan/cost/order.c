#include "postgres/pg_storage.h"
#include "postgres/callbacks/plan.h"
#define sift_agg_in_lists_cost ((Cost (*)(const IndexOptInfo *ix, const List *clauses)) sift_vtbl_agg_plan_host_pg[115])
extern void						  sift_f2s3_ord_withhold_rs(PlannerInfo *root, RelOptInfo *rel);
extern void						  sift_f2s3_ord_pathlist_rs(PlannerInfo *root, RelOptInfo *rel);
static set_rel_pathlist_hook_type prev_pathlist_hook;
static void ord_withhold_unmatched(PlannerInfo *root, Oid relid pg_attribute_unused(), RelOptInfo *rel) { sift_f2s3_ord_withhold_rs(root, rel); }
SIFT_REL_INFO_HOOK(ord_plan, ord_withhold_unmatched)
static void ord_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (prev_pathlist_hook)
		prev_pathlist_hook(root, rel, rti, rte);
	if (SIFT_ROWCOMPARE_INDEX_QUALS)
		sift_f2s3_ord_pathlist_rs(root, rel);
}
void sift_f2_ord_plan_init(void) {
	ord_plan_install();
	prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = ord_pathlist;
}
static List * cost_clauses_on(const IndexPath *path, int col) {
	List *l = NIL;
	foreach_node(IndexClause, ic, path->indexclauses)
		if (ic->indexcol == col)
			l = lappend(l, ic->rinfo);
	return l;
}
static double cost_prefix_sel(PlannerInfo *root, const IndexPath *path, const SiftColSchema *sc, const uint16 *leaves, int n)
{
	List *p = NIL, *cl;
	for (int i = 0; i < n && (cl = cost_clauses_on(path, sc->cols[leaves[i]].attno - 1)) != NIL; i++)
		p = list_concat(p, cl);
	return p == NIL
			   ? 1.0
			   : clauselist_selectivity(root, p, path->indexinfo->rel->relid, JOIN_INNER, NULL);
}
typedef struct RootPlannerIndexes {
	IndexOptInfo **indexes;
	PlannerGlobal *glob;
	int			   count;
} RootPlannerIndexes;
SiftStatus f2r_planner_indexes(PlannerInfo *root, RelOptInfo *r, RootPlannerIndexes *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Oid			   cam = sift_catalog()->col_am;
		int			   n = list_length(r->indexlist), k = 0;
		IndexOptInfo **arr = n > 0 ? palloc_array(IndexOptInfo *, n) : NULL;
		foreach_node(IndexOptInfo, ii, r->indexlist)
			if (ii->relam == cam)
				arr[k++] = ii;
		out->indexes = arr;
		out->glob = root ? root->glob : NULL;
		out->count = k;
	); }
SiftStatus f2r_withhold_order(IndexOptInfo *ii, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation idx = ii->hypothetical ? NULL : index_open(ii->indexoid, NoLock);
		if (idx && sift_col_is_scope_journal(idx)) {
			ii->amhasgettuple = false;
			ii->amhasgetbitmap = false;
			ii->sortopfamily = NULL;
		} else if (ii->sortopfamily && (!idx || !sift_f2_native_order_matches(idx)))
			ii->sortopfamily = NULL;
		if (idx)
			index_close(idx, NoLock);
	); }
typedef struct RootOrderedPaths {
	Path		 **paths;
	RestrictInfo **restrictions;
	int			   npaths;
	int			   nrestrictions;
} RootOrderedPaths;
SiftStatus f2r_ordered_paths(RelOptInfo *r, RootOrderedPaths *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Oid cam = sift_catalog()->col_am;
		int np = list_length(r->pathlist), nr = list_length(r->baserestrictinfo), kp = 0, kr = 0;
		Path		 **ps = np > 0 ? palloc_array(Path *, np) : NULL;
		RestrictInfo **rs = nr > 0 ? palloc_array(RestrictInfo *, nr) : NULL;
		foreach_ptr(Path, p, r->pathlist)
			if (IsA(p, IndexPath) && p->pathkeys && !p->param_info && ((const IndexPath *) p)->indexinfo->relam == cam)
				ps[kp++] = p;
		foreach_node(RestrictInfo, ri, r->baserestrictinfo)
			if (!ri->security_level && IsA(ri->clause, RowCompareExpr) && ROWCMP_KIND((const RowCompareExpr *) ri->clause) != ROWCMP_EQ)
				rs[kr++] = ri;
		out->paths = ps;
		out->restrictions = rs;
		out->npaths = kp;
		out->nrestrictions = kr;
	); }
typedef struct RootCompareShape {
	int	 nargs;
	int	 nkeys;
	bool present;
} RootCompareShape;
void f2r_compare_shape(const IndexPath *ip, RestrictInfo *ri, RootCompareShape *out) {
	out->nargs = list_length(((const RowCompareExpr *) ri->clause)->largs);
	out->nkeys = ip->indexinfo->nkeycolumns;
	out->present = false;
	foreach_node(IndexClause, have, ip->indexclauses)
		if (have->rinfo == ri)
			out->present = true;
}
typedef struct RootCompareTypes {
	Oid	 left_type;
	Oid	 right_type;
	bool matches;
} RootCompareTypes;
SiftStatus f2r_compare_types(PlannerInfo *root, RelOptInfo *r, const IndexPath *ip, RestrictInfo *ri, int i, RootCompareTypes *out, SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status) {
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
			get_op_opfamily_strategy(opno, fam) != 0) {
			get_op_opfamily_properties(opno, fam, false, &st, &lo, &ro);
			out->matches = OidIsValid(get_opfamily_proc(fam, lo, ro, 1));
		}
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus f2r_compare_path(PlannerInfo *root, const IndexPath *ip, RestrictInfo *ri, int count, IndexPath **out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		RowCompareExpr *irc = copyObject((RowCompareExpr *) ri->clause);
		IndexClause	   *ic = makeNode(IndexClause);
		List		   *cols = NIL;
		irc->opfamilies = NIL;
		for (int k = 0; k < count; k++) {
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
	); }
SiftStatus f2r_add_path(RelOptInfo *r, Path *path, SiftErrBuf *err) { SIFT_LEAF_TRY(add_path(r, path)); }
typedef struct RootCostInputs {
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
SiftStatus f2r_cost_inputs(PlannerInfo *root, IndexPath *path, RootCostInputs *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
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
		if (path->path.pathtype == T_IndexOnlyScan) {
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
	); }
SiftStatus f2r_correlation(PlannerInfo *root, IndexPath *path, double *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		IndexOptInfo		*index = path->indexinfo;
		const RangeTblEntry *rte = planner_rt_fetch(index->rel->relid, root);
		HeapTuple			 st =
			SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(rte->relid),
							Int16GetDatum(index->indexkeys[0]), BoolGetDatum(rte->inh));
		double		 lc = 0.0;
		AttStatsSlot sl;
		if (HeapTupleIsValid(st)) {
			Oid op = get_opfamily_member(index->sortopfamily[0], index->opcintype[0],
										 index->opcintype[0], BTLessStrategyNumber);
			if (get_attstatsslot(&sl, st, STATISTIC_KIND_CORRELATION, op, ATTSTATSSLOT_NUMBERS)) {
				if (sl.nnumbers == 1)
					lc = index->reverse_sort[0] ? -sl.numbers[0] : sl.numbers[0];
				free_attstatsslot(&sl);
			}
			ReleaseSysCache(st);
		}
		*out = lc;
	); }
typedef struct RootColumnClauses {
	RestrictInfo **clauses;
	int			   count;
	Oid			   expr_type;
	Oid			   family;
	double		   selectivity;
} RootColumnClauses;

static bool
has_clause_on(const IndexPath *path, int col)
{
	foreach_node(IndexClause, ic, path->indexclauses)
	{
		if (ic->indexcol == col)
			return true;
	}
	return false;
}

SiftStatus
f2r_column_clauses(PlannerInfo *root, IndexPath *path, int col, RootColumnClauses *out,
				   SiftErrBuf *err)
{
	if (path->indexclauses == NIL || !has_clause_on(path, col))
		return SIFT_STATUS_OK;
	SIFT_LEAF_TRY(
		IndexOptInfo *index = path->indexinfo;
		List		 *clauses = cost_clauses_on(path, col);
		int			  n = list_length(clauses);
		if (n > 0) {
			out->clauses = palloc_array(RestrictInfo *, n);
			foreach_node(RestrictInfo, ri, clauses)
				out->clauses[out->count++] = ri;
			out->expr_type =
				exprType((Node *) list_nth_node(TargetEntry, index->indextlist, col)->expr);
			out->family = index->opfamily[col];
			out->selectivity =
				clauselist_selectivity(root, clauses, index->rel->relid, JOIN_INNER, NULL);
		}
	); }
typedef struct RootFilterClause {
	int	   kind;
	int64  estimate;
	bool   equality;
	bool   is_const;
	bool   use_or;
	bool   nonnull;
	Node  *array;
	uint32 length;
} RootFilterClause;
SiftStatus f2r_filter_clause(PlannerInfo *root, RestrictInfo *ri, Oid fam, RootFilterClause *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Expr *cl = ri->clause;
		if (IsA(cl, ScalarArrayOpExpr)) {
			const ScalarArrayOpExpr *op = (const ScalarArrayOpExpr *) cl;
			Node					*arr = lsecond(op->args);
			out->kind = 3;
			out->array = arr;
			out->equality = get_op_opfamily_strategy(op->opno, fam) == BTEqualStrategyNumber;
			out->is_const = IsA(arr, Const);
			out->use_or = op->useOr;
			if (out->is_const) {
				out->nonnull = !((const Const *) arr)->constisnull;
				out->length = sift_agg_const_array_len(arr);
			}
			out->estimate = estimate_array_length(root, arr);
		} else if (IsA(cl, NullTest))
			out->kind = 1;
		else if (IsA(cl, OpExpr)) {
			out->kind = 2;
			out->equality = get_op_opfamily_strategy(((const OpExpr *) cl)->opno, fam) ==
							BTEqualStrategyNumber;
		}
	); }
static List * cost_items(void *const *items, int count)
{
	List *result = NIL;
	for (int j = 0; j < count; j++)
		result = lappend(result, items[j]);
	return result;
}
SiftStatus f2r_in_lists_cost(IndexPath *path, void *const *items, int count, double *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		IndexOptInfo *index = path->indexinfo;
		List *l = cost_items(items, count);
		*out = sift_agg_in_lists_cost(index, l);
	); }
SiftStatus f2r_num_groups(PlannerInfo *root, IndexPath *path, void *const *items, int count, double *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		IndexOptInfo *index = path->indexinfo;
		List *l = cost_items(items, count);
		*out = estimate_num_groups(root, l, Max(index->rel->tuples, 1.0), NULL, NULL);
	); }
typedef struct RootCardRange {
	bool  has_range;
	int64 min_value;
	int64 max_value;
} RootCardRange;
SiftStatus f2r_card_range(IndexPath *path, Relation irel, RootCardRange *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		IndexOptInfo			*index = path->indexinfo;
		const SiftCardStatsView *vw =
			index->hypothetical ? NULL : sift_agg_rel_card_view(index->indexoid, false);
		const SiftColCardStats *cs =
			vw ? sift_card_col(vw, sift_f2_rel(irel)->key_cols[0]) : NULL;
		if (cs && (cs->flags & SIFT_CSTAT_HAS_RANGE)) {
			out->has_range = true;
			out->min_value = cs->min_i64;
			out->max_value = cs->max_i64;
		}
	); }
typedef struct RootArrayValues {
	double length;
	bool   fits;
	int	   count;
} RootArrayValues;
SiftStatus f2r_array_values(const Const *constant, int64 *values, int capacity, RootArrayValues *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		ArrayType *at = DatumGetArrayTypeP(constant->constvalue);
		Oid		   et = ARR_ELEMTYPE(at);
		out->length = sift_agg_const_array_len((const Node *) constant);
		if (ord_key_type(et)) {
			int16  el;
			bool   eb, *nulls;
			char   ea;
			Datum *elems;
			int	   ne;
			get_typlenbyvalalign(et, &el, &eb, &ea);
			deconstruct_array(at, et, el, eb, ea, &elems, &nulls, &ne);
			if (ne <= capacity) {
				for (int i = 0; i < ne; i++)
					if (!nulls[i])
						values[out->count++] = ord_value(et, elems[i]);
				out->fits = true;
			}
			pfree(elems);
			pfree(nulls);
		}
	); }
typedef struct RootPointClause {
	int	   col;
	bool   deterministic;
	Node  *expr;
	Oid	   expr_type;
	uint32 values;
} RootPointClause;
SiftStatus f2r_point_clause(IndexPath *path, int pos, RootPointClause *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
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
		else if (IsA(cl, ScalarArrayOpExpr)) {
			const ScalarArrayOpExpr *op = (const ScalarArrayOpExpr *) cl;
			if (op->useOr && get_oprrest(op->opno) == F_EQSEL)
				out->values = sift_agg_const_array_len(lsecond(op->args));
		}
	); }
double f2r_pages_fetched(PlannerInfo *root, IndexPath *path, double pages, double index_pages) { return index_pages_fetched(pages, Max(path->indexinfo->pages, 1), index_pages, root); }
void f2r_cost_visit(void)
{
	sift_phase_visit(sift_resource_id(core_cache_point, amcostestimate_visits, count));
}
typedef struct PAutoCandInfo {
	AttrNumber hatt;
	bool	   is_time, is_fk, is_unique;
	char	   name[68];
} PAutoCandInfo;
#define sift_f2s3_index_choices_rs ((void (*)(Relation rel, void *rsi, const char *qname, bool is_index)) sift_vtbl_f2_storage_host_pg[175])
#define sift_f2s3_col_clustering_sql_rs ((Datum (*)(FunctionCallInfo fcinfo, Oid relid, double width)) sift_vtbl_f2_storage_host_pg[172])
Datum sift_f2_col_clustering(PG_FUNCTION_ARGS) { return sift_f2s3_col_clustering_sql_rs(fcinfo, PG_GETARG_OID(0), PG_GETARG_FLOAT8(1) / 100.0); }
Datum sift_f2_index_choices(PG_FUNCTION_ARGS) {
	SiftApiRel r = sift_api_open(PG_GETARG_OID(0), AccessShareLock);
	InitMaterializedSRF(fcinfo, 0);
	sift_api_check_desc(((ReturnSetInfo *) fcinfo->resultinfo)->setDesc,
						(const Oid[9]){ TEXTOID, TEXTOID, TEXTOID, TEXTOID, TEXTOID, TEXTOID,
										TEXTOID, TEXTOID, TEXTOID },
						9, 9);
	sift_f2s3_index_choices_rs(r.rel, fcinfo->resultinfo,
							   quote_identifier(RelationGetRelationName(r.rel)),
							   r.am == SIFT_API_COL);
	sift_api_close(&r, AccessShareLock);
	PG_RETURN_NULL();
}
typedef struct SampleCopy {
	SiftColSample	 *sample;
	SiftColSampleRow *rows;
	int				  range;
	Size			  bytes;
	Size			  limit;
} SampleCopy;
static bool ord_copy_cb(TupleTableSlot *slot, int range, void *arg) {
	SampleCopy *copy = arg;
	bool		free_tuple;
	HeapTuple	tuple = ExecFetchSlotHeapTuple(slot, false, &free_tuple);
	Size		bytes = HEAPTUPLESIZE + tuple->t_len;
	if (copy->range != range) {
		copy->range = range;
		copy->bytes = 0;
	}
	if (copy->bytes + bytes <= copy->limit) {
		copy->bytes += bytes;
		copy->rows[copy->sample->nrows++] = (SiftColSampleRow){ heap_copytuple(tuple), range };
	}
	if (free_tuple)
		heap_freetuple(tuple);
	return true;
}
typedef struct RootIndexSize {
	int			ncols;
	BlockNumber blocks;
} RootIndexSize;
SiftStatus f2r_index_size(Relation rel, bool is_index, RootIndexSize *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (is_index)
			out->ncols = sift_col_rel(rel)->schema->ncols;
		out->blocks = RelationGetNumberOfBlocks(rel);
	); }
SiftStatus f2r_column_name(Relation rel, int col, char *buf, Size capacity, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftColDef *d = &sift_col_rel(rel)->schema->cols[col];
		const char		 *name = sift_col_def_has_path(d)
									 ? d->path
									 : NameStr(TupleDescAttr(rel->rd_att, d->attno - 1)->attname);
		strlcpy(buf, name, capacity);
	); }
SiftStatus f2r_emit_choice(ReturnSetInfo *rsi, const char *qname, const char *choice, const char *value, const char *cost, const char *why, const char *off, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum values[9] = { 0 };
		bool  nulls[9] = { false, false, false, !cost, true, false, !off, true, false };
		values[0] = CStringGetTextDatum(choice);
		values[1] = CStringGetTextDatum("auto");
		values[2] = CStringGetTextDatum(value);
		if (cost)
			values[3] = CStringGetTextDatum(cost);
		values[5] = CStringGetTextDatum(why);
		if (off)
			values[6] = CStringGetTextDatum(replace_percent_placeholders(off, "off", "s", qname));
		values[8] = CStringGetTextDatum("FORMAT.md");
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, values, nulls);
	); }
SiftStatus f2r_scalar_int(Relation rel, int col, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftColDef *d = &sift_col_rel(rel)->schema->cols[col];
		*out = d->store == SIFT_COLS_INT && d->kind == SIFT_COLK_SCALAR && !d->lane;
	); }
SiftStatus f2r_pin_part(Relation rel, const SiftPartDesc *desc, uint32 part_id, SiftF2PartPin **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_f2_pin_hold(sift_f2_scan_pin(rel, desc, part_id))); }
void f2r_unhold(SiftF2PartPin *pin) { sift_f2_pin_unhold(pin); }
SiftStatus f2r_emit_cluster(ReturnSetInfo *rsi, Relation idx, int col, int64 units, SiftClusterZone *zones, int64 n, int64 nbad, double width, bool scored, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftLeafClust lc = { 0 };
		if (scored)
			sift_col_leaf_clustering(zones, n, nbad, width, &lc);
		sift_col_emit_clustering_row(rsi, idx, col, &sift_col_rel(idx)->schema->cols[col], units,
									 &lc, scored);
	); }
SiftStatus f2r_parents(Relation rel, Relation idx, Oid *tables, Oid *indexes, AttrNumber *atts, int *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftConnSpecs *sp = sift_conn_specs(idx);
		SiftConnParent rf[SIFT_CONN_MAX_CONNECTIONS];
		int			   n = sift_conn_parents(rel, idx, sp, rf);
		for (int i = 0; i < n; i++) {
			tables[i] = rf[i].table;
			indexes[i] = rf[i].index;
			atts[i] = get_attnum(rf[i].table, rf[i].spec->parent_key);
		}
		if (sp)
			sift_conn_specs_free(sp);
		*out = n;
	); }
typedef struct RootOpenParent {
	Relation parent;
	Relation idx;
	bool	 tracking;
} RootOpenParent;
SiftStatus f2r_open_parent(Oid table_oid, Oid index_oid, RootOpenParent *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->parent = table_open(table_oid, NoLock);
		out->idx = index_open(index_oid, AccessShareLock);
		out->tracking = sift_col_track_on(out->idx);
	); }
SiftStatus f2r_lock_parent(Relation rel, bool brief, bool *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		if (brief)
			*out = CheckRelationLockedByMe(rel, ShareRowExclusiveLock, true) ||
				   sift_col_hear_lock_briefly(RelationGetRelid(rel), ShareRowExclusiveLock);
		else
			*out = CheckRelationLockedByMe(rel, ShareLock, true) ||
				   ConditionalLockRelationOid(RelationGetRelid(rel), ShareUpdateExclusiveLock);
	); }
void f2r_close_parent(Relation rel, Relation idx, bool unlock) {
	if (idx)
		index_close(idx, unlock ? AccessShareLock : NoLock);
	if (rel)
		table_close(rel, NoLock);
}
SiftStatus f2r_parent_index(Relation rel, Oid oid, AttrNumber att, bool enable_tracking, Relation *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation pi = index_open(oid, ShareUpdateExclusiveLock);
		if (enable_tracking) {
			if (!sift_col_track_on(pi))
				sift_col_set_option(pi, "track_changes",
									get_attname(RelationGetRelid(rel), att, false));
			index_close(pi, NoLock);
		} else
			*out = pi;
	); }
SiftStatus f2r_route_parents(Relation rel, Relation idx, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (strcmp(sift_col_options_connect(idx), "auto") == 0)
			sift_conn_auto(rel, idx);
		sift_conn_route_check_parents(rel, idx, SIFT_FORMAT2_MAJOR);
		*out = OidIsValid(sift_col_ric_origin(idx));
	); }
SiftStatus f2r_resolve(Relation rel, Relation idx, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_conn_resolve(rel, idx)); }
typedef struct RootJournalInfo {
	Oid	 index_oid;
	Oid	 heap_oid;
	bool tracking;
	bool has_origin;
} RootJournalInfo;
SiftStatus f2r_journal_info(Relation rel, Relation idx, RootJournalInfo *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		sift_phase_visit(sift_resource_id(col_journal_connect, needs_journal_visits, count));
		out->index_oid = RelationGetRelid(idx);
		out->heap_oid = RelationGetRelid(rel);
		out->tracking = sift_col_track_on(idx);
		out->has_origin = OidIsValid(sift_col_ric_origin(idx));
	); }
SiftStatus f2r_swap_origin(Relation rel, Relation idx, Oid *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		sift_phase_visit(sift_resource_id(col_journal_connect, needs_journal_visits, count));
		*out = sift_col_swap_origin(rel, idx, false);
	); }
typedef struct RootNativeOrder {
	int	 nkeys;
	bool eligible;
} RootNativeOrder;
SiftStatus f2r_native_order(Relation rel, F2RsNativeOrderColC *cols, RootNativeOrder *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		int				  nk = IndexRelationGetNumberOfKeyAttributes(rel);
		const SiftF2Rel	 *f;
		const SiftColRel *r;
		if (!sift_col_is_scope_journal(rel) && sift_col_ops(rel)->major == SIFT_FORMAT2_MAJOR && nk <= SIFT_BOUND_COMPS && !(r = sift_col_rel(rel))->stale && !r->nscope && (f = sift_f2_rel(rel))->nkey == nk) {
			for (int k = 0; k < nk; k++) {
				const SiftColDef *d = &r->schema->cols[f->key_cols[k]];
				cols[k] = (F2RsNativeOrderColC){ d->attno,
												 rel->rd_index->indkey.values[k],
												 rel->rd_indoption[k],
												 d->flags,
												 (int32) f->kinds[f->key_cols[k]],
												 d->type,
												 d->lane,
												 d->kind,
												 f->spec.sort_flags[k],
												 d->path[0] == '\0' };
			}
			out->eligible = true;
			out->nkeys = nk;
		}
	); }
typedef struct RootDefFields {
	uint8  col_type;
	uint8  lane;
	uint8  kind;
	uint16 flags;
	bool   path_empty;
} RootDefFields;
void f2r_def_fields(const SiftColDef *d, RootDefFields *out) {
	out->col_type = d->type;
	out->lane = d->lane;
	out->kind = d->kind;
	out->flags = d->flags;
	out->path_empty = !d->path[0];
}
SiftStatus f2r_visit_stored(Relation rel, const SiftColSample *s, SiftColSampleVisit visit, void *arg, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		TupleTableSlot *slot = MakeSingleTupleTableSlot(RelationGetDescr(rel), &TTSOpsHeapTuple);
		for (int i = 0; i < s->nrows; i++) {
			ExecStoreHeapTuple(s->rows[i].tuple, slot, false);
			visit(slot, s->rows[i].range, arg);
		}
		ExecDropSingleTupleTableSlot(slot);
	); }
SiftStatus f2r_scan_range(Relation rel, Snapshot snap, TupleTableSlot *slot, BlockNumber start, BlockNumber len, int range, int limit, int seen, SiftColSampleVisit visit, void *arg, int *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		ItemPointerData lo, hi;
		TableScanDesc	scan;
		ItemPointerSet(&lo, start, FirstOffsetNumber);
		ItemPointerSet(&hi, start + len - 1, MaxOffsetNumber);
		scan = sift_table_beginscan_tidrange(rel, snap, &lo, &hi);
		*out = seen;
		while (*out < limit && table_scan_getnextslot_tidrange(scan, ForwardScanDirection, slot))
			*out += visit(slot, range, arg);
		table_endscan(scan);
	); }
typedef struct RootScanOpen {
	Snapshot		snap;
	TupleTableSlot *slot;
} RootScanOpen;
SiftStatus f2r_scan_open(Relation rel, RootScanOpen *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out->snap = RegisterSnapshot(GetTransactionSnapshot());
		out->slot = table_slot_create(rel, NULL);
	); }
void f2r_scan_close(Snapshot snap, TupleTableSlot *slot) {
	if (slot)
		ExecDropSingleTupleTableSlot(slot);
	if (snap)
		UnregisterSnapshot(snap);
}
SiftStatus f2r_copy_sample(Relation rel, SiftColSample *s, Size budget, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SampleCopy copy = { .sample = s };
		copy.rows = palloc_array(SiftColSampleRow, s->capacity);
		if (s->nranges > 0) {
			copy.limit = Max((Size) BLCKSZ, budget / s->nranges);
			sift_col_sample_visit(rel, s, ord_copy_cb, &copy);
		}
		s->rows = copy.rows;
	); }
typedef struct RootAutoPaths {
	bool pending;
	bool paths_pending;
} RootAutoPaths;
SiftStatus f2r_auto_paths(Relation rel, Relation idx, const SiftColSample *sample, RootAutoPaths *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const char *order;
		if (!IsBinaryUpgrade && strcmp(sift_col_options_row_key(idx), "auto") == 0 && sift_col_track_deaf(rel))
			sift_col_set_option(idx, "track_changes", "off");
		if (sift_col_paths_redecide(idx))
			sift_col_auto_paths(rel, idx, sample);
		order = sift_col_options_key_order(idx);
		if (*order)
			out->pending = sift_col_key_order_auto_pending(idx);
		if (!*order || out->pending) {
			const char *scope = sift_f2_scope_key_order(idx, sift_col_rel(idx));
			if (scope) {
				sift_col_set_option(idx, "key_order", psprintf("auto: %s", scope));
				out->pending = false;
			}
		}
		out->paths_pending = sift_col_rel(idx)->paths_pending;
	); }
SiftStatus f2r_candidates(Relation rel, Relation idx, PAutoCandInfo *candidates, int capacity, int *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		int n = 0;
		for (int i = 0, natts = IndexRelationGetNumberOfKeyAttributes(idx);
			 i < natts && n < capacity; i++) {
			Form_pg_attribute a = TupleDescAttr(RelationGetDescr(idx), i);
			AttrNumber		  h = idx->rd_index->indkey.values[i];
			if (h && ord_key_type(a->atttypid) && !strchr(NameStr(a->attname), ',')) {
				PAutoCandInfo *cand = &candidates[n++];
				cand->hatt = h;
				cand->is_time = ord_is_time(a->atttypid);
				cand->is_fk = sift_attr_is_fk(rel, h);
				cand->is_unique = sift_attr_is_unique(rel, h);
				strlcpy(cand->name, NameStr(a->attname), sizeof(cand->name));
			}
		}
		*out = n;
	); }
SiftStatus f2r_sample_values(Relation rel, const SiftColSample *s, const AttrNumber *hatts, int nc, uint32 rows, int64 *vals, bool *nulls, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		TupleDesc desc = RelationGetDescr(rel);
		for (uint32 r = 0; r < rows; r++)
			for (int i = 0; i < nc; i++) {
				bool  isnull;
				Datum d = heap_getattr(s->rows[(uint64) r * s->nrows / rows].tuple, hatts[i],
									   desc, &isnull);
				Oid	  t = TupleDescAttr(desc, hatts[i] - 1)->atttypid;
				nulls[r * nc + i] = isnull;
				if (!isnull)
					vals[r * nc + i] = ord_value(t, d);
			}
	); }
SiftStatus f2r_set_key_order(Relation rel, Relation idx, AttrNumber entity, AttrNumber time_att, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const char *first = entity > 0 ? get_attname(RelationGetRelid(rel), entity, false) : NULL;
		const char *second =
			time_att > 0 ? get_attname(RelationGetRelid(rel), time_att, false) : NULL;
		if (first && second)
			sift_col_set_option(idx, "key_order", psprintf("auto: %s, %s", first, second));
		else {
			const char *name = first ? first : second;
			sift_col_set_option(idx, "key_order", psprintf("auto: %s", name ? name : ""));
		}
	); }
