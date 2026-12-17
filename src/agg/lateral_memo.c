#include "agg/lateral_memo.h"

#include "core/damage.h"
#include "nodes/nodeFuncs.h"
#include "nodes/nodes.h"
#include "utils/memutils.h"

bool
sift_agg_lat_levels_walker(Node *n, SiftAggLatLevels *r)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var))
	{
		const int	up = ((const Var *) n)->varlevelsup;

		r->local |= up == 0;
		r->up1 |= up == 1;
		r->up2 |= up == 2;
		r->deeper |= up > 2;
		return false;
	}
	if (IsA(n, SubLink) || IsA(n, Aggref) || IsA(n, WindowFunc) || IsA(n, PlaceHolderVar))
	{
		r->deeper = true;
		return false;
	}
	return expression_tree_walker(n, sift_agg_lat_levels_walker, r);
}

SiftAggLatLevels
sift_agg_lat_levels_of(Node *n)
{
	SiftAggLatLevels r = {0};

	sift_agg_lat_levels_walker(n, &r);
	return r;
}

Node *
sift_agg_lat_lift_columns(Node *n, SiftAggLatLift *l)
{
	Var		   *v;

	if (n == NULL)
		return NULL;
	if (!IsA(n, Var))
		return expression_tree_mutator(n, sift_agg_lat_lift_columns, l);
	v = copyObject((Var *) n);
	if (l->map != NULL && v->varlevelsup == 1)
	{
		v->varno = v->varnosyn = l->map[v->varno];
		l->ok &= v->varno != 0;
	}
	v->varlevelsup = 0;
	v->varnullingrels = NULL;
	return (Node *) v;
}

#ifdef SIFT_TESTING
#include "access/htup_details.h"
#include "funcapi.h"
#include "agg/join/plan.h"

static int64 lateral_dim_subq_plans;
static int64 keyed_dim_subq_plans;
static int64 lateral_dim_memo_hits;
static int64 keyed_dim_memo_hits;

void sift_agg_lateral_memo_note_dim_plan(void) { lateral_dim_subq_plans++; }
void sift_agg_lateral_memo_note_keyed_plan(void) { keyed_dim_subq_plans++; }
#endif

typedef struct LateralMemoKey
{
	const PlannerInfo *home;
	const RelOptInfo *lateral;
	Index		relid;
	Index	   *map;
	int			map_len;
	Bitmapset  *attrs;
} LateralMemoKey;

typedef struct LateralDimMemoEntry
{
	LateralMemoKey k;
	bool		unread;
	bool		ok;
	SiftAggLateralDim dim;
	struct LateralDimMemoEntry *next;
} LateralDimMemoEntry;

typedef struct KeyedDimMemoEntry
{
	LateralMemoKey k;
	const RelOptInfo *fact;
	bool		has_elem;
	List	   *rels;
	List	   *kquals;
	bool		ok;
	SiftAggLateralDim dim;
	struct KeyedDimMemoEntry *next;
} KeyedDimMemoEntry;

typedef struct LateralPlanMemo
{
	MemoryContextCallback gone;
	PlannerInfo *root;
	LateralDimMemoEntry *dims;
	KeyedDimMemoEntry *keyed;
	struct LateralPlanMemo *prev;
	struct LateralPlanMemo *next;
} LateralPlanMemo;

static LateralPlanMemo *lateral_memos;

static void
lateral_memo_gone(void *arg)
{
	LateralPlanMemo *m = (LateralPlanMemo *) arg;

	if (m->prev != NULL)
		m->prev->next = m->next;
	else if (lateral_memos == m)
		lateral_memos = m->next;
	if (m->next != NULL)
		m->next->prev = m->prev;
	m->prev = m->next = NULL;
}

static LateralPlanMemo *
lateral_memo_of(PlannerInfo *root)
{
	LateralPlanMemo *m;

	for (m = lateral_memos; m != NULL; m = m->next)
		if (m->root == root)
			return m;
	m = MemoryContextAllocZero(root->planner_cxt, sizeof(LateralPlanMemo));
	m->root = root;
	m->gone = (MemoryContextCallback) {.func = lateral_memo_gone,.arg = m};
	MemoryContextRegisterResetCallback(root->planner_cxt, &m->gone);
	m->next = lateral_memos;
	if (lateral_memos != NULL)
		lateral_memos->prev = m;
	lateral_memos = m;
	return m;
}

static bool
memo_map_equal(const Index *a, int alen, const Index *b, int blen)
{
	if (a == NULL && b == NULL)
		return true;
	if (a == NULL || b == NULL || alen != blen)
		return false;
	return memcmp(a, b, (size_t) alen * sizeof(Index)) == 0;
}

static Index *
memo_map_copy(MemoryContext cxt, const Index *map, int len)
{
	Index	   *copy;

	if (map == NULL || len <= 0)
		return NULL;
	copy = MemoryContextAlloc(cxt, (size_t) len * sizeof(Index));
	memcpy(copy, map, (size_t) len * sizeof(Index));
	return copy;
}

static bool
memo_ptr_list_equal(const List *a, const List *b)
{
	ListCell   *la,
			   *lb;

	if (list_length(a) != list_length(b))
		return false;
	forboth(la, a, lb, b)
		if (lfirst(la) != lfirst(lb))
			return false;
	return true;
}

static bool
memo_key_equal(const LateralMemoKey *k, const PlannerInfo *home, const RelOptInfo *lateral,
			   Index relid, const Index *map, int map_len, const Bitmapset *attrs)
{
	return k->home == home && k->lateral == lateral && k->relid == relid &&
		memo_map_equal(k->map, k->map_len, map, map_len) && bms_equal(k->attrs, attrs);
}

static void
memo_key_init(LateralMemoKey *k, MemoryContext cxt, const PlannerInfo *home, const RelOptInfo *lateral,
			  Index relid, const Index *map, int map_len, const Bitmapset *attrs)
{
	k->home = home;
	k->lateral = lateral;
	k->relid = relid;
	k->map = memo_map_copy(cxt, map, map_len);
	k->map_len = map_len;
	k->attrs = bms_copy(attrs);
}

bool
sift_agg_lateral_memo_find_dim(PlannerInfo *root, const PlannerInfo *home, const RelOptInfo *lateral,
							   Index relid, const Index *map, int map_len, const Bitmapset *attrs,
							   bool unread, SiftAggLateralDim *out, bool *ok_out)
{
	LateralPlanMemo *memo = lateral_memo_of(root);

	for (LateralDimMemoEntry *e = memo->dims; e != NULL; e = e->next)
		if (e->unread == unread && memo_key_equal(&e->k, home, lateral, relid, map, map_len, attrs))
		{
#ifdef SIFT_TESTING
			lateral_dim_memo_hits++;
#endif
			if (e->ok)
				*out = e->dim;
			*ok_out = e->ok;
			return true;
		}
	return false;
}

void
sift_agg_lateral_memo_put_dim(PlannerInfo *root, const PlannerInfo *home, const RelOptInfo *lateral,
							  Index relid, const Index *map, int map_len, const Bitmapset *attrs,
							  bool unread, bool ok, const SiftAggLateralDim *dim)
{
	LateralPlanMemo *memo = lateral_memo_of(root);
	MemoryContext oldcxt = MemoryContextSwitchTo(root->planner_cxt);
	LateralDimMemoEntry *e = palloc0(sizeof(LateralDimMemoEntry));

	memo_key_init(&e->k, root->planner_cxt, home, lateral, relid, map, map_len, attrs);
	e->unread = unread;
	e->ok = ok;
	if (ok)
		e->dim = *dim;
	e->next = memo->dims;
	memo->dims = e;
	MemoryContextSwitchTo(oldcxt);
}

bool
sift_agg_lateral_memo_find_keyed(PlannerInfo *root, const PlannerInfo *home, const RelOptInfo *lateral,
								 Index relid, const Index *map, int map_len, const Bitmapset *attrs,
								 const RelOptInfo *fact, bool has_elem, const List *rels,
								 const List *kquals, SiftAggLateralDim *out, bool *ok_out)
{
	LateralPlanMemo *memo = lateral_memo_of(root);

	for (KeyedDimMemoEntry *e = memo->keyed; e != NULL; e = e->next)
		if (e->fact == fact && e->has_elem == has_elem &&
			memo_key_equal(&e->k, home, lateral, relid, map, map_len, attrs) &&
			memo_ptr_list_equal(e->rels, rels) && equal(e->kquals, kquals))
		{
#ifdef SIFT_TESTING
			keyed_dim_memo_hits++;
#endif
			if (e->ok)
				*out = e->dim;
			*ok_out = e->ok;
			return true;
		}
	return false;
}

void
sift_agg_lateral_memo_put_keyed(PlannerInfo *root, const PlannerInfo *home, const RelOptInfo *lateral,
								Index relid, const Index *map, int map_len, const Bitmapset *attrs,
								const RelOptInfo *fact, bool has_elem, const List *rels,
								List *kquals, bool ok, const SiftAggLateralDim *dim)
{
	LateralPlanMemo *memo = lateral_memo_of(root);
	MemoryContext oldcxt = MemoryContextSwitchTo(root->planner_cxt);
	KeyedDimMemoEntry *e = palloc0(sizeof(KeyedDimMemoEntry));

	memo_key_init(&e->k, root->planner_cxt, home, lateral, relid, map, map_len, attrs);
	e->fact = fact;
	e->has_elem = has_elem;
	e->rels = list_copy(rels);
	e->kquals = copyObject(kquals);
	e->ok = ok;
	if (ok)
		e->dim = *dim;
	e->next = memo->keyed;
	memo->keyed = e;
	MemoryContextSwitchTo(oldcxt);
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_lateral_plan_stats);
Datum
sift_test_lateral_plan_stats(PG_FUNCTION_ARGS)
{
	bool		reset = PG_GETARG_BOOL(0);
	TupleDesc	tupdesc;
	Datum		values[5];
	bool		nulls[5] = {false, false, false, false, false};

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "sift_test_lateral_plan_stats requires a composite return type");
	values[0] = Int64GetDatum(lateral_dim_subq_plans);
	values[1] = Int64GetDatum(keyed_dim_subq_plans);
	values[2] = Int64GetDatum(sift_agg_join_test_try_fact_calls(reset));
	values[3] = Int64GetDatum(lateral_dim_memo_hits);
	values[4] = Int64GetDatum(keyed_dim_memo_hits);
	if (reset)
	{
		lateral_dim_subq_plans = 0;
		keyed_dim_subq_plans = 0;
		lateral_dim_memo_hits = 0;
		keyed_dim_memo_hits = 0;
	}
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, values, nulls)));
}
#endif
