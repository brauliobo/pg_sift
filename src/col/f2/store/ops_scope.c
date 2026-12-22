/*
 * col/f2/store/ops_scope.c - SiftScopeOps of format major 2: what the summary of a scope of an index or a sift_table keeps (col/f2/scope/scope.h) for the scope planner (agg/scope/plan.c), the
 * executor of the plans that read it (col/f2/agg/scope/run.c), the members of a key, and the router that keeps a scan to the granules of one scope key (f2_scope_route.h).
 */
/* check-memory: allow-allocs the codes of the keys of one statement */
#include "postgres.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/xact.h"
#include "catalog/pg_class.h"
#include "catalog/pg_class_d.h"
#include "common/hashfn.h"
#include "common/int.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/rel.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"

#include "col/col.h"
#include "col/am/preds.h"
#include "col/f2/f2.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/plan_synopsis.h"
#include "col/f2/scope/route.h"
#include "col/f2/scope/storage.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/agg/scope/int.h"
#include "col/scope/scope.h"
#include "core/cmp.h"
#include "core/errctx.h"
#include "core/horizon.h"

StaticAssertDecl(SIFT_SCOPE_MEAS_CAP == SIFT_SCOPE_LAYOUT_MEAS, "the layout of a scope holds the measures of the summary");

/* A table that declares scopes, or an index that does, tracks its changes and is not stale: its summary is current */
static bool
scope_readable(Relation rel)
{
	return sift_f2_scoped(rel) && (rel->rd_rel->relkind != RELKIND_INDEX || (sift_col_rel(rel)->track && !sift_col_rel(rel)->stale));
}

static bool
scope_layout_storage(Relation rel, Relation summary, int ord, SiftScopeLayout *out)
{
	SiftF2ScopeLayout l;
	SiftErrCtx	ctx;
	bool		found;

	sift_errctx_push(&ctx, RelationGetRelid(rel));
	found = sift_f2_scope_layout_storage(&(SiftScopeStorage) {rel, summary}, ord, &l);
	sift_errctx_pop(&ctx);
	if (!found)
		return false;
	*out = (SiftScopeLayout) {.summary_gen = l.summary_gen,.ring_cols = l.ring_cols,.topk = l.topk,.member_col = l.member_col,.time_col = l.time_col,.has_entity_month = l.has_entity_month,.has_em_day_masks = l.has_em_day_masks,.has_dsets = l.has_dsets,.nmeas = l.nmeas,.float_meas = l.float_meas,.bin_meas = l.bin_meas,.complete_map_meas = l.complete_map_meas,.ndims = l.ndims,.nrollups = l.nrollups,.nlist_cubes = l.nlist_cubes};
	memcpy(out->meas_col, l.meas_col, sizeof(l.meas_col));
	memcpy(out->meas_path, l.meas_path, sizeof(l.meas_path));
	memcpy(out->meas_key, l.meas_key, sizeof(l.meas_key));
	memcpy(out->bin_cut, l.bin_cut, sizeof(l.bin_cut));
	memcpy(out->meas_scale, l.meas_scale, sizeof(l.meas_scale));
	memcpy(out->dims, l.dims, sizeof(l.dims));
	memcpy(out->rollups, l.rollups, sizeof(l.rollups));
	memcpy(out->list_cubes, l.list_cubes, sizeof(l.list_cubes));
	return true;
}

static bool
scope_layout(Relation rel, int ord, SiftScopeLayout *out)
{
	return scope_layout_storage(rel, rel, ord, out);
}

static bool
derived_layout(Relation base, Relation summary, SiftScopeLayout *out)
{
	return scope_layout_storage(base, summary, 0, out);
}

/* An integer to an integer, a date, timestamp or timestamptz to its own type, a string to a string, a uuid to a uuid: the codes of the key map, or the word itself */
static bool
scope_key_codes(Oid key_type, Oid typid)
{
	return sift_keymap_same_kind(key_type, typid) || (sift_scope_word_type(key_type) && typid == key_type);
}

/* The codes of the keys, ascending and each once: what the pairs and the summary hold of them */
static int64 *
key_codes_of(Oid key_type, SiftKeyMap *km, const Datum *keys, int nkeys, uint32 *n)
{
	int64	   *codes = palloc(Max(nkeys, 1) * sizeof(int64));

	for (int i = 0; i < nkeys; i++)
		codes[i] = sift_scope_key_code(key_type, km, keys[i]);
	*n = sift_i64_sort_unique(codes, (uint32) nkeys);
	return codes;
}

static SiftScopeSpan
scope_time_span(Relation rel, const ScanKeyData *quals, int nquals)
{
	const SiftF2Store *s = sift_f2_store_open(rel);
	const int	leaf = s->spec.time_cols[0] - 1;
	/* check-memory: allow the schema and leaf map outlive the relcache entry; no catalog access before copying them */
	ColKeys ck = {.defs = s->schema->cols,.ndefs = s->schema->ncols,.first = s->att_first,.idesc = RelationGetDescr(rel)};
	SiftScopeSpan span = {.lo = PG_INT64_MIN,.hi = PG_INT64_MAX};
	int64		unit;
	int			attno;

	if (leaf < 0)
		return SIFT_SPAN_ALL;
	attno = ck.defs[leaf].attno;
	unit = ck.defs[leaf].type == SIFT_COLT_DATE ? USECS_PER_DAY : 1;
	for (int i = 0; i < nquals; i++)
	{
		SiftColPred pred;
		bool		use;
		int64		lo,
					hi;

		if (quals[i].sk_attno != attno || (quals[i].sk_flags & SK_ROW_HEADER))
			continue;
		if (!sift_col_key_preds(&quals[i], 1, &ck, &pred) || !sift_f2_time_window_leaf(leaf, &pred, 1, &use, &lo, &hi))
			return (SiftScopeSpan) {0};
		if (!use)
			continue;
		if (lo == PG_INT64_MAX || (lo != PG_INT64_MIN && pg_mul_s64_overflow(lo, unit, &lo)) ||
			(hi != PG_INT64_MAX && pg_mul_s64_overflow(hi + 1, unit, &hi)))
			return SIFT_SPAN_ALL;
		span.lo = Max(span.lo, lo);
		span.hi = Min(span.hi, hi);
	}
	span.hi_open = span.hi == PG_INT64_MAX;
	span.all = span.lo == PG_INT64_MIN && span.hi_open;
	return span;
}

/* The members of the keys and the granules of the keys that the summary names (NULL when it cannot route) */
static void
scope_key_members(Relation heap, Relation rel, int ord, Snapshot snap, Oid key_type, const Datum *keys, int nkeys, Oid member_type, const ScanKeyData *quals, int nquals, MemoryContext cx, bool by_key, SiftScopeMembers *out,
				  const struct SiftScopeRouter **router)
{
	sift_phase_visit(sift_resource_id(scope_members_lookup, f2_scope_key_members_visits, count));
	SiftErrCtx	ctx;
	SiftKeyMap *km;
	uint32		n;
	const int64 *codes;

	sift_errctx_push(&ctx, RelationGetRelid(rel));
	km = sift_keymap_type(key_type) ? sift_f2_scope_keymap(rel, ord) : NULL;
	codes = key_codes_of(key_type, km, keys, nkeys, &n);
	sift_f2s_key_members(heap, rel, NULL, ord, snap, km, codes, n, member_type, by_key, out);
	for (uint32 i = 0; i < (by_key ? n : 1); i++)
	{
		router[i] = NULL;
		if (out[i].n > 0 && out[i].member != NULL)
		{
			const SiftScopeSpan span = scope_time_span(rel, quals, nquals);

			router[i] = sift_f2_scope_build_router(rel, ord, snap, codes + i, by_key ? 1 : n, km, &span, cx);
		}
	}
	sift_errctx_pop(&ctx);
}

static void
scope_upper_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	sift_agg_scope_upper_paths(&sift_f2_scope_ops, root, input_rel, output_rel, extra);
}

static void
scope_topk_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel)
{
	sift_agg_scope_topk_paths(&sift_f2_scope_ops, root, input_rel, output_rel);
}

static bool
scope_route_key(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *pairs, IndexOptInfo *ix, AttrNumber fact_att, AttrNumber pairs_att, int *ord, Expr **keys, Oid *summary)
{
	return sift_agg_scope_route_key(&sift_f2_scope_ops, root, fact, pairs, ix, fact_att, pairs_att, ord, keys, summary);
}

static bool
scope_route_member(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *dim, IndexOptInfo *ix, AttrNumber fact_att, int *ord, Oid *summary)
{
	return sift_agg_scope_route_member(&sift_f2_scope_ops, root, fact, dim, ix, fact_att, ord, summary);
}

typedef bool (*ScopeMetaVisitFn) (Relation owner, int ord, const SiftScopeMeta *meta, void *arg);

static bool
with_scope_meta(Oid base_oid, Oid summary_oid, int ord, ScopeMetaVisitFn fn, void *arg)
{
	Relation	base = try_relation_open(base_oid, AccessShareLock);
	Relation	summary = OidIsValid(summary_oid) ? try_index_open(summary_oid, AccessShareLock) : NULL;
	Relation	owner = summary != NULL ? summary : base;
	SiftScopeMeta meta;
	bool		ok = false;

	if (base != NULL && (!OidIsValid(summary_oid) || summary != NULL))
	{
		sift_horizon_vacuum_read_begin(owner);
		PG_TRY();
		{
			if (sift_scope_storage_open(&(SiftScopeStorage) {base, owner}, ord, &meta, SIFT_SMETA_OPEN_LAZY_TOPK))
			{
				ok = fn(owner, ord, &meta, arg);
				sift_scope_meta_close(&meta);
			}
		}
		PG_FINALLY();
		{
			sift_horizon_vacuum_read_end(owner);
		}
		PG_END_TRY();
	}
	if (summary != NULL)
		index_close(summary, NoLock);
	if (base != NULL)
		relation_close(base, NoLock);
	return ok;
}

typedef struct KeyRowsCtx
{
	const int64 *keys;
	int			nkeys;
	uint64	   *rows;
} KeyRowsCtx;

static bool
visit_key_rows(Relation owner, int ord, const SiftScopeMeta *meta, void *arg)
{
	KeyRowsCtx *ctx = arg;
	Snapshot	snap = sift_f2s_fresh_snapshot();
	bool		ok = false;

	if (snap != NULL && sift_f2s_pairs_unchanged(owner, ord, meta, snap))
	{
		for (int i = 0; i < ctx->nkeys; i++)
		{
			SiftScopeL2Root scratch;
			const SiftScopeL2Root *r = sift_scope_l2_find(meta, ctx->keys[i], &scratch);

			if (r != NULL)
				*ctx->rows += r->row_count;
		}
		ok = true;
	}
	if (snap != NULL)
		UnregisterSnapshot(snap);
	return ok;
}

typedef struct ScopeMemoKey
{
	Oid			base_oid;
	Oid			summary_oid;
	int			ord;
	int			nkeys;
	uint64		keys_hash;
	const int64 *keys;
} ScopeMemoKey;

typedef struct KeyRowsMemo
{
	ScopeMemoKey key;
	uint64		inval;
	CommandId	cid;
	bool		ok;
	uint64		rows;
} KeyRowsMemo;

typedef struct KeyStateMemo
{
	ScopeMemoKey key;
	uint64		inval;
	CommandId	cid;
	bool		ok;
	bool		published;
	int			dirty_members;
	double		dirty_lookup_pages;
} KeyStateMemo;

static uint64
scope_keys_hash(const int64 *keys, int nkeys)
{
	return nkeys > 0 ? hash_bytes_extended((const unsigned char *) keys, (int) ((size_t) nkeys * sizeof(int64)), 0) : 0;
}

static uint32
scope_memo_hash(const void *key, Size size)
{
	const ScopeMemoKey *k = (const ScopeMemoKey *) key;
	uint64		h = hash_combine64(murmurhash64((uint64) k->base_oid),
								   murmurhash64((uint64) k->summary_oid));

	h = hash_combine64(h, murmurhash64(((uint64) (uint32) k->ord << 32) | (uint32) k->nkeys));
	h = hash_combine64(h, k->keys_hash);
	return (uint32) (h ^ (h >> 32));
}

static int
scope_memo_cmp(const void *a, const void *b, Size size)
{
	const ScopeMemoKey *l = (const ScopeMemoKey *) a;
	const ScopeMemoKey *r = (const ScopeMemoKey *) b;

	if (l->base_oid != r->base_oid || l->summary_oid != r->summary_oid ||
		l->ord != r->ord || l->nkeys != r->nkeys || l->keys_hash != r->keys_hash)
		return 1;
	return l->nkeys > 0 && memcmp(l->keys, r->keys, (size_t) l->nkeys * sizeof(int64)) != 0;
}

static HTAB *
scope_memo_htab(HTAB **entries, uint64 *epoch, MemoryContext cx, uint64 plan,
				const char *name, Size entrysize)
{
	if (*epoch != plan)
	{
		HASHCTL		ctl = {
			.keysize = sizeof(ScopeMemoKey),
			.entrysize = entrysize,
			.hcxt = cx,
			.hash = scope_memo_hash,
			.match = scope_memo_cmp
		};

		*entries = hash_create(name, 16, &ctl, HASH_ELEM | HASH_FUNCTION | HASH_COMPARE | HASH_CONTEXT);
		*epoch = plan;
	}
	return *entries;
}

static void *
scope_memo_enter(HTAB **entries, uint64 *epoch, MemoryContext cx, uint64 plan,
				 const char *name, Size entrysize, Oid base_oid, Oid summary_oid,
				 int ord, const int64 *keys, int nkeys, uint64 inval, CommandId cid,
				 bool *hit)
{
	ScopeMemoKey mkey = {
		.base_oid = base_oid,
		.summary_oid = summary_oid,
		.ord = ord,
		.nkeys = nkeys,
		.keys_hash = scope_keys_hash(keys, nkeys),
		.keys = nkeys > 0 ? keys : NULL
	};
	HTAB	   *ht = scope_memo_htab(entries, epoch, cx, plan, name, entrysize);
	struct
	{
		ScopeMemoKey key;
		uint64		inval;
		CommandId	cid;
	}		   *hdr;
	bool		found = false;

	hdr = hash_search(ht, &mkey, HASH_ENTER, &found);
	if (!found)
	{
		if (nkeys > 0)
		{
			int64	   *copy = MemoryContextAlloc(cx, (size_t) nkeys * sizeof(int64));

			memcpy(copy, keys, (size_t) nkeys * sizeof(int64));
			hdr->key.keys = copy;
		}
		else
			hdr->key.keys = NULL;
	}
	if (found && hdr->inval == inval && hdr->cid == cid)
	{
		*hit = true;
		return hdr;
	}
	hdr->inval = inval;
	hdr->cid = cid;
	*hit = false;
	return hdr;
}

static bool
scope_memo_call(HTAB **entries, uint64 *epoch, MemoryContext cx, uint64 plan,
				const char *name, Size entrysize, Oid base_oid, Oid summary_oid,
				int ord, const int64 *keys, int nkeys,
				ScopeMetaVisitFn visit, void *ctx,
				bool (*load)(const void *memo, void *ctx),
				void (*store)(void *memo, const void *ctx, bool ok))
{
	void	   *memo = NULL;
	bool		ok;

	if (cx != NULL)
	{
		bool		hit = false;

		memo = scope_memo_enter(entries, epoch, cx, plan, name, entrysize,
								base_oid, summary_oid, ord, keys, nkeys,
								SharedInvalidMessageCounter, GetCurrentCommandId(false), &hit);
		if (hit)
			return load(memo, ctx);
	}
	ok = with_scope_meta(base_oid, summary_oid, ord, visit, ctx);
	if (memo != NULL)
		store(memo, ctx, ok);
	return ok;
}

static bool
load_key_rows(const void *m, void *ctx)
{
	const KeyRowsMemo *memo = m;

	*((KeyRowsCtx *) ctx)->rows = memo->rows;
	return memo->ok;
}

static void
store_key_rows(void *m, const void *ctx, bool ok)
{
	KeyRowsMemo *memo = m;

	memo->ok = ok;
	memo->rows = *((const KeyRowsCtx *) ctx)->rows;
}

static bool
try_synopsis_key_rows(Oid summary_oid, int ord, const int64 *keys, int nkeys, uint64 *rows)
{
	Relation	summary;
	SiftScopePlanSynopsis syn;
	bool		has_syn = false;
	Snapshot	snap;
	bool		ok = false;

	if (!OidIsValid(summary_oid))
		return false;
	summary = try_index_open(summary_oid, AccessShareLock);
	if (summary == NULL)
		return false;
	(void) sift_scope_plan_synopsis_read_meta(summary, &syn, &has_syn);
	if (has_syn && (syn.hdr.flags & SIFT_SSYN_HAS_SUMMARY) != 0 &&
		syn.hdr.link_hdr.derived_state == SIFT_DERIVED_READY)
	{
		snap = sift_f2s_fresh_snapshot();
		if (snap != NULL)
		{
			if (sift_f2s_pairs_unchanged_stamps(summary, ord, syn.hdr.stamps, syn.hdr.summary_gen, snap))
			{
				uint64		total = 0;

				for (int i = 0; i < nkeys; i++)
				{
					const SiftScopePlanSynopsisKey *tk = sift_scope_plan_synopsis_find_key(&syn, keys[i]);

					if (tk != NULL)
						total += tk->row_count;
					else if (sift_scope_plan_synopsis_may_have_key(&syn, keys[i]))
						total += syn.hdr.median_key_rows;
				}
				*rows = total;
				ok = true;
			}
			UnregisterSnapshot(snap);
		}
	}
	index_close(summary, NoLock);
	return ok;
}

static bool
scope_key_rows(Oid base_oid, Oid summary_oid, int ord, const int64 *keys, int nkeys, uint64 *rows)
{
	static HTAB *entries;
	static uint64 epoch;
	uint64		plan = 0;
	MemoryContext cx = nkeys >= 0 ? sift_col_plan_memo(&plan) : NULL;
	KeyRowsCtx	ctx = {keys, nkeys, rows};

	*rows = 0;
	if (!OidIsValid(summary_oid))
		return false;
	if (try_synopsis_key_rows(summary_oid, ord, keys, nkeys, rows))
		return true;
	return scope_memo_call(&entries, &epoch, cx, plan, "sift planning scope key rows",
						   sizeof(KeyRowsMemo), base_oid, summary_oid, ord, keys, nkeys,
						   visit_key_rows, &ctx, load_key_rows, store_key_rows);
}

typedef struct TopkReachCtx
{
	const int64 *keys;
	int			nkeys;
	int64		hi;
	int			want;
	bool		in_reach;
} TopkReachCtx;

static bool
visit_topk_reach(Relation owner, int ord, const SiftScopeMeta *meta, void *arg)
{
	TopkReachCtx *ctx = arg;

	ctx->in_reach = sift_f2_scope_meta_topk_in_reach(meta, ctx->keys, ctx->nkeys, ctx->hi, ctx->want);
	return true;
}

static bool
scope_topk_window_in_reach(Oid base_oid, Oid summary_oid, int ord, const int64 *keys, int nkeys, int64 hi, int want)
{
	TopkReachCtx ctx = {keys, nkeys, hi, want, true};

	with_scope_meta(base_oid, summary_oid, ord, visit_topk_reach, &ctx);
	return ctx.in_reach;
}

typedef struct KeyStateCtx
{
	const int64 *keys;
	int			nkeys;
	bool	   *published;
	int		   *dirty_members;
	double	   *dirty_lookup_pages;
} KeyStateCtx;

static void
hop_rel_stats(Oid fact_oid, const SiftScopeRel *hop, double *pair_pages, double *tuples_out)
{
	Oid			roid = sift_conn_relation_oid(fact_oid, hop->schema, hop->name, NoLock, true);

	if (OidIsValid(roid))
	{
		HeapTuple	tup = SearchSysCache1(RELOID, ObjectIdGetDatum(roid));

		if (HeapTupleIsValid(tup))
		{
			const Form_pg_class c = (Form_pg_class) GETSTRUCT(tup);

			*pair_pages += Max((double) c->relpages, 1.0);
			if (tuples_out != NULL)
				*tuples_out = Max((double) c->reltuples, 0.0);
			ReleaseSysCache(tup);
		}
	}
}

/*
 * A dirty two-hop read inspects 3 pair journals, reconstructs/patches the pair map and checkpoint
 * from the summary relation, and runs reverse two-hop grant lookups (direct + via -> joined fan-out)
 * for each changed member.
 */
static double
twohop_dirty_lookup_pages(Relation owner, const SiftScopeSpec *spec, int dirty_members)
{
	const Oid	fact_oid = owner->rd_index != NULL ? owner->rd_index->indrelid : RelationGetRelid(owner);
	const double sum_pages = Max((double) owner->rd_rel->relpages, 1.0);
	double		pair_pages = 0.0;
	double		joined_tuples = 0.0;
	double		via_tuples = 0.0;

	hop_rel_stats(fact_oid, &spec->rel, &pair_pages, NULL);
	hop_rel_stats(fact_oid, spec->joined, &pair_pages, &joined_tuples);
	hop_rel_stats(fact_oid, spec->via, &pair_pages, &via_tuples);
	{
		const double journal_and_ckpt = sum_pages + 16.0;
		const double fanout = via_tuples > 0.0 ? Max(joined_tuples / Max(via_tuples / 32.0, 1.0), 1.0) : 1.0;
		const double reverse_probes = (double) dirty_members * (6.0 + Min(fanout * 0.25, 32.0));

		return journal_and_ckpt + pair_pages + Min(reverse_probes, pair_pages * 2.0);
	}
}

static bool
visit_key_state(Relation owner, int ord, const SiftScopeMeta *meta, void *arg)
{
	KeyStateCtx *ctx = arg;
	Snapshot	snap = sift_f2s_fresh_snapshot();

	*ctx->published = false;
	*ctx->dirty_members = 0;
	if (ctx->dirty_lookup_pages != NULL)
		*ctx->dirty_lookup_pages = 0.0;
	for (int i = 0; i < ctx->nkeys; i++)
	{
		SiftScopeL2Root scratch;

		if (sift_scope_l2_find(meta, ctx->keys[i], &scratch) != NULL)
		{
			*ctx->published = true;
			break;
		}
	}
	if (snap != NULL)
	{
		SiftKeyMap *km = sift_f2_scope_keymap(owner, ord);
		int64	   *changed = NULL;
		uint32		nchanged = 0;

		if (!sift_f2s_pair_edits(owner, ord, meta, snap, ctx->keys, (uint32) ctx->nkeys, km, &changed, &nchanged))
			*ctx->dirty_members = -1;
		else
		{
			*ctx->dirty_members = (int) nchanged;
			if (changed != NULL)
				pfree(changed);
			if (*ctx->dirty_members > 0 && ctx->dirty_lookup_pages != NULL)
			{
				const SiftScopeSpec *spec = sift_scope_specs(owner)->s[ord];

				if (spec->joined != NULL)
					*ctx->dirty_lookup_pages = twohop_dirty_lookup_pages(owner, spec, *ctx->dirty_members);
			}
		}
		UnregisterSnapshot(snap);
	}
	return true;
}

static bool
load_key_state(const void *m, void *ctx)
{
	const KeyStateMemo *memo = m;
	KeyStateCtx *c = ctx;

	*c->published = memo->published;
	*c->dirty_members = memo->dirty_members;
	*c->dirty_lookup_pages = memo->dirty_lookup_pages;
	return memo->ok;
}

static void
store_key_state(void *m, const void *ctx, bool ok)
{
	KeyStateMemo *memo = m;
	const KeyStateCtx *c = ctx;

	memo->ok = ok;
	memo->published = *c->published;
	memo->dirty_members = *c->dirty_members;
	memo->dirty_lookup_pages = *c->dirty_lookup_pages;
}

static bool
try_synopsis_key_state(Oid summary_oid, int ord, const int64 *keys, int nkeys,
					   bool *published, int *dirty_members, double *dirty_lookup_pages)
{
	Relation	summary;
	SiftScopePlanSynopsis syn;
	bool		has_syn = false;
	Snapshot	snap;
	bool		ok = false;

	if (!OidIsValid(summary_oid))
		return false;
	summary = try_index_open(summary_oid, AccessShareLock);
	if (summary == NULL)
		return false;
	(void) sift_scope_plan_synopsis_read_meta(summary, &syn, &has_syn);
	if (has_syn && (syn.hdr.flags & SIFT_SSYN_HAS_SUMMARY) != 0 &&
		syn.hdr.link_hdr.derived_state == SIFT_DERIVED_READY)
	{
		snap = sift_f2s_fresh_snapshot();
		if (snap != NULL)
		{
			if (sift_f2s_pairs_unchanged_stamps(summary, ord, syn.hdr.stamps, syn.hdr.summary_gen, snap))
			{
				*published = false;
				*dirty_members = 0;
				if (dirty_lookup_pages != NULL)
					*dirty_lookup_pages = 0.0;
				for (int i = 0; i < nkeys; i++)
				{
					if (sift_scope_plan_synopsis_may_have_key(&syn, keys[i]))
					{
						*published = true;
						break;
					}
				}
				ok = true;
			}
			UnregisterSnapshot(snap);
		}
	}
	index_close(summary, NoLock);
	return ok;
}

static bool
scope_key_summary_state(Oid base_oid, Oid summary_oid, int ord, const int64 *keys, int nkeys,
						bool *published, int *dirty_members, double *dirty_lookup_pages)
{
	static HTAB *entries;
	static uint64 epoch;
	uint64		plan = 0;
	MemoryContext cx = nkeys >= 0 ? sift_col_plan_memo(&plan) : NULL;
	double		local_pages = 0.0;
	KeyStateCtx ctx = {keys, nkeys, published, dirty_members, dirty_lookup_pages != NULL ? dirty_lookup_pages : &local_pages};

	if (try_synopsis_key_state(summary_oid, ord, keys, nkeys, published, dirty_members, dirty_lookup_pages))
		return true;
	return scope_memo_call(&entries, &epoch, cx, plan, "sift planning scope key state",
						   sizeof(KeyStateMemo), base_oid, summary_oid, ord, keys, nkeys,
						   visit_key_state, &ctx, load_key_state, store_key_state);
}

static bool
scope_route_share_est(Oid summary_oid, int ord, const int64 *keys, int nkeys, double *share_out)
{
	Relation	summary;
	SiftScopePlanSynopsis syn;
	bool		has_syn = false;
	Snapshot	snap;
	bool		ok = false;

	if (!OidIsValid(summary_oid) || nkeys <= 0)
		return false;
	summary = try_index_open(summary_oid, AccessShareLock);
	if (summary == NULL)
		return false;
	(void) sift_scope_plan_synopsis_read_meta(summary, &syn, &has_syn);
	if (has_syn && (syn.hdr.flags & SIFT_SSYN_HAS_SUMMARY) != 0 &&
		syn.hdr.link_hdr.derived_state == SIFT_DERIVED_READY)
	{
		snap = sift_f2s_fresh_snapshot();
		if (snap != NULL)
		{
			if (sift_f2s_pairs_unchanged_stamps(summary, ord, syn.hdr.stamps, syn.hdr.summary_gen, snap))
			{
				if ((syn.hdr.flags & SIFT_SSYN_CLUSTERED) != 0 && syn.hdr.total_granules > 0)
				{
					uint64		grans = 0;
					bool		all_exact = true;

					for (int i = 0; i < nkeys; i++)
					{
						const SiftScopePlanSynopsisKey *tk = sift_scope_plan_synopsis_find_key(&syn, keys[i]);

						if (tk != NULL)
							grans += tk->granule_count;
						else if (sift_scope_plan_synopsis_may_have_key(&syn, keys[i]))
						{
							all_exact = false;
							break;
						}
					}
					if (all_exact)
					{
						*share_out = Min((double) grans / (double) syn.hdr.total_granules, 1.0);
						ok = true;
					}
				}
			}
			UnregisterSnapshot(snap);
		}
	}
	index_close(summary, NoLock);
	return ok;
}

static const struct SiftScopeRouter *
scope_build_router(Relation index, Relation summary, int ord, Snapshot snap, const int64 *keys, int nkeys, MemoryContext cx)
{
	SiftErrCtx	ctx;
	const struct SiftScopeRouter *r;

	sift_errctx_push(&ctx, RelationGetRelid(index));
	r = sift_f2_scope_build_router_storage(&(SiftScopeStorage) {index, summary}, ord, snap, keys, (uint32) nkeys, NULL, &SIFT_SPAN_ALL, cx);
	sift_errctx_pop(&ctx);
	return r;
}

static const struct SiftScopeRouter *
scope_build_member_router(Relation index, Relation summary, int ord, Snapshot snap, const int64 *members, int nmembers, MemoryContext cx)
{
	SiftErrCtx	ctx;
	const struct SiftScopeRouter *r;

	sift_errctx_push(&ctx, RelationGetRelid(index));
	r = sift_f2_scope_build_member_router_storage(&(SiftScopeStorage) {index, summary}, ord, snap, members, (uint32) nmembers, cx);
	sift_errctx_pop(&ctx);
	return r;
}

static bool
scope_probe_members(Relation index, Relation summary, int ord, Snapshot snap,
					const int64 *keys, int nkeys, const int64 *members, int nmembers, bool *keep)
{
	return sift_f2_scope_probe_members(&(SiftScopeStorage) {index, summary}, ord, snap,
									   keys, (uint32) nkeys, members, (uint32) nmembers, keep);
}

static void
scope_router_counts(const struct SiftScopeRouter *r, int64 *kept, int64 *total)
{
	*kept = r->mask.kept;
	*total = r->mask.n;
}

const SiftScopeOps sift_f2_scope_ops = {
	.readable = scope_readable,
	.readiness = sift_f2s_readiness,
	.derived_readiness = sift_f2s_derived_readiness,
	.nscopes = sift_f2_nscopes,
	.layout = scope_layout,
	.derived_layout = derived_layout,
	.excl_ok = sift_f2_scope_excl_ok,
	.ring_col = sift_f2_scope_ring_eligible,
	.key_codes = scope_key_codes,
	.exec = &sift_agg_scope_plan_methods,
	.key_members = scope_key_members,
	.upper_paths = scope_upper_paths,
	.topk_paths = scope_topk_paths,
	.route_key = scope_route_key,
	.route_member = scope_route_member,
	.key_rows = scope_key_rows,
	.topk_window_in_reach = scope_topk_window_in_reach,
	.members_covered = sift_f2_scope_members_covered,
	.key_summary_state = scope_key_summary_state,
	.route_share_est = scope_route_share_est,
	.build_router = scope_build_router,
	.build_member_router = scope_build_member_router,
	.router_nparts = sift_scope_router_nparts,
	.router_counts = scope_router_counts,
	.router_equal = sift_scope_router_equal,
	.router_intersect = sift_scope_router_intersect,
	.probe_members = scope_probe_members
};
