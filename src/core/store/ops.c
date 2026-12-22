/*
 * core/store/ops.c - multi-format SiftStoreOps registry, and the capabilities two formats both serve (sift_store_caps_intersect): the entry points of a capability survive when
 * both formats have them, the functions that describe the planned relation (its leaves, its order, its paths) stay the first's.
 */
#include "postgres.h"

#include "core/catalog.h"
#include "core/sift.h"
#include "core/store/ops.h"

static const SiftStoreOps *registered_ops[SIFT_STORE_OPS_MAX];
static int	nregistered_ops = 0;
static bool any_am_ops = false;

static void
refresh_any_am(void)
{
	any_am_ops = false;
	for (int i = 0; i < nregistered_ops; i++)
		if (registered_ops[i]->any_am)
		{
			any_am_ops = true;
			return;
		}
}

void
sift_store_ops_register(const SiftStoreOps *ops)
{
	SIFT_INVARIANT(ops != NULL && ops->name != NULL && ops->owns_rel != NULL &&
				   ops->schema != NULL && ops->stats != NULL &&
				   ops->open != NULL && ops->leaf_holds != NULL &&
				   (ops->order == NULL || (ops->order->sorted_by != NULL && ops->order->lead_att != NULL)),
				   "sift: incomplete SiftStoreOps registration");
	for (int i = 0; i < nregistered_ops; i++)
		if (registered_ops[i] == ops)
			return;
	SIFT_INVARIANT(nregistered_ops < SIFT_STORE_OPS_MAX,
				   "sift: too many SiftStoreOps providers");
	registered_ops[nregistered_ops++] = ops;
	if (ops->any_am)
		any_am_ops = true;
}

void
sift_store_ops_unregister(const SiftStoreOps *ops)
{
	for (int i = 0; i < nregistered_ops; i++)
	{
		if (registered_ops[i] == ops)
		{
			for (int j = i + 1; j < nregistered_ops; j++)
				registered_ops[j - 1] = registered_ops[j];
			registered_ops[--nregistered_ops] = NULL;
			refresh_any_am();
			return;
		}
	}
}

const SiftStoreOps *
sift_store_ops_for_oid(Oid relid, bool is_table)
{
	if (!OidIsValid(relid))
		return NULL;
	if (!sift_store_ops_may_own(sift_relid_relam(relid), is_table))
	{
		if (!is_table)
			SIFT_NOTE_FOREIGN_PROBE();
		return NULL;
	}
	for (int i = 0; i < nregistered_ops; i++)
		if (registered_ops[i]->owns_rel(relid, is_table))
			return registered_ops[i];
	return NULL;
}

const SiftStoreOps *
sift_store_ops_require(Oid relid, bool is_table)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(relid, is_table);

	if (ops == NULL)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						errmsg("relation %s is no longer stored by a format of pg_sift", sift_rel_label(relid)),
						errhint("Run the statement again: its plan was made before the access method of the relation changed.")));
	return ops;
}

const SiftOrderOps *
sift_store_order_ops(Oid relid, bool is_table)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(relid, is_table);

	return ops != NULL ? ops->order : NULL;
}

bool
sift_store_ops_may_own(Oid relam, bool is_table)
{
	const SiftCatalog *cat = sift_catalog();

	if (relam == (is_table ? cat->tbl_am : cat->col_am) && relam != InvalidOid)
		return true;
	for (int i = 0; i < nregistered_ops; i++)
		if (registered_ops[i]->any_am)
			return true;
	return false;
}

bool
sift_store_ops_any(void)
{
	return nregistered_ops > 0;
}

bool
sift_store_ops_any_am(void)
{
	return any_am_ops;
}

int
sift_store_ops_count(void)
{
	return nregistered_ops;
}

const SiftStoreOps *
sift_store_ops_at(int i)
{
	if (i < 0 || i >= nregistered_ops)
		return NULL;
	return registered_ops[i];
}

#define BOTH(f)		(b->f != NULL ? a->f : NULL)

static const SiftOrderOps *
order_intersect(const SiftOrderOps *a, const SiftOrderOps *b, MemoryContext cx)
{
	SiftOrderOps *o;

	if (a == b || a == NULL || b == NULL)
		return a == b ? a : NULL;
	o = MemoryContextAlloc(cx, sizeof(*o));
	*o = *a;
	o->scan_rows = BOTH(scan_rows);
	o->rows_serves = o->scan_rows != NULL ? a->rows_serves & b->rows_serves : 0;
	o->topn_open = BOTH(topn_open);
	return o;
}

static const SiftZoneOps *
zone_intersect(const SiftZoneOps *a, const SiftZoneOps *b, MemoryContext cx)
{
	SiftZoneOps *o;

	if (a == b || a == NULL || b == NULL)
		return a == b ? a : NULL;
	o = MemoryContextAlloc(cx, sizeof(*o));
	*o = *a;
	o->table_text = a->table_text && b->table_text;
	o->table_star = a->table_star && b->table_star;
	o->table_json = a->table_json && b->table_json;
	o->batch_cols = a->batch_cols == 0 ? b->batch_cols : b->batch_cols == 0 ? a->batch_cols : Min(a->batch_cols, b->batch_cols);
	o->in_keys_max = Min(a->in_keys_max, b->in_keys_max);
	o->scan_table = BOTH(scan_table);
	o->scan_run = BOTH(scan_run);
	o->scan_arms = BOTH(scan_arms);
	return o;
}

static const SiftJsonbOps *
jsonb_intersect(const SiftJsonbOps *a, const SiftJsonbOps *b, MemoryContext cx)
{
	SiftJsonbOps *o;

	if (a == b || a == NULL || b == NULL)
		return a == b ? a : NULL;
	o = MemoryContextAlloc(cx, sizeof(*o));
	*o = *a;
#define AND(f)		o->f = a->f && b->f
	AND(key_exists);
	AND(key_presence);
	AND(exact_values);
	AND(array_length);
	AND(unnest_keys);
	AND(int_casts);
	AND(doc_presence);
	AND(row_quals);
	AND(path_casts);
	AND(raise_after_quals);
	AND(raise_after_filter);
	AND(raise_in_groups);
	AND(unnest_raise_rows);
	AND(tests_raise_in_groups);
	AND(streams);
	AND(where_flags);
	AND(table_elems);
#undef AND
	o->paths_plan_cheap = BOTH(paths_plan_cheap);
	o->paths_exact = BOTH(paths_exact);
	o->float8_paths_bounded = BOTH(float8_paths_bounded);
	o->unnest_run = BOTH(unnest_run);
	o->unnest_arms = BOTH(unnest_arms);
	o->unnest_two_level = BOTH(unnest_two_level);
	o->unnest_two_level_multi = BOTH(unnest_two_level_multi);
	o->two_lookup_distinct_ok = BOTH(two_lookup_distinct_ok);
	o->two_gran_set_new = BOTH(two_gran_set_new);
	o->unnest_par = BOTH(unnest_par);
	return o;
}

static const SiftScopeOps *
scope_intersect(const SiftScopeOps *a, const SiftScopeOps *b, MemoryContext cx)
{
	SiftScopeOps *o;

	if (a == b || a == NULL || b == NULL)
		return a == b ? a : NULL;
	o = MemoryContextAlloc(cx, sizeof(*o));
	*o = *a;
	o->readiness = BOTH(readiness);
	o->derived_layout = BOTH(derived_layout);
	o->excl_ok = BOTH(excl_ok);
	o->ring_col = BOTH(ring_col);
	o->exec = BOTH(exec);
	o->key_members = BOTH(key_members);
	o->upper_paths = BOTH(upper_paths);
	o->topk_paths = BOTH(topk_paths);
	o->route_key = BOTH(route_key);
	o->route_member = BOTH(route_member);
	o->key_rows = BOTH(key_rows);
	o->topk_window_in_reach = BOTH(topk_window_in_reach);
	o->members_covered = BOTH(members_covered);
	o->key_summary_state = BOTH(key_summary_state);
	o->build_router = BOTH(build_router);
	o->build_member_router = BOTH(build_member_router);
	o->router_nparts = BOTH(router_nparts);
	o->router_counts = BOTH(router_counts);
	o->router_equal = BOTH(router_equal);
	o->router_intersect = BOTH(router_intersect);
	return o;
}

static const SiftHybridOps *
hybrid_intersect(const SiftHybridOps *a, const SiftHybridOps *b, MemoryContext cx)
{
	SiftHybridOps *o;

	if (a == b || a == NULL || b == NULL)
		return a == b ? a : NULL;
	o = MemoryContextAlloc(cx, sizeof(*o));
	*o = *a;
	o->numeric_keys = a->numeric_keys && b->numeric_keys;
	o->scan = BOTH(scan);
	o->survey = BOTH(survey);
	o->table_has_preds = BOTH(table_has_preds);
	o->fold_begin = BOTH(fold_begin);
	o->fold_cols = BOTH(fold_cols);
	o->fold_batch_scored = BOTH(fold_batch_scored);
	o->fold_end = BOTH(fold_end);
	o->can_hybrid = BOTH(can_hybrid);
	o->open_hybrid = BOTH(open_hybrid);
	o->batch_scores = BOTH(batch_scores);
	return o;
}

const SiftStoreOps *
sift_store_caps_intersect(const SiftStoreOps *a, const SiftStoreOps *b, MemoryContext cx)
{
	SiftStoreOps *o;

	if (a == b || a == NULL || b == NULL)
		return a == b ? a : NULL;
	o = MemoryContextAlloc(cx, sizeof(*o));
	*o = *a;
	o->order = order_intersect(a->order, b->order, cx);
	o->zone = zone_intersect(a->zone, b->zone, cx);
	o->jsonb = jsonb_intersect(a->jsonb, b->jsonb, cx);
	o->preagg = BOTH(preagg);
	o->scope = scope_intersect(a->scope, b->scope, cx);
	o->hybrid = hybrid_intersect(a->hybrid, b->hybrid, cx);
	o->gpu = BOTH(gpu);
	o->dict = BOTH(dict);
	o->par = BOTH(par);
	o->conn = BOTH(conn);
	return o;
}
