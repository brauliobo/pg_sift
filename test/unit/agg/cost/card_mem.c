/*
 * agg/cost/card_mem.c - unit+ASan memory-leak test for agg/cost/card.c (T4-15):
 * verifies in_pred, sift_agg_card_rel, sift_agg_card_prune, sift_agg_card_undecided,
 * and sift_agg_card_groups leave zero leaked bytes in pgshim.
 */
#include "postgres.h"

#include <string.h>

#include "catalog/pg_type_d.h"

#include "agg/cost/card.c"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static bool stub_low_conf = false;
static double stub_ndv = 100.0;
static double stub_pg_groups = 7.0;
static int	pg_group_calls = 0;

struct varlena *
pg_detoast_datum(struct varlena *datum)
{
	return datum;
}

int
ArrayGetNItems(int ndim, const int *dims)
{
	return ndim == 1 ? dims[0] : 0;
}

int
agg_index_col(const IndexOptInfo *ix, AttrNumber attno)
{
	for (int i = 0; i < ix->ncolumns; i++)
		if (ix->indexkeys[i] == attno)
			return i;
	return -1;
}

int
sift_agg_rel_card_leaf(Oid indexoid, int col)
{
	(void) indexoid;
	return col;
}

char *
get_opname(Oid opno)
{
	(void) opno;
	return "=";
}

bool
agg_rte_has_rls(PlannerInfo *root, const RangeTblEntry *rte)
{
	(void) root;
	(void) rte;
	return false;
}

bool
agg_node_has_extern_param(const Node *node)
{
	(void) node;
	return false;
}

bool
sift_agg_rel_unique_in_bound(const RelOptInfo *rel, uint32 *max_rows)
{
	(void) rel;
	(void) max_rows;
	return false;
}

void
sift_agg_array_elems(ArrayType *arr, Datum **elems, bool **nulls, int *n)
{
	const int	cnt = ArrayGetNItems(ARR_NDIM(arr), ARR_DIMS(arr));
	const int32 *src = (const int32 *) ARR_DATA_PTR(arr);

	*elems = palloc(Max(cnt, 1) * sizeof(Datum));
	*nulls = palloc0(Max(cnt, 1) * sizeof(bool));
	for (int i = 0; i < cnt; i++)
		(*elems)[i] = Int32GetDatum(src[i]);
	*n = cnt;
}

List *
lappend(List *list, void *datum)
{
	if (list == NIL)
	{
		list = palloc0(sizeof(List));
		list->type = T_List;
		list->max_length = 8;
		list->elements = palloc(list->max_length * sizeof(ListCell));
	}
	else if (list->length >= list->max_length)
	{
		list->max_length *= 2;
		list->elements = repalloc(list->elements, list->max_length * sizeof(ListCell));
	}
	list->elements[list->length++].ptr_value = datum;
	return list;
}

List *
list_make1_impl(NodeTag t, ListCell datum1)
{
	List	   *list = lappend(NIL, datum1.ptr_value);

	list->type = t;
	return list;
}

double
estimate_num_groups(PlannerInfo *root, List *groupExprs, double input_rows, List **pgset, EstimationInfo *estinfo)
{
	(void) root;
	(void) pgset;
	(void) estinfo;
	SIFT_CHECKF(list_length(groupExprs) >= 1 && input_rows == 500.0, "PostgreSQL is asked for %d keys over %g rows", list_length(groupExprs), input_rows);
	pg_group_calls++;
	return stub_pg_groups;
}

void
bms_free(Bitmapset *a)
{
	if (a != NULL)
		pfree(a);
}

void
list_free(List *list)
{
	if (list == NIL)
		return;
	if (list->elements != NULL)
		pfree(list->elements);
	pfree(list);
}

void
sift_card_estimate(const SiftCardStatsView *view, const SiftCardQuery *q, SiftCardEst *est)
{
	(void) view;
	(void) q;
	memset(est, 0, sizeof(*est));
	est->confidence = stub_low_conf ? 0.0 : SIFT_AGG_CARD_TRUST;
	est->est_rows = 250.0;
	est->g_total = 10.0;
	est->g_eff = 4.0;
}

void
sift_card_sample_kept(const SiftCardStatsView *s, const SiftCardQuery *q, bool *kept)
{
	(void) q;
	if (s != NULL && s->n_sample > 0)
		memset(kept, 1, s->n_sample * sizeof(*kept));
}

Selectivity
clauselist_selectivity(PlannerInfo *root, List *clauses, int varRelid, JoinType jointype, SpecialJoinInfo *sjinfo)
{
	(void) root;
	(void) clauses;
	(void) varRelid;
	(void) jointype;
	(void) sjinfo;
	return 0.5;
}

double
clamp_row_est(double nrows)
{
	return nrows < 1.0 ? 1.0 : nrows;
}

List *
extract_actual_clauses(List *restrictinfo_list, bool pseudoconstant)
{
	(void) restrictinfo_list;
	(void) pseudoconstant;
	return NIL;
}

List *
pull_var_clause(Node *node, int flags)
{
	(void) node;
	(void) flags;
	return NIL;
}

double
sift_card_ndv(double d, double n, double k)
{
	(void) d;
	(void) n;
	(void) k;
	return stub_ndv;
}

double
sift_card_ndv_multi(const double *d, int n, double k, double corr)
{
	(void) d;
	(void) n;
	(void) k;
	(void) corr;
	return 100.0;
}

typedef struct TestArray
{
	ArrayType	hdr;
	int32		dims[1];
	int32		lbound[1];
	int32		vals[4];
} TestArray;

static void
test_card_no_leaks(void)
{
	Query		parse = {.hasRowSecurity = false};
	RangeTblEntry rte = {0};
	RangeTblEntry *rtes[2] = {NULL, &rte};
	PlannerInfo root = {.parse = &parse,.simple_rte_array = rtes,.simple_rel_array_size = 2};
	int			ix_keys[1] = {1};
	IndexOptInfo ix = {.indexoid = 100,.ncolumns = 1,.nkeycolumns = 1,.indexkeys = ix_keys};
	Var			var = {.xpr.type = T_Var,.varno = 1,.varattno = 1,.vartype = INT4OID};
	Var			unindexed = {.xpr.type = T_Var,.varno = 1,.varattno = 2,.vartype = INT4OID};
	TestArray	arr = {
		.hdr = {.ndim = 1,.dataoffset = 0,.elemtype = INT4OID},
		.dims = {4},
		.lbound = {1},
		.vals = {10, 20, 30, 40},
	};
	Const		carr = {.xpr.type = T_Const,.consttype = INT4ARRAYOID,.constisnull = false,.constvalue = PointerGetDatum(&arr)};
	ListCell	sa_cells[2] = {{.ptr_value = &var}, {.ptr_value = &carr}};
	List		sa_args = {.type = T_List,.length = 2,.max_length = 2,.elements = sa_cells};
	ScalarArrayOpExpr sa = {.xpr.type = T_ScalarArrayOpExpr,.opno = 96,.useOr = true,.args = &sa_args};
	BoolExpr	uncovered = {.xpr.type = T_BoolExpr,.boolop = OR_EXPR};
	RestrictInfo ri1 = {.type = T_RestrictInfo,.clause = (Expr *) &sa};
	RestrictInfo ri2 = {.type = T_RestrictInfo,.clause = (Expr *) &uncovered};
	ListCell	ri_cells[2] = {{.ptr_value = &ri1}, {.ptr_value = &ri2}};
	List		clauses = {.type = T_List,.length = 2,.max_length = 2,.elements = ri_cells};
	RelOptInfo	rel = {.relid = 1,.baserestrictinfo = &clauses};
	SiftColCardStats col_stats[2] = {
		{.flags = SIFT_CSTAT_HAS_NDV,.ndv_est = 500.0},
		{.flags = SIFT_CSTAT_HAS_NDV,.ndv_est = 500.0},
	};
	SiftSampleGranule samples[10];
	SiftCardStatsView view = {.ncols = 2,.n_sample = 10,.total_live_rows = 1000,.cols = col_stats,.sample = samples};

	for (uint32 g = 0; g < 10; g++)
		samples[g] = (SiftSampleGranule) {.weight = 1};
	ListCell	grp_cells[1] = {{.ptr_value = &var}};
	List		grp_list = {.type = T_List,.length = 1,.max_length = 1,.elements = grp_cells};
	ListCell	mixed_cells[2] = {{.ptr_value = &var}, {.ptr_value = &unindexed}};
	List		mixed_list = {.type = T_List,.length = 2,.max_length = 2,.elements = mixed_cells};
	size_t		before;
	List	   *rest = NIL;
	double	   *keep;
	varattrib_4b size;

	SET_VARSIZE(&size, sizeof(arr));
	memcpy(&arr.hdr.vl_len_, &size.va_4byte.va_header, sizeof(arr.hdr.vl_len_));
	pgshim_keep();
	before = pgshim_live_bytes();

	/* 1. sift_agg_card_rel: trusted path */
	stub_low_conf = false;
	SIFT_CHECK(sift_agg_card_rel(&root, &rel, &ix, &view));
	SIFT_CHECKF(pgshim_live_bytes() == before, "sift_agg_card_rel (trusted) leaked %zu bytes", pgshim_live_bytes() - before);

	/* 2. sift_agg_card_rel: low-confidence early return path */
	stub_low_conf = true;
	SIFT_CHECK(!sift_agg_card_rel(&root, &rel, &ix, &view));
	SIFT_CHECKF(pgshim_live_bytes() == before, "sift_agg_card_rel (early return) leaked %zu bytes", pgshim_live_bytes() - before);

	/* 3. sift_agg_card_prune: caller owns *rest, cq.vals + elems + nulls must be freed */
	stub_low_conf = false;
	SIFT_CHECK(sift_agg_card_prune(&root, &rel, &ix, &view, &clauses, &rest) > 0);
	list_free(rest);
	SIFT_CHECKF(pgshim_live_bytes() == before, "sift_agg_card_prune leaked %zu bytes", pgshim_live_bytes() - before);

	/* 4. sift_agg_card_undecided: caller owns keep, cq.vals + cq.rest + elems + nulls freed */
	keep = sift_agg_card_undecided(&root, &rel, &ix, &view);
	SIFT_CHECK(keep != NULL);
	pfree(keep);
	SIFT_CHECKF(pgshim_live_bytes() == before, "sift_agg_card_undecided leaked %zu bytes", pgshim_live_bytes() - before);

	/* 5. sift_agg_card_groups: normal, mixed and early-return (-1) paths */
	stub_ndv = 100.0;
	SIFT_CHECK(sift_agg_card_groups(&root, &rel, &ix, &view, &grp_list, 500.0) > 0);
	SIFT_CHECKF(pgshim_live_bytes() == before, "sift_agg_card_groups (normal) leaked %zu bytes", pgshim_live_bytes() - before);

	pg_group_calls = 0;
	SIFT_CHECK(sift_agg_card_groups(&root, &rel, &ix, &view, &mixed_list, 500.0) > 0);
	SIFT_CHECKF(pg_group_calls == 2, "a known and an unknown key asked PostgreSQL %d times, want twice", pg_group_calls);
	SIFT_CHECKF(pgshim_live_bytes() == before, "sift_agg_card_groups (mixed) leaked %zu bytes", pgshim_live_bytes() - before);

	stub_ndv = -1.0;
	pg_group_calls = 0;
	SIFT_CHECK(sift_agg_card_groups(&root, &rel, &ix, &view, &grp_list, 500.0) < 0);
	SIFT_CHECKF(pg_group_calls == 0, "keys without counts asked PostgreSQL %d times, want none", pg_group_calls);
	SIFT_CHECKF(pgshim_live_bytes() == before, "sift_agg_card_groups (early -1) leaked %zu bytes", pgshim_live_bytes() - before);

	pgshim_reset();
}

int
main(void)
{
	test_card_no_leaks();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
const SiftCardStatsView * sift_agg_rel_card_view(Oid reloid, bool is_table) { pgshim_unreached("sift_agg_rel_card_view"); }
const SiftCatalog * sift_catalog(void) { pgshim_unreached("sift_catalog"); }
