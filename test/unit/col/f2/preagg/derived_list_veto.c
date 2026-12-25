/*
 * test/unit/col/f2/preagg/derived_list_veto.c - col/f2/agg/preagg_plan.c:
 * partitioned elem_unnest early exit must veto only list_lookup sift_preagg
 * indexes in spec->derived_list_veto, leaving plain sift_preagg indexes
 * unvetoed.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/agg/preagg_plan.c"

enum
{
	PREAGG_AM_OID = 7001,
	OTHER_AM_OID = 7002,
	OID_BASE = 8000,
	OID_PLAIN_NO_OPTS = 8001,
	OID_PLAIN_WITH_OPTS = 8002,
	OID_LIST_LOOKUP = 8003,
	OID_HYPOTHETICAL = 8004,
	OID_OTHER_AM = 8005
};

typedef struct FakeLookupOpts
{
	SiftPreaggIndexOptions opts;
	char		lookup_str[64];
} FakeLookupOpts;

static SiftCatalog fake_catalog = {.preagg_am = PREAGG_AM_OID};
static SiftPreaggIndexOptions plain_opts;
static FakeLookupOpts lookup_opts;
static RelationData fake_rels[4];
static int	open_balance;

bool		sift_enable_scan = true;
bool		sift_agg_force = false;

const SiftCatalog *
sift_catalog(void)
{
	return &fake_catalog;
}

bool
sift_agg_arms_noted(void)
{
	return false;
}

bool
sift_agg_preagg_star_ok(const SiftAggSpec *spec)
{
	(void) spec;
	return false;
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
lappend_oid(List *list, Oid datum)
{
	if (list == NIL)
	{
		list = palloc0(sizeof(List));
		list->type = T_OidList;
		list->max_length = 8;
		list->elements = palloc(list->max_length * sizeof(ListCell));
	}
	else if (list->length >= list->max_length)
	{
		list->max_length *= 2;
		list->elements = repalloc(list->elements, list->max_length * sizeof(ListCell));
	}
	list->elements[list->length++].oid_value = datum;
	return list;
}

List *
list_make2_impl(NodeTag t, ListCell datum1, ListCell datum2)
{
	List	   *list = palloc0(sizeof(List));

	list->type = t;
	list->length = 2;
	list->max_length = 2;
	list->elements = palloc(2 * sizeof(ListCell));
	list->elements[0] = datum1;
	list->elements[1] = datum2;
	return list;
}

Integer *
makeInteger(int i)
{
	Integer    *v = palloc0(sizeof(Integer));

	v->type = T_Integer;
	v->ival = i;
	return v;
}

String *
makeString(char *str)
{
	String	   *v = palloc0(sizeof(String));

	v->type = T_String;
	v->sval = str;
	return v;
}

bool
list_member_oid(const List *list, Oid datum)
{
	if (list == NIL)
		return false;
	for (int i = 0; i < list->length; i++)
		if (list->elements[i].oid_value == datum)
			return true;
	return false;
}

Relation
index_open(Oid relationId, LOCKMODE lockmode)
{
	(void) lockmode;
	open_balance++;
	switch (relationId)
	{
		case OID_PLAIN_NO_OPTS:
			return &fake_rels[0];
		case OID_PLAIN_WITH_OPTS:
			return &fake_rels[1];
		case OID_LIST_LOOKUP:
			return &fake_rels[2];
		case OID_HYPOTHETICAL:
			return &fake_rels[3];
		default:
			pgshim_unreached("index_open");
	}
}

void
index_close(Relation relation, LOCKMODE lockmode)
{
	(void) relation;
	(void) lockmode;
	open_balance--;
}

static void
init_fake_rels(void)
{
	memset(&plain_opts, 0, sizeof(plain_opts));
	memset(&lookup_opts, 0, sizeof(lookup_opts));
	strcpy(lookup_opts.lookup_str, "k -> d(id, kind) | r(kind, a=a) -> (lbl)");
	lookup_opts.opts.list_lookup = offsetof(FakeLookupOpts, lookup_str);

	memset(fake_rels, 0, sizeof(fake_rels));
	fake_rels[0].rd_id = OID_PLAIN_NO_OPTS;
	fake_rels[0].rd_options = NULL;
	fake_rels[1].rd_id = OID_PLAIN_WITH_OPTS;
	fake_rels[1].rd_options = (bytea *) &plain_opts;
	fake_rels[2].rd_id = OID_LIST_LOOKUP;
	fake_rels[2].rd_options = (bytea *) &lookup_opts;
	fake_rels[3].rd_id = OID_HYPOTHETICAL;
	fake_rels[3].rd_options = (bytea *) &lookup_opts;
}

static RelOptInfo
make_rel(IndexOptInfo *ixs)
{
	RelOptInfo	rel = {0};

	ixs[0] = (IndexOptInfo) {.indexoid = OID_PLAIN_NO_OPTS, .relam = PREAGG_AM_OID};
	ixs[1] = (IndexOptInfo) {.indexoid = OID_PLAIN_WITH_OPTS, .relam = PREAGG_AM_OID};
	ixs[2] = (IndexOptInfo) {.indexoid = OID_LIST_LOOKUP, .relam = PREAGG_AM_OID};
	ixs[3] = (IndexOptInfo) {.indexoid = OID_HYPOTHETICAL, .relam = PREAGG_AM_OID, .hypothetical = true};
	ixs[4] = (IndexOptInfo) {.indexoid = OID_OTHER_AM, .relam = OTHER_AM_OID};
	for (int i = 0; i < 5; i++)
		rel.indexlist = lappend(rel.indexlist, &ixs[i]);
	return rel;
}

static void
test_partitioned_elem_unnest_vetoes_only_list_lookup(void)
{
	PlannerInfo root = {0};
	IndexOptInfo ixs[5];
	RelOptInfo	rel = make_rel(ixs);
	SiftAggExt	ext = {.unnest = true, .elem = {.group_leaf = 0}};
	SiftAggSpec spec = {.nparts = 2, .ext = &ext};
	double		got;

	open_balance = 0;
	got = sift_agg_preagg_choose(&root, &rel, OID_BASE, &spec, 16.0, 1000.0, 100.0, 10.0);
	SIFT_CHECKF(got == 1000.0, "early exit returns input scan rows (%.1f)", got);
	SIFT_CHECKF(list_length(spec.derived_list_veto) == 1,
				"expected 1 vetoed list_lookup preagg, got %d",
				list_length(spec.derived_list_veto));
	SIFT_CHECK(sift_preagg_veto_reason(spec.derived_list_veto, OID_LIST_LOOKUP) != NULL);
	SIFT_CHECK(sift_preagg_stored_oid_allowed(OID_PLAIN_NO_OPTS, spec.derived_list_veto));
	SIFT_CHECK(sift_preagg_stored_oid_allowed(OID_PLAIN_WITH_OPTS, spec.derived_list_veto));
	SIFT_CHECK(sift_preagg_stored_oid_allowed(OID_HYPOTHETICAL, spec.derived_list_veto));
	SIFT_CHECK(sift_preagg_stored_oid_allowed(OID_OTHER_AM, spec.derived_list_veto));
	SIFT_CHECKF(open_balance == 0, "index_open/close balanced (%d)", open_balance);
}

static void
test_partitioned_non_unnest_vetoes_nothing(void)
{
	PlannerInfo root = {0};
	IndexOptInfo ixs[5];
	RelOptInfo	rel = make_rel(ixs);
	SiftAggSpec spec = {.nparts = 2, .ext = NULL};
	double		got;

	open_balance = 0;
	got = sift_agg_preagg_choose(&root, &rel, OID_BASE, &spec, 16.0, 500.0, 50.0, 5.0);
	SIFT_CHECKF(got == 500.0, "early exit returns input scan rows (%.1f)", got);
	SIFT_CHECKF(spec.derived_list_veto == NIL,
				"non-unnest partitioned query vetoes nothing (got %d)",
				list_length(spec.derived_list_veto));
	SIFT_CHECKF(open_balance == 0, "index_open/close balanced (%d)", open_balance);
}

int
main(void)
{
	pgshim_reset();
	init_fake_rels();
	test_partitioned_elem_unnest_vetoes_only_list_lookup();
	test_partitioned_non_unnest_vetoes_nothing();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_agg_arm_candidate_priced(const char *arm, const SiftRefusalCandidate *cand, double scan, double normal) { pgshim_unreached("sift_agg_arm_candidate_priced"); }
void sift_agg_arm_candidate_refused(const char *arm, const SiftRefusalCandidate *cand, AggRefusal why, const char *detail, bool of_shape) { pgshim_unreached("sift_agg_arm_candidate_refused"); }
SiftDerivedPreaggCost sift_agg_derived_map_preagg_cost(Relation heap, Relation index, Relation base, const SiftAggSpec *spec, double groups, double rows, double selectivity) { pgshim_unreached("sift_agg_derived_map_preagg_cost"); }
SiftDerivedPreaggCost sift_agg_derived_preagg_cost(Relation heap, Relation index, Relation base, const SiftAggSpec *spec, double groups, double rows, double selectivity) { pgshim_unreached("sift_agg_derived_preagg_cost"); }
bool sift_agg_derived_preagg_lookup_cost(PlannerInfo *root, RelOptInfo *rel, Relation heap, Relation index, Relation base, const SiftAggSpec *spec, double rows, double *cost_out, double *uncovered_share_out) { pgshim_unreached("sift_agg_derived_preagg_lookup_cost"); }
bool sift_agg_derived_preagg_lookup_ready(Relation heap, Relation index, Relation base, const struct SiftPreaggIndexSpec **def_out) { pgshim_unreached("sift_agg_derived_preagg_lookup_ready"); }
uint32 sift_agg_limit_of(Query *q) { pgshim_unreached("sift_agg_limit_of"); }
Oid sift_agg_map_month_day_pair(PlannerInfo *root, RelOptInfo *rel, Relation heap, Relation base, const SiftAggSpec *spec, List *indexes, double rows, List **veto_io, double *cover_share_out) { pgshim_unreached("sift_agg_map_month_day_pair"); }
void sift_agg_pgexpr_item(const SiftAggSpec *s, const SiftAggDerive *d, SiftAggPgItem *out) { pgshim_unreached("sift_agg_pgexpr_item"); }
bool sift_agg_pgexpr_vars(const Expr *e, Index relid, Index elem_relid, List **vars) { pgshim_unreached("sift_agg_pgexpr_vars"); }
MemoryContext sift_col_plan_memo(uint64 *plan) { pgshim_unreached("sift_col_plan_memo"); }
SiftColRel * sift_col_rel(Relation index) { pgshim_unreached("sift_col_rel"); }
Oid sift_derived_plan_base_oid(Relation heap, Oid indexoid) { pgshim_unreached("sift_derived_plan_base_oid"); }
SiftF2Store * sift_f2_store_open(Relation rel) { pgshim_unreached("sift_f2_store_open"); }
MemoryContext sift_mem_allocset_create(MemoryContext parent, const char *name) { pgshim_unreached("sift_mem_allocset_create"); }
