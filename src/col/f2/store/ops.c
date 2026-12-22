/*
 * col/f2/store/ops.c - the SiftStoreOps (core/store/ops.h) of format major 2: what a sift_col index and a sift_table tell the planner of Sift Aggregate (whether they own a relation, their leaf map,
 * their statistics, whether a leaf holds a class as it is stored) and the source of their batches (col/f2/agg/source.c). The sub-vtables are the files f2_store_ops_*.c. Both kinds of relation are a
 * SiftF2Store, so each function is one implementation for the index and the table; a relation that has no storage of its own (a partitioned table or index) is owned by no format.
 */
#include "postgres.h"
#include "col/f2/col_delta/idx.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/xact.h"
#include "catalog/pg_class_d.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "col/am.h"
#include "col/f2/cache.h"
#include "col/f2/key_sig.h"
#include "col/f2/store/store.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/store/schema.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/agg/col_synopsis.h"
#include "col/f2/agg/format.h"
#include "core/catname.h"
#include "core/sift.h"
#include "table/f2/tbl.h"
#include "table/dispatch.h"

static bool
f2_owns_rel(Oid relid, bool is_table)
{
	const char	relkind = get_rel_relkind(relid);

	if (is_table)
		return (relkind == RELKIND_RELATION || relkind == RELKIND_MATVIEW) && sift_tbl_is_f2_oid(relid);
	return relkind == RELKIND_INDEX && sift_col_index_oid_engine(relid) == SIFT_FORMAT2_MAJOR && !sift_col_index_stale(relid);
}

/* the leaf of attribute att when it is one: a scalar of lane 0 the scan decodes as it is stored */
static const SiftColDef *
scalar_leaf(const SiftF2Store *st, int att)
{
	const SiftColDef *d;

	if (att < 1 || att > st->natts || sift_f2_store_attr_leaves(st, att) != 1)
		return NULL;
	d = &st->schema->cols[st->att_first[att]];
	if (d->lane != 0 || d->kind != SIFT_COLK_SCALAR || (d->flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED)) || d->path[0] != '\0')
		return NULL;
	return d;
}

/* the attribute is held whole in leaves the scan decodes as a datum: the one cell of a table, the leaves of the type of an index */
static bool
datum_leaf(const SiftF2Store *st, int att)
{
	const int	n = att < 1 || att > st->natts ? 0 : sift_f2_store_attr_leaves(st, att);

	return st->host->host_kind != SIFT_F2_HOST_INDEX ? n > 0 : n > 0 && sift_col_def_datum_ok(&st->schema->cols[st->att_first[att]], n);
}

bool
sift_f2_ops_leaf_holds(Oid relid, bool is_table, int att, int cls)
{
	const SiftF2Store *st = sift_f2_store_from_oid(relid);
	const SiftColDef *d;

	if ((SiftAggClass) cls == SAGG_C_DATUM)
		return datum_leaf(st, att);
	if (st->host->host_kind != SIFT_F2_HOST_INDEX && (SiftAggClass) cls == SAGG_C_TEXT)
		return datum_leaf(st, att) && !(st->schema->cols[st->att_first[att]].flags & SIFT_COLD_LOSSY);
	d = scalar_leaf(st, att);

	if (d == NULL)
		return false;
	switch ((SiftAggClass) cls)
	{
		case SAGG_C_I32:
		case SAGG_C_I64:
		case SAGG_C_BOOL:
			return d->store == SIFT_COLS_INT;
		case SAGG_C_F64:
			return d->store == SIFT_COLS_F4 || d->store == SIFT_COLS_F8;
		case SAGG_C_TEXT:
			return d->store == SIFT_COLS_STR;
		default:
			return false;
	}
}

/* every part of the sift_table is in the key it has now: a part written before the key changed keeps the order it was written in (col/f2/key_sig.h) */
static bool
parts_in_key(Oid relid, const SiftF2Store *st)
{
	Relation	rel = relation_open(relid, AccessShareLock);
	bool		ok = sift_f2_key_trusted_gen(rel, sift_f2_spec_key_sig(&st->spec)) == 0;

	relation_close(rel, AccessShareLock);
	return ok;
}

/* the parts are written sorted by the columns of key_order, so a prefix of them, ascending with the NULLs last, is an order of the rows the merge of the parts keeps */
bool
sift_f2_ops_sorted_by(Oid relid, bool is_table, const int *atts, int n)
{
	const SiftF2Store *st = sift_f2_store_from_oid(relid);

	if (n > st->nkey || (is_table && !parts_in_key(relid, st)))
		return false;
	for (int i = 0; i < n; i++)
		if (scalar_leaf(st, atts[i]) == NULL || st->att_first[atts[i]] != st->key_cols[i] || st->spec.sort_flags[i] != 0)
			return false;
	return true;
}

static const void *
dup_of(const void *src, Size len)
{
	return memcpy(palloc(len), src, len);
}

/* the kind and hint of every leaf: the store keeps those of its stored leaves, the virtual scope leaves after them take theirs from their definition */
static void
leaf_kinds(const SiftF2Store *st, SiftCellKind **kinds, uint8 **hints)
{
	const int	ncols = st->schema->ncols;

	*kinds = palloc(Max(ncols, 1) * sizeof(SiftCellKind));
	*hints = palloc(Max(ncols, 1));
	for (int c = 0; c < ncols; c++)
	{
		(*kinds)[c] = c < st->ncols ? st->kinds[c] : sift_f2_def_kind(&st->schema->cols[c]);
		(*hints)[c] = c < st->ncols ? st->hints[c] : sift_f2_def_hint(&st->schema->cols[c]);
	}
}

/* The schema is the caller's, in its memory context: the store it is read from is dropped when the relation is invalidated, which a lock taken later in the statement may cause */
static bool
f2_schema(Oid relid, bool is_table, SiftStoreSchema *out)
{
	Relation	rel = relation_open(relid, AccessShareLock);
	SiftF2Store *st = sift_f2_store_open(rel);
	const bool	paths = !is_table || st->paths == NULL || sift_tbl_f2_paths_ready(rel, st);
	const int	ncols = st->schema->ncols;
	int		   *nleaves = palloc0((st->natts + 1) * sizeof(int));
	SiftCellKind *kinds;
	uint8	   *hints;

	relation_close(rel, NoLock);
	for (int a = 1; a <= st->natts; a++)
		nleaves[a] = !paths && st->path_first[a] >= 0 ? 1 : sift_f2_store_attr_leaves(st, a);
	leaf_kinds(st, &kinds, &hints);
	*out = (SiftStoreSchema) {.natts = st->natts,.is_table = is_table,.has_jsonb = st->has_jsonb,.leaves = sift_cschema_create(CurrentMemoryContext, st->schema->cols, ncols),
		.att_first = dup_of(st->att_first, (st->natts + 1) * sizeof(int)),.att_nleaves = nleaves,
		.att_opfamily = st->opfamily != NULL ? dup_of(st->opfamily, (st->natts + 1) * sizeof(Oid)) : NULL,
		.leaf_kinds = kinds,.leaf_hints = hints};
	return true;
}

static int
f2_card_leaf(Oid relid, int col)
{
	Relation	irel = index_open(sift_rel_must_exist(relid), AccessShareLock);
	const int	leaf = col >= 0 && col < sift_col_rel(irel)->natts ? sift_col_rel(irel)->first[col + 1] : -1;

	index_close(irel, NoLock);
	return leaf;
}

/* The fraction of the rows the heap shows without a visit: the pages its visibility map has all-visible; a sift_table decides visibility in its store, so none needs the heap */
static double
allvis_frac(Relation rel, bool is_table)
{
	Form_pg_class heap;
	Relation	hrel;
	double		frac;

	if (is_table)
		return 1.0;
	hrel = relation_open(rel->rd_index->indrelid, AccessShareLock);
	heap = hrel->rd_rel;
	frac = heap->relpages > 0 ? Min(1.0, (double) heap->relallvisible / heap->relpages) : 0.0;
	relation_close(hrel, AccessShareLock);
	return frac;
}

typedef struct StatsMemo
{
	SiftPlanRelKey key;
	uint64		inval;
	CommandId	cid;
	SiftStoreStats stats;
} StatsMemo;

static HTAB *
stats_memo_table(MemoryContext cx, uint64 plan)
{
	static HTAB *stats;
	static uint64 epoch;

	return sift_col_plan_memo_htab(&stats, &epoch, cx, plan, "sift planning store stats",
								   sizeof(SiftPlanRelKey), sizeof(StatsMemo));
}

static bool
f2_stats(Oid relid, bool is_table, SiftStoreStats *out)
{
	uint64		memo_plan;
	MemoryContext cx = sift_col_plan_memo(&memo_plan);
	HTAB	   *stats_ht = NULL;
	SiftPlanRelKey mkey = sift_col_plan_rel_key(relid, is_table);
	uint64		inval = 0;
	CommandId	cid = 0;
	Relation	rel;
	const SiftPlanSnapshot *plan;
	double		addr_frac;

	if (cx != NULL)
	{
		StatsMemo  *entry;

		stats_ht = stats_memo_table(cx, memo_plan);
		entry = sift_col_plan_memo_find_rel(stats_ht, relid, is_table, &inval, &cid);
		if (entry != NULL && entry->inval == inval && entry->cid == cid)
		{
			*out = entry->stats;
			return true;
		}
	}

	rel = relation_open(relid, AccessShareLock);
	{
		uint64		syn_live = 0;

		if (sift_col_plan_synopsis_stats(rel, &syn_live))
		{
			*out = (SiftStoreStats) {
				.live_rows = (double) syn_live,
				.stored_bytes = (uint64) RelationGetNumberOfBlocks(rel) * BLCKSZ,
				.allvis_frac = allvis_frac(rel, is_table),
				.addr_frac = 0.0
			};
			relation_close(rel, AccessShareLock);
			if (stats_ht != NULL)
			{
				StatsMemo  *entry = hash_search(stats_ht, &mkey, HASH_ENTER, NULL);

				*entry = (StatsMemo) {.key = mkey,.inval = inval,.cid = cid,.stats = *out};
			}
			return true;
		}
	}
	plan = sift_plan_cache_get_plan(rel);
	addr_frac = is_table ? 0.0 : sift_plan_tail_stats(rel, &plan, cx != NULL ? cx : CurrentMemoryContext).addr_frac;

	*out = (SiftStoreStats) {.live_rows = (double) (plan->total_rows - Min(plan->total_dead, plan->total_rows)),.stored_bytes = (uint64) RelationGetNumberOfBlocks(rel) * BLCKSZ,
		.allvis_frac = allvis_frac(rel, is_table),.addr_frac = addr_frac};
	relation_close(rel, AccessShareLock);
	if (stats_ht != NULL)
	{
		StatsMemo  *entry = hash_search(stats_ht, &mkey, HASH_ENTER, NULL);

		*entry = (StatsMemo) {.key = mkey,.inval = inval,.cid = cid,.stats = *out};
	}
	return true;
}

static SiftAggSource *
f2_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted)
{
	return (in->is_table ? sift_f2_agg_source_open : sift_f2_agg_index_open) (estate, in, quals, sorted);
}

static bool
f2_cached_open(Oid relid)
{
	Relation	rel = relation_open(relid, AccessShareLock);
	const bool	cached = sift_plan_cache_open_cached(rel);

	relation_close(rel, AccessShareLock);
	return cached;
}

const SiftStoreOps sift_f2_store_ops = {
	.delta = &sift_f2_delta_ops,
	.name = "f2",
	.owns_rel = f2_owns_rel,
	.schema = f2_schema,
	.stats = f2_stats,
	.cached_open = f2_cached_open,
	.range_prune = sift_f2_agg_range_prune,
	.card_view = sift_f2_agg_card_view,
	.card_leaf = f2_card_leaf,
	.open = f2_open,
	.leaf_holds = sift_f2_ops_leaf_holds,
	.order = &sift_f2_order_ops,
	.preagg = &sift_f2_preagg_ops,
	.scope = &sift_f2_scope_ops,
	.hybrid = &sift_f2_hybrid_ops,
	.gpu = &sift_f2_gpu_ops,
	.zone = &sift_f2_zone_ops,
	.dict = &sift_f2_dict_ops,
	.par = &sift_f2_par_ops,
	.jsonb = &sift_f2_jsonb_ops
};
