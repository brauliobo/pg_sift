/*
 * col/f2/cache.c - the per-backend snapshot of the partition directory and the part lists of an index of format major 2 (f2_cache.h).
 */
#include "postgres.h"
#include "core/steps.h"
#include "core/bounds.h"

#include "access/xact.h"
#include "access/xlog.h"
#include "lib/ilist.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/memutils.h"

#include "agg/stats.h"
#include "col/api/rel.h"
#include "col/f2/meta.h"
#include "col/f2/cache.h"
#include "col/f2/cube/map_meas.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/scope.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/cachebudget.h"
#include "core/cache_lru.h"
#include "core/f2/manifest/int.h"
#include "core/shm/manifest.h"

#define SIFT_CARD_VERSION_TOL	16

#include "col/f2/cache_int.h"

#ifdef SIFT_TESTING
SiftPlanCacheStats sift_plan_cache_stats;
#define PLAN_STAT(f, n)		(sift_plan_cache_stats.f += (n))
#else
#define PLAN_STAT(f, n)		((void) 0)
#endif

typedef struct Unpin
{
	MemoryContextCallback cb;
	SiftPlanSnapshot *snap;		/* stays as it is while it is pinned: only a snapshot nobody pins is reloaded or freed */
} Unpin;

typedef struct PlanEntry
{
	RelFileLocator locator;		/* first: the hash key */
	SiftPlanSnapshot *snap;		/* in its own cx */
} PlanEntry;

static HTAB *cache;
static MemoryContext cache_cx;
static SiftPinLru eviction;

static dlist_head lru = DLIST_STATIC_INIT(lru);

/* The snapshot is no more found: it goes now, or with the last pin of a statement that still reads it */
static void
unlink_entry(SiftPlanSnapshot *s)
{
	if (s->retired)
		return;
	dlist_delete(&s->queue);
	dlist_delete(&s->node);
	hash_search(cache, &s->locator, HASH_REMOVE, NULL);
	s->retired = true;
}

void
sift_plan_card_cx_release(MemoryContext card_cx, uint32 *card_refs)
{
	if (card_cx == NULL)
		return;
	if (card_refs != NULL && --(*card_refs) > 0)
		return;
	sift_cache_delete_context(card_cx);
}

static void
snap_card_release_cb(void *arg)
{
	SiftPlanSnapshot *s = (SiftPlanSnapshot *) arg;

	if (s->card_refs != NULL)
	{
		MemoryContext card_cx = s->card_cx;
		uint32	   *card_refs = s->card_refs;

		s->card_cx = NULL;
		s->card_refs = NULL;
		sift_plan_card_cx_release(card_cx, card_refs);
	}
}

static void
retire(SiftPlanSnapshot *s)
{
	if (s->retired)
		return;
	unlink_entry(s);
	if (s->pins == 0)
		sift_cache_delete_context(s->cx);
}

static SiftPlanSnapshot *
cached(const RelFileLocator *locator)
{
	PlanEntry  *e = cache != NULL ? hash_search(cache, locator, HASH_FIND, NULL) : NULL;

	return e != NULL ? e->snap : NULL;
}

static bool
snapshot_matches(const SiftPlanSnapshot *s, const SiftShmIndexMeta *meta)
{
	return s != NULL && s->manifest_version == meta->manifest_version && s->scope_dir_gen == meta->scope_dir_gen;
}

static SiftPlanSnapshot *
victim(bool force)
{
	SiftPlanSnapshot *s = sift_lru_first(&eviction, SiftPlanSnapshot, queue);

	if (s && !force
#ifdef SIFT_TESTING
		&& !sift_cache_stress
#endif
		&& !dlist_has_next(&lru, &s->node) &&
		sift_cache_used_in_xact(s->used) && s->size <= sift_cache_limit_bytes() / 4)
		return NULL;
	return s;
}

static uint64
plan_oldest(void *ctx pg_attribute_unused())
{
	SiftPlanSnapshot *s = victim(false);

	return s ? s->used : UINT64_MAX;
}

static bool
plan_evict_one(void *ctx pg_attribute_unused())
{
	SiftPlanSnapshot *s = victim(false);

	if (s == NULL)
		return false;
	retire(s);
	return true;
}

void
sift_plan_cache_evict_all(void)
{
	for (SiftPlanSnapshot *s; (s = victim(true)) != NULL;)
		retire(s);
	if (cache != NULL && hash_get_num_entries(cache) == 0)
	{
		sift_cache_destroy_hash(cache);
		cache = NULL;
	}
}

static void
plan_evict_all(void *ctx pg_attribute_unused())
{
	sift_plan_cache_evict_all();
}

/* The snapshot of a relation file whose generations start again */
void sift_plan_cache_forget(const RelFileLocator *locator) { SiftPlanSnapshot *s = cached(locator); if (s != NULL) retire(s); }

static SiftCacheCounts plan_counts;

static Size plan_bytes(void *ctx pg_attribute_unused()) { return sift_cache_cx_bytes(cache_cx); }

static const SiftCacheKind plan_kind = {"col_f2_part_cache", plan_oldest, plan_evict_one, plan_evict_all, &plan_counts, plan_bytes};

static void
cache_init(void)
{
	HASHCTL		ctl = {.keysize = sizeof(RelFileLocator),.entrysize = sizeof(PlanEntry)};

	if (cache_cx == NULL)
	{
		cache_cx = sift_cache_create_context("sift cache plan snapshots");
		sift_cache_register(&plan_kind);
	}
	ctl.hcxt = cache_cx;
	cache = hash_create("sift cache plan snapshots", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
}

static void
unpin(void *arg)
{
	SiftPlanSnapshot *s = ((Unpin *) arg)->snap;

	if (--s->pins > 0)
		return;
	if (s->retired)
		sift_cache_delete_context(s->cx);
	else
	{
		s->used = sift_cache_tick();
		sift_lru_move(&eviction, &s->queue, false);
		if (s->card_old == NULL)
			return;
		sift_cache_delete_context(s->card_old);
		s->card_old = NULL;
	}
}

static const SiftPlanSnapshot *
pin(SiftPlanSnapshot *s, MemoryContext mcxt)
{
	Unpin	   *u = MemoryContextAlloc(mcxt, sizeof(Unpin));

	s->pins++;
	s->used = sift_cache_tick();
	sift_lru_move(&eviction, &s->queue, true);
	dlist_move_tail(&lru, &s->node);
	u->cb = (MemoryContextCallback) {unpin, u, NULL};
	u->snap = s;
	MemoryContextRegisterResetCallback(mcxt, &u->cb);
	return s;
}

#define PART_ID_HT_MIN_PARTITIONS	16

static uint32
part_id_home(uint64 part_id, uint32 mask)
{
	return (uint32) (sift_fmix64(part_id) & mask);
}

/* The table of the places of entries[0 .. n) by part_id: a slot holds the place plus one, 0 is empty */
static uint32 *
part_id_table(const SiftPartitionEntry *entries, int n, uint32 *mask)
{
	uint32		size = pg_nextpower2_32(Max(2 * (uint32) n, 32));
	uint32	   *ht = palloc0(size * sizeof(uint32));

	*mask = size - 1;
	for (int i = 0; i < n; i++)
	{
		uint32		h = part_id_home(entries[i].part_id, *mask);

		while (ht[h] != 0)
			h = (h + 1) & *mask;
		ht[h] = i + 1;
	}
	return ht;
}

static int
part_id_place(const SiftPartitionEntry *entries, const uint32 *ht, uint32 mask, uint64 part_id)
{
	for (uint32 h = part_id_home(part_id, mask); ht[h] != 0; h = (h + 1) & mask)
		if (entries[ht[h] - 1].part_id == part_id)
			return ht[h] - 1;
	return -1;
}

static bool
partlist_unchanged(const SiftPlanPartList *old_list, const SiftPartitionEntry *new_e)
{
	return old_list->manifest_gen == new_e->manifest_gen;
}

static void
take_partlist(const SiftPlanSnapshot *src, const SiftPartitionEntry *new_e,
			  int k, SiftPlanPartList *out, bool *reused, bool copy)
{
	reused[k] = true;
	*out = src->partlists[k];
	out->manifest_gen = new_e->manifest_gen;
	if (copy && out->parts != NULL && out->nparts > 0)
	{
		Size		bytes = (Size) out->nparts * sizeof(SiftPartDesc);
		SiftPartDesc *dup = palloc(bytes);

		memcpy(dup, out->parts, bytes);
		out->parts = dup;
	}
}

/* Match existing partition lists in `src` against `mr` and reuse unchanged lists.
 * When `copy` is true (`src` is still pinned), clone the part arrays into the current context. */
static void
reuse_lists(const SiftPlanSnapshot *src, const SiftManifestRead *mr, SiftPlanPartList *out, bool *reused, bool copy)
{
	if (src->npartitions == 0)
		return;
	if (src->part_id_ht != NULL)
	{
		for (int i = 0; i < mr->n; i++)
		{
			int			k = part_id_place(src->partitions, src->part_id_ht, src->part_id_mask, mr->entries[i].part_id);

			if (k >= 0 && partlist_unchanged(&src->partlists[k], &mr->entries[i]))
				take_partlist(src, &mr->entries[i], k, &out[i], reused, copy);
		}
		return;
	}
	for (int i = 0; i < mr->n; i++)
		for (int k = 0; k < src->npartitions; k++)
			if (src->partlists[k].part_id == mr->entries[i].part_id &&
				partlist_unchanged(&src->partlists[k], &mr->entries[i]))
			{
				take_partlist(src, &mr->entries[i], k, &out[i], reused, copy);
				break;
			}
}

static SiftManifestRead
read_disk_directory(Relation rel, SiftShmIndexMeta *meta, SiftManifestScopeRef **scopes, int *nscopes)
{
	SiftColMetaPageData page;
	SiftManifestRead mr;

	sift_stat_add(SIFT_STAT_LEAF_DIR_READ, 1);
	mr = sift_manifest_read_directory(rel, &page, scopes, nscopes);
	*meta = sift_col_meta_shm(rel, &page);
	return mr;
}

static bool
abs_u64_within(uint64 a, uint64 b, uint64 tol)
{
	return (a >= b ? a - b : b - a) <= tol;
}

static bool
part_still_at(const SiftPlanPartList *lists, int npartitions, const SiftPlanCardPart *p)
{
	for (int i = 0; i < npartitions; i++)
		for (int j = 0; j < lists[i].nparts; j++)
			if (lists[i].parts[j].part_gen == p->part_gen && lists[i].parts[j].header_blk == p->header_blk)
				return true;
	return false;
}

static bool
keep_card_view(const SiftPlanSnapshot *s, const SiftShmIndexMeta *meta, const SiftManifestRead *mr, const SiftPlanPartList *lists, const bool *reused, uint64 *card_version_out)
{
	bool		all_reused = mr->n == s->npartitions;
	uint64		new_live = meta->total_rows - Min(meta->total_dead, meta->total_rows);
	uint32		new_nparts = 0;

	*card_version_out = s->card_version;
	if (!s->card_built)
		return false;
	for (int k = 0; k < s->npartitions && all_reused; k++)
		all_reused &= reused[k];
	if (s->card_view == NULL)
		return new_live == 0;
	if (new_live == 0 || meta->manifest_version < s->card_version)
		return false;
	for (int i = 0; i < mr->n; i++)
		new_nparts += lists[i].nparts;
	if ((s->card_nparts == 0) != (new_nparts == 0))
		return false;
	/* A scope rebuild/refresh changes scope_dir_gen without touching base-table parts or row counts. */
	if (all_reused && meta->total_rows == s->total_rows && meta->total_dead == s->total_dead &&
		meta->total_bytes == s->total_bytes)
	{
		if (meta->manifest_version >= s->manifest_version)
			*card_version_out += meta->manifest_version - s->manifest_version;
		return true;
	}
	if (meta->manifest_version - s->card_version > SIFT_CARD_VERSION_TOL)
		return false;
	if (!abs_u64_within(new_live, s->card_live_rows, Max(64, s->card_live_rows / 8)))
		return false;
	if (!abs_u64_within(new_nparts, s->card_nparts, Max(4, s->card_nparts / 4)))
		return false;
	for (int k = 0; !all_reused && k < s->card_nsampled; k++)
		if (!part_still_at(lists, mr->n, &s->card_sampled[k]))
			return false;
	return true;
}

/* The scope maps of s that the scopes still name, in their order: NULL when s kept none or no scope is left */
static SiftPlanScopeMap *
next_scope_maps(const SiftPlanSnapshot *s, const SiftManifestScopeRef *scopes, int nscopes)
{
	SiftPlanScopeMap *next;

	if (s->scope_maps == NULL || nscopes <= 0)
		return NULL;
	next = palloc0(nscopes * sizeof(SiftPlanScopeMap));
	for (int i = 0, k = 0; i < nscopes && k < s->nscope_maps; i++)
	{
		while (k < s->nscope_maps && (!s->scope_maps[k].loaded || s->scope_maps[k].scope_ord < scopes[i].scope_ord))
			k++;
		if (k < s->nscope_maps && s->scope_maps[k].scope_ord == scopes[i].scope_ord && s->scope_maps[k].meta_gen == scopes[i].meta_gen)
			next[i] = s->scope_maps[k++];
	}
	return next;
}

static void
fingerprint(SiftPlanSnapshot *plan)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, fingerprint_visits, count));
	uint64		v = 0;
	uint64		h = sift_fmix64((uint64) plan->npartitions);

	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPlanPartList *l = &plan->partlists[i];

		h = sift_fmix64(h ^ plan->partitions[i].part_id);
		h = sift_fmix64(h ^ (uint64) l->nparts);
		for (int p = 0; p < l->nparts; p++)
		{
			const SiftPartDesc *d = &l->parts[p];

			SIFT_STEP(UNIQUE_WARM_FP_PART);
			h = sift_fmix64(h ^ d->part_gen);
			h = sift_fmix64(h ^ d->header_blk);
			h = sift_fmix64(h ^ U64FromFullTransactionId(d->min_xid));
			v = sift_fmix64(v ^ d->dv_blk);
			v = sift_fmix64(v ^ d->dv_gen);
			v = sift_fmix64(v ^ (((uint64) d->flags << 8) | d->ext_flags));
		}
	}
	plan->parts_fp = h;
	plan->visibility_fp = v;
	plan->fingerprinted = true;
}

static bool
admit_directory(const SiftManifestRead *mr, int nscopes)
{
	sift_phase_visit(sift_resource_id(core_cache_snapshot, admit_directory_visits, count));
	uint64		bytes = sizeof(SiftPlanSnapshot) + (uint64) nscopes * sizeof(SiftManifestScopeRef) +
		(uint64) mr->n * (sizeof(SiftPlanPartList) + sizeof(SiftPartitionEntry));

	if (mr->n > PART_ID_HT_MIN_PARTITIONS)
		bytes += pg_nextpower2_32(Max(2 * (uint32) mr->n, 32)) * sizeof(uint32);
	for (int i = 0; i < mr->n; i++)
		bytes += (uint64) mr->entries[i].nparts * sizeof(SiftPartDesc);
	return bytes <= sift_cache_limit_bytes() && sift_cache_room(bytes);
}

static bool
load(SiftPlanSnapshot *s, const SiftPlanSnapshot *prev, Relation rel, const SiftShmIndexMeta *registry)
{
	const SiftPlanSnapshot *src = prev != NULL ? prev : s;
	sift_phase_visit(sift_resource_id(core_cache_snapshot, load_visits, count));
	SiftShmIndexMeta at = *registry;
	const SiftShmIndexMeta *meta = &at;
	SiftManifestScopeRef *scopes = NULL;
	int			nscopes = 0;
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift plan snapshot read");
	MemoryContext caller = MemoryContextSwitchTo(scratch);
	SiftStructRead struct_read;
	bool volatile struct_active = false;
	SiftManifestRead mr = {0};
	bool		admitted;

	PG_TRY();
	{
		sift_struct_read_begin(rel, &struct_read);
		struct_active = true;
		mr = read_disk_directory(rel, &at, &scopes, &nscopes);

		{
			bool	   *reused = palloc0(Max(src->npartitions, 1));
			SiftPlanPartList *lists;
			SiftPartitionEntry *entries = NULL;
			SiftManifestScopeRef *kept = NULL;
			SiftPlanScopeMap *scope_maps;
			uint32	   *part_id_ht = NULL;
			uint32		part_id_mask = 0;
			bool		keep_card;

			admitted = admit_directory(&mr, nscopes);
			MemoryContextSwitchTo(s->cx);
			lists = palloc0(Max(mr.n, 1) * sizeof(SiftPlanPartList));
			reuse_lists(src, &mr, lists, reused, prev != NULL);
			for (int i = 0; i < mr.n; i++)
			{
				if (lists[i].parts != NULL)
					continue;
				lists[i].part_id = mr.entries[i].part_id;
				lists[i].manifest_gen = mr.entries[i].manifest_gen;
				if (mr.entries[i].nparts == 0)
					continue;
				lists[i].parts = sift_manifest_read_parts(rel, &mr.entries[i], &lists[i].nparts);
				PLAN_STAT(partlists_read, 1);
			}
			sift_struct_read_end(&struct_read);
			struct_active = false;
			scope_maps = next_scope_maps(s, scopes, nscopes);
			entries = palloc(Max(mr.n, 1) * sizeof(SiftPartitionEntry));
			kept = palloc(Max(nscopes, 1) * sizeof(SiftManifestScopeRef));
			if (mr.n > 0)
				memcpy(entries, mr.entries, (Size) mr.n * sizeof(SiftPartitionEntry));
			if (nscopes > 0)
				memcpy(kept, scopes, (Size) nscopes * sizeof(SiftManifestScopeRef));
			if (mr.n > PART_ID_HT_MIN_PARTITIONS)
				part_id_ht = part_id_table(entries, mr.n, &part_id_mask);
			uint64		new_card_version = 0;

			keep_card = keep_card_view(src, meta, &mr, lists, reused, &new_card_version);
			if (prev == NULL)
			{
				for (int k = 0; k < s->npartitions; k++)
					if (!reused[k] && s->partlists[k].parts != NULL)
						pfree(s->partlists[k].parts);
				if (keep_card)
					s->card_version = new_card_version;
			}
			else if (keep_card)
			{
				/* Share prev's immutable card_cx via refcount without freeing it on either snapshot's exit. */
				SiftPlanSnapshot *p = (SiftPlanSnapshot *) prev;

				if (p->card_cx != NULL)
				{
					if (p->card_refs == NULL)
					{
						p->card_refs = MemoryContextAlloc(p->card_cx, sizeof(uint32));
						*p->card_refs = 1;
						sift_cache_adopt_in(p->card_cx, cache_cx);
					}
					(*p->card_refs)++;
				}
				s->card_view = p->card_view;
				s->card_cx = p->card_cx;
				s->card_refs = p->card_refs;
				s->card_built = p->card_built;
				s->card_schema_hash = p->card_schema_hash;
				s->card_version = new_card_version;
				s->card_live_rows = p->card_live_rows;
				s->card_nparts = p->card_nparts;
				s->card_nsampled = p->card_nsampled;
				if (p->card_nsampled > 0)
					memcpy(s->card_sampled, p->card_sampled, (Size) p->card_nsampled * sizeof(SiftPlanCardPart));
			}
			if (!keep_card)
			{
				sift_plan_card_cx_release(s->card_cx, s->card_refs);
				s->card_cx = NULL;
				s->card_refs = NULL;
				s->card_view = NULL;
				s->card_built = false;
				s->card_nsampled = 0;
			}
			if (s->partlists != NULL)
				pfree(s->partlists);
			if (s->partitions != NULL)
				pfree(s->partitions);
			if (s->scopes != NULL)
				pfree(s->scopes);
			if (s->part_id_ht != NULL)
				pfree(s->part_id_ht);

			if (s->scope_maps != NULL)
				pfree(s->scope_maps);
			s->scope_maps = scope_maps;
			s->nscope_maps = scope_maps != NULL ? nscopes : 0;
			if (s->preagg != NULL)
			{
				if (s->preagg->phys != NULL)
					pfree(s->preagg->phys);
				pfree(s->preagg);
				s->preagg = NULL;
			}
			s->part_id_ht = part_id_ht;
			s->part_id_mask = part_id_mask;
			s->partitions = entries;
			s->partlists = lists;
			s->fingerprinted = false;
			s->npartitions = mr.n;
			if (rel->rd_index && rel->rd_index->indisunique)
				fingerprint(s);
			s->tails = NULL;
			s->tail_stats_cached = false;
			s->scopes = kept;
			s->nscopes = nscopes;
			s->manifest_version = meta->manifest_version;
			s->scope_dir_gen = meta->scope_dir_gen;
			s->total_rows = meta->total_rows;
			s->total_dead = meta->total_dead;
			s->total_bytes = meta->total_bytes;
		}
	}
	PG_FINALLY();
	{
		if (struct_active)
			sift_struct_read_end(&struct_read);
		MemoryContextSwitchTo(caller);
		MemoryContextDelete(scratch);
	}
	PG_END_TRY();

	s->size = MemoryContextMemAllocated(s->cx, true);
	return admitted && s->size <= sift_cache_limit_bytes();
}

static const SiftPlanSnapshot *
build(SiftPlanSnapshot *s, const SiftPlanSnapshot *prev, Relation rel, const SiftShmIndexMeta *meta, MemoryContext mcxt)
{
	PlanEntry  *e;
	bool		cold = s == NULL;

	if (cold)
	{
		MemoryContext cx = AllocSetContextCreate(mcxt, "sift cache plan snapshot", ALLOCSET_SMALL_SIZES);

		s = MemoryContextAllocZero(cx, sizeof(SiftPlanSnapshot));
		s->locator = rel->rd_locator;
		s->cx = cx;
		s->card_cb.func = snap_card_release_cb;
		s->card_cb.arg = s;
		MemoryContextRegisterResetCallback(cx, &s->card_cb);
	}
	else
	{
		unlink_entry(s);
		sift_cache_adopt_in(s->cx, mcxt);
		PLAN_STAT(refreshes, 1);
	}
	if (!load(s, prev, rel, meta))
	{
		s->retired = true;
		if (cold)
			PLAN_STAT(private_builds, 1);
		return s;
	}
	sift_cache_adopt_in(s->cx, cache_cx);
	e = hash_search(cache, &s->locator, HASH_ENTER, NULL);
	e->snap = s;
	s->retired = false;
	sift_lru_add(&eviction, &s->queue, true);
	dlist_push_tail(&lru, &s->node);
	if (cold)
		PLAN_STAT(builds, 1);
	s->pins++;
	if (!sift_cache_commit())
	{
		s->pins--;
		unlink_entry(s);
		sift_cache_adopt_in(s->cx, mcxt);
		return s;
	}
	s->pins--;
	return pin(s, mcxt);
}

typedef struct PlanMetaMemo
{
	RelFileLocator locator;
	uint64		inval;
	CommandId	cid;
	SiftShmIndexMeta meta;
} PlanMetaMemo;

/* Read Block 0 metadata directly through PostgreSQL shared_buffers. */
SiftShmIndexMeta
sift_f2_manifest_meta(Relation rel)
{
	SiftColMetaPageData m = sift_col_meta_read(rel);

	return sift_col_meta_shm(rel, &m);
}

static HTAB *
plan_meta_table(MemoryContext cx, uint64 plan)
{
	static HTAB *metas;
	static uint64 epoch;

	return sift_col_plan_memo_htab(&metas, &epoch, cx, plan, "sift planning manifest meta",
								   sizeof(RelFileLocator), sizeof(PlanMetaMemo));
}

/*
 * Planning-only memoized Block 0 metadata for costing checks that never dereference
 * block pointers from the manifest.  Concurrent manifest publications do not send
 * sinval messages, so snapshot/structural readers must use sift_f2_manifest_meta().
 */
SiftShmIndexMeta
sift_f2_manifest_meta_plan(Relation rel)
{
	uint64		plan;
	MemoryContext cx = sift_col_plan_memo(&plan);
	HTAB	   *metas;
	PlanMetaMemo *entry;
	uint64		inval;
	CommandId	cid;
	SiftShmIndexMeta shm;

	if (cx == NULL)
		return sift_f2_manifest_meta(rel);
	metas = plan_meta_table(cx, plan);
	inval = SharedInvalidMessageCounter;
	cid = GetCurrentCommandId(false);
	entry = hash_search(metas, &rel->rd_locator, HASH_FIND, NULL);
	if (entry != NULL && entry->inval == inval && entry->cid == cid)
		return entry->meta;
	shm = sift_f2_manifest_meta(rel);
	entry = hash_search(metas, &rel->rd_locator, HASH_ENTER, NULL);
	*entry = (PlanMetaMemo) {.locator = rel->rd_locator,.inval = inval,.cid = cid,.meta = shm};
	return shm;
}

SiftManifestRead
sift_plan_cache_directory(Relation rel)
{
	SiftShmIndexMeta meta = sift_f2_manifest_meta(rel);
	const SiftPlanSnapshot *s = cached(&rel->rd_locator);

	if (s != NULL && s->manifest_version == meta.manifest_version)
	{
		Size		bytes = (Size) s->npartitions * sizeof(SiftPartitionEntry);
		SiftPartitionEntry *copy = palloc(Max(bytes, 1));

		if (bytes > 0)
			memcpy(copy, s->partitions, bytes);
		return (SiftManifestRead) {.entries = copy,.n = s->npartitions,.version = s->manifest_version};
	}
	return read_disk_directory(rel, &meta, NULL, NULL);
}

uint64
sift_plan_cache_l0_count(Relation rel, uint32 *npartitions)
{
	SiftShmIndexMeta meta = sift_f2_manifest_meta(rel);

	if (meta.l0_count_plus_one == 0)
	{
		SiftManifestRead mr = sift_plan_cache_directory(rel);

		meta.l0_count_plus_one = 1;
		for (int i = 0; i < mr.n; i++)
			meta.l0_count_plus_one += mr.entries[i].l0_count;
		pfree(mr.entries);
		meta.npartitions = mr.n;
	}
	*npartitions = meta.npartitions;
	return meta.l0_count_plus_one - 1;
}

bool
sift_plan_cache_open_cached(Relation rel)
{
	const SiftShmIndexMeta meta = sift_f2_manifest_meta_plan(rel);

	return snapshot_matches(cached(&rel->rd_locator), &meta);
}

bool
sift_plan_cache_matches(Relation rel, const SiftShmIndexMeta *meta)
{
	return snapshot_matches(cached(&rel->rd_locator), meta);
}

bool
sift_plan_cache_peek_route(Relation rel, const uint8 *key, SiftManifestRoute *route)
{
	const SiftPlanSnapshot *s = cached(&rel->rd_locator);

	if (s == NULL || s->npartitions <= 0 || (key == NULL && s->npartitions > 1))
		return false;
	route->entry = s->partitions[key == NULL ? 0 : sift_mf_leaf_search(s->partitions, s->npartitions, key)];
	route->version = s->manifest_version;
	return true;
}

bool
sift_plan_cache_nparts(Relation rel, uint64 version, SiftPlanPartStats *out)
{
	const SiftPlanSnapshot *s = cached(&rel->rd_locator);
	SiftPlanPartStats stats = {0};

	if (s == NULL || s->manifest_version != version)
		return false;
	for (int i = 0; i < s->npartitions; i++)
	{
		const SiftPartitionEntry *e = &s->partitions[i];
		uint64		uncomp = (uint64) e->l0_count + (sift_partentry_has_l1_count(e) ? (uint64) sift_partentry_l1_count(e) : 0);

		stats.nparts += e->nparts;
		stats.uncompacted += Min(uncomp, (uint64) e->nparts);
		if (sift_partentry_is_tail_backed(e) ? sift_partentry_disk_tail_blk(e) != InvalidBlockNumber : e->l0_slab_blk != InvalidBlockNumber)
			stats.tails++;
	}
	*out = stats;
	return true;
}

const SiftPlanSnapshot *
sift_plan_cache_get_meta(Relation rel, const SiftShmIndexMeta *meta, MemoryContext mcxt)
{
	SiftPlanSnapshot *s;

	if (cache == NULL)
		cache_init();
	s = cached(&rel->rd_locator);
	if (sift_cache_counted(&plan_counts, snapshot_matches(s, meta)))
	{
		sift_cache_stats_note(SIFT_CACHE_CLS_PLAN, true);
		PLAN_STAT(hits, 1);
		return pin(s, mcxt);
	}
	sift_cache_stats_note(SIFT_CACHE_CLS_PLAN, false);
	const SiftPlanSnapshot *prev = NULL;

	if (s != NULL && s->pins != 0)
	{
		prev = s;
		retire(s);
		s = NULL;
	}
	return build(s, prev, rel, meta, mcxt);
}

const SiftPlanSnapshot *
sift_plan_cache_get(Relation rel, MemoryContext mcxt)
{
	SiftShmIndexMeta meta = sift_f2_manifest_meta(rel);

	return sift_plan_cache_get_meta(rel, &meta, mcxt);
}

typedef struct PlanSnapMemo
{
	RelFileLocator locator;
	uint64		inval;
	CommandId	cid;
	const SiftPlanSnapshot *snap;
} PlanSnapMemo;

static HTAB *
plan_snap_table(MemoryContext cx, uint64 plan)
{
	static HTAB *snaps;
	static uint64 epoch;

	return sift_col_plan_memo_htab(&snaps, &epoch, cx, plan, "sift planning snapshots",
								   sizeof(RelFileLocator), sizeof(PlanSnapMemo));
}

/*
 * Planning-only memoized snapshot pinned in sift_col_plan_memo() so repeated
 * cost probes reuse one cache lookup and pin per index per planning cycle.
 */
const SiftPlanSnapshot *
sift_plan_cache_get_plan(Relation rel)
{
	uint64		plan;
	MemoryContext cx = sift_col_plan_memo(&plan);
	HTAB	   *snaps;
	PlanSnapMemo *entry;
	uint64		inval;
	CommandId	cid;
	const SiftPlanSnapshot *snap;

	if (cx == NULL)
		return sift_plan_cache_get(rel, CurrentMemoryContext);
	snaps = plan_snap_table(cx, plan);
	inval = SharedInvalidMessageCounter;
	cid = GetCurrentCommandId(false);
	entry = hash_search(snaps, &rel->rd_locator, HASH_FIND, NULL);
	if (entry != NULL && entry->inval == inval && entry->cid == cid && !entry->snap->retired)
		return entry->snap;
	snap = sift_plan_cache_get(rel, cx);
	entry = hash_search(snaps, &rel->rd_locator, HASH_ENTER, NULL);
	*entry = (PlanSnapMemo) {.locator = rel->rd_locator,.inval = inval,.cid = cid,.snap = snap};
	return snap;
}

void
sift_plan_snapshot_account(SiftPlanSnapshot *s)
{
	s->size = MemoryContextMemAllocated(s->cx, true);
	sift_cache_resync_context(s->cx);
	if (!s->retired && !sift_cache_commit())
	{
		bool keep = s->pins > 0;

		retire(s);
		if (keep)
			sift_cache_retire_context(s->cx);
	}
}
