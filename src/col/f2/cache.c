/*
 * col/f2/cache.c - the per-backend snapshot of the partition directory and the part lists of an index of format major 2 (f2_cache.h).
 */
#include "postgres.h"

#include "access/xlog.h"
#include "lib/ilist.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "agg/stats.h"
#include "col/f2/meta.h"
#include "col/f2/cache.h"
#include "col/f2/cube/map_meas.h"
#include "col/f2/scope/scope.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/cachebudget.h"
#include "core/shm/manifest.h"

#define SIFT_CARD_VERSION_TOL	16

typedef struct SiftPlanScopeMap
{
	uint16		scope_ord;
	bool		loaded;
	uint64		meta_gen;
	uint32		schema_hash;
	SiftScopeMapMeasures maps;
	int			ndims;
	SiftScopeLayoutDim dims[SIFT_SCOPE_LAYOUT_DIMS];
	int			nrollups;
	SiftScopeLayoutRollup rollups[SIFT_SCOPE_LAYOUT_ROLLUPS];
} SiftPlanScopeMap;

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
static dlist_head lru = DLIST_STATIC_INIT(lru);

/* The snapshot is no more found: it goes now, or with the last pin of a statement that still reads it */
static void
retire(SiftPlanSnapshot *s)
{
	dlist_delete(&s->node);
	hash_search(cache, &s->locator, HASH_REMOVE, NULL);
	s->retired = true;
	if (s->pins == 0)
		sift_cache_delete_context(s->cx);
}

static SiftPlanSnapshot *
cached(const RelFileLocator *locator)
{
	PlanEntry  *e = cache != NULL ? hash_search(cache, locator, HASH_FIND, NULL) : NULL;

	return e != NULL ? e->snap : NULL;
}

static SiftPlanSnapshot *
victim(bool force)
{
	Size		keep_cap = sift_cache_limit_bytes() / 4;
	dlist_iter	it;

	dlist_foreach(it, &lru)
	{
		SiftPlanSnapshot *s = dlist_container(SiftPlanSnapshot, node, it.cur);

		if (s->pins != 0)
			continue;
		/* Keep the single hot snapshot of the active xact so over-budget pinned granules/maps do not thrash manifest loads per row */
		if (!force
#ifdef SIFT_TESTING
			&& !sift_cache_stress
#endif
			&& !dlist_has_next(&lru, &s->node) &&
			sift_cache_used_in_xact(s->used) && s->size <= keep_cap)
			continue;
		return s;
	}
	return NULL;
}

static uint64 plan_oldest(void) { SiftPlanSnapshot *s = victim(false); return s ? s->used : UINT64_MAX; }
static bool plan_evict_one(void) { SiftPlanSnapshot *s = victim(false); if (s == NULL) return false; retire(s); return true; }
void sift_plan_cache_evict_all(void) { for (SiftPlanSnapshot *s; (s = victim(true)) != NULL;) retire(s); }
/* The snapshot of a relation file whose generations start again */
void sift_plan_cache_forget(const RelFileLocator *locator) { SiftPlanSnapshot *s = cached(locator); if (s != NULL) retire(s); }

static const SiftCacheKind plan_kind = {"col_f2_part_cache", plan_oldest, plan_evict_one, sift_plan_cache_evict_all};

static void
cache_init(void)
{
	HASHCTL		ctl = {.keysize = sizeof(RelFileLocator),.entrysize = sizeof(PlanEntry)};

	cache_cx = sift_cache_create_context("sift cache plan snapshots");
	ctl.hcxt = cache_cx;
	cache = hash_create("sift cache plan snapshots", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	sift_cache_register(&plan_kind);
}

static void
shm_cb_unpin(void *arg)
{
	SiftPlanSnapshot *s = arg;

	if (s->shm_snap != NULL)
	{
		sift_shm_snap_unpin_cache(s->shm_snap);
		s->shm_snap = NULL;
	}
}

static void
unpin(void *arg)
{
	SiftPlanSnapshot *s = ((Unpin *) arg)->snap;

	if (--s->pins == 0)
	{
		if (s->shm_snap != NULL)
		{
			sift_shm_snap_unpin_cache(s->shm_snap);
			s->shm_snap = NULL;
		}
		if (s->retired)
			sift_cache_delete_context(s->cx);
	}
}

static const SiftPlanSnapshot *
pin(SiftPlanSnapshot *s, MemoryContext mcxt)
{
	Unpin	   *u = MemoryContextAlloc(mcxt, sizeof(Unpin));

	s->pins++;
	s->used = sift_cache_tick();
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

/*
 * Match existing partition lists in `s` against `mr` by (part_id, manifest_gen).
 * When `borrow_private` is true, non-borrowed (private heap) `parts` pointers are moved into `out` and marked reused.
 * Always marks `reused[k]` for unchanged partitions so keep_card_view() knows whether any partition changed,
 * without touching `s->partitions` (which may be unpinned when s->shm_owned_arrays is true).
 */
static void
reuse_lists(const SiftPlanSnapshot *s, const SiftManifestRead *mr, SiftPlanPartList *out, bool *reused, bool borrow_private)
{
	if (s->npartitions == 0)
		return;
	if (!s->shm_owned_arrays && s->part_id_ht != NULL)
	{
		for (int i = 0; i < mr->n; i++)
		{
			int			k = part_id_place(s->partitions, s->part_id_ht, s->part_id_mask, mr->entries[i].part_id);

			if (k >= 0 && s->partlists[k].manifest_gen == mr->entries[i].manifest_gen)
			{
				reused[k] = true;
				if (borrow_private && !s->partlists[k].shm_borrowed)
					out[i] = s->partlists[k];
			}
		}
		return;
	}
	/* Linear or small hash scan using s->partlists[k].part_id directly (always in s->cx, never unpinned) */
	if (s->npartitions <= PART_ID_HT_MIN_PARTITIONS)
	{
		for (int i = 0; i < mr->n; i++)
			for (int k = 0; k < s->npartitions; k++)
				if (s->partlists[k].part_id == mr->entries[i].part_id &&
					s->partlists[k].manifest_gen == mr->entries[i].manifest_gen)
				{
					reused[k] = true;
					if (borrow_private && !s->partlists[k].shm_borrowed)
						out[i] = s->partlists[k];
					break;
				}
		return;
	}
	{
		uint32		size = pg_nextpower2_32(Max(2 * (uint32) s->npartitions, 32));
		uint32		mask = size - 1;
		uint32	   *ht = palloc0(size * sizeof(uint32));

		for (int k = 0; k < s->npartitions; k++)
		{
			uint32		h = part_id_home(s->partlists[k].part_id, mask);

			while (ht[h] != 0)
				h = (h + 1) & mask;
			ht[h] = k + 1;
		}
		for (int i = 0; i < mr->n; i++)
			for (uint32 h = part_id_home(mr->entries[i].part_id, mask); ht[h] != 0; h = (h + 1) & mask)
			{
				int			k = (int) ht[h] - 1;

				if (s->partlists[k].part_id == mr->entries[i].part_id)
				{
					if (s->partlists[k].manifest_gen == mr->entries[i].manifest_gen)
					{
						reused[k] = true;
						if (borrow_private && !s->partlists[k].shm_borrowed)
							out[i] = s->partlists[k];
					}
					break;
				}
			}
		pfree(ht);
	}
}

/* The part list of one partition in the shared snapshot: the parts first, then the generation that says they are all there */
typedef struct ShmPartList
{
	uint64		manifest_gen;
	uint32		nparts;
	uint32		pad;
	SiftPartDesc parts[FLEXIBLE_ARRAY_MEMBER];
} ShmPartList;

/* The part list of one partition in dst, exactly sized; the page copies of the read are the caller's scratch in src and go with it */
static SiftPartDesc *
read_parts_exact(MemoryContext dst, MemoryContext src, Relation rel, const SiftPartitionEntry *entry, int *nparts)
{
	MemoryContext cur = MemoryContextSwitchTo(src);
	SiftPartDesc *read = sift_manifest_read_parts(rel, entry, nparts);
	SiftPartDesc *kept = MemoryContextAlloc(dst, Max(*nparts, 1) * sizeof(SiftPartDesc));

	MemoryContextSwitchTo(cur);
	memcpy(kept, read, *nparts * sizeof(SiftPartDesc));
	pfree(read);
	return kept;
}

typedef struct ShmDirectory
{
	SiftManifestRead mr;
	SiftManifestScopeRef *scopes;
	int			nscopes;
} ShmDirectory;

static void
shm_directory_copy(const SiftShmManifestSnap *shm, void *arg)
{
	ShmDirectory *d = arg;

	d->mr = (SiftManifestRead) {.n = shm->npartitions,.version = shm->manifest_version};
	d->mr.entries = palloc(Max(d->mr.n, 1) * sizeof(SiftPartitionEntry));
	memcpy(d->mr.entries, sift_shm_snap_part_entries(shm), d->mr.n * sizeof(SiftPartitionEntry));
	d->nscopes = shm->nscopes;
	d->scopes = palloc(Max(d->nscopes, 1) * sizeof(SiftManifestScopeRef));
	if (d->nscopes > 0)
		memcpy(d->scopes, sift_shm_snap_scopes(shm), d->nscopes * sizeof(SiftManifestScopeRef));
}

static int
part_order(const void *a, const void *b)
{
	const SiftPartitionEntry *x = a,
			   *y = b;

	return memcmp(x->key_lo, y->key_lo, SIFT_BOUND_BYTES);
}

static bool
same_part_list(const void *a, const void *b)
{
	const SiftPartitionEntry *x = a,
			   *y = b;

	return x->part_id == y->part_id && x->manifest_gen == y->manifest_gen && x->manifest_blk == y->manifest_blk;
}

/* The entries of the partitions and the scope refs of the version the registry holds a snapshot of, else those the pages hold (and the registry gets them for the next backend); *shared: the registry's snapshot of that version serves the part lists */
static SiftManifestRead
read_all_parts(Relation rel)
{
	return sift_manifest_read_range(rel, NULL, NULL);
}

static SiftManifestRead
read_directory(Relation rel, const SiftShmIndexMeta *meta, bool *shared, SiftManifestScopeRef **scopes, int *nscopes)
{
	ShmDirectory d;
	SiftManifestRead mr;

	if (sift_shm_snap_with_epoch(&rel->rd_locator, meta->manifest_version, shm_directory_copy, &d))
	{
		*shared = true;
		*scopes = d.scopes;
		*nscopes = d.nscopes;
		PLAN_STAT(shm_loads, 1);
		sift_stat_add(SIFT_STAT_LEAF_SHARED, 1);
		return d.mr;
	}
	sift_stat_add(SIFT_STAT_LEAF_DIR_READ, 1);
	mr = read_all_parts(rel);
	if (mr.version != meta->manifest_version)
	{
		*scopes = NULL;
		*nscopes = 0;
		*shared = false;
		return mr;
	}
	*scopes = sift_manifest_read_scope_dir(rel, meta->scope_dir_blk, meta->nscopes, meta->scope_dir_gen, nscopes);
	*shared = false;
	if (((meta->state_flags & SIFT_SHM_SLOT_VALID) || RecoveryInProgress()) &&
		!(meta->state_flags & SIFT_SHM_SLOT_HAS_SNAP) && mr.version == meta->manifest_version)
	{
		SiftShmSnapSpec spec = {.manifest_version = meta->manifest_version,.scope_dir_gen = meta->scope_dir_gen,.npartitions = mr.n,.nscopes = *nscopes,.part_entries = mr.entries,
		.part_entry_size = sizeof(SiftPartitionEntry),.scopes = *scopes,.scope_entry_size = sizeof(SiftManifestScopeRef),.part_order = part_order,.same_part_list = same_part_list};

		if (sift_shm_manifest_publish(meta, &spec))
		{
			*shared = true;
			PLAN_STAT(shm_publishes, 1);
		}
	}
	return mr;
}

/* The directory of the version *meta names. A commit writes the pages of its version before the registry names it, so a read of the pages may find a later version than the registry's: meta then becomes the one the pages hold, as often as writers keep moving it (a cancel ends the chase) */
static SiftManifestRead
read_directory_of(Relation rel, SiftShmIndexMeta *meta, bool *shared, SiftManifestScopeRef **scopes, int *nscopes)
{
	SiftManifestRead mr = read_directory(rel, meta, shared, scopes, nscopes);

	while (mr.version != meta->manifest_version)
	{
		SiftColMetaPageData page;

		CHECK_FOR_INTERRUPTS();
		page = sift_col_meta_read(rel);

		*meta = sift_col_meta_shm(rel, &page);
		mr = read_directory(rel, meta, shared, scopes, nscopes);
	}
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
keep_card_view(SiftPlanSnapshot *s, const SiftShmIndexMeta *meta, const SiftManifestRead *mr, const SiftPlanPartList *lists, const bool *reused)
{
	bool		all_reused = mr->n == s->npartitions;
	uint64		new_live = meta->total_rows - Min(meta->total_dead, meta->total_rows);
	uint32		new_nparts = 0;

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
			s->card_version += meta->manifest_version - s->manifest_version;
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

static void
preserve_scope_maps(SiftPlanSnapshot *s, const SiftManifestScopeRef *scopes, int nscopes)
{
	SiftPlanScopeMap *next;

	if (s->scope_maps == NULL)
		return;
	if (nscopes <= 0)
	{
		pfree(s->scope_maps);
		s->scope_maps = NULL;
		s->nscope_maps = 0;
		return;
	}
	next = palloc0(nscopes * sizeof(SiftPlanScopeMap));
	for (int i = 0; i < nscopes; i++)
		for (int k = 0; k < s->nscope_maps; k++)
			if (s->scope_maps[k].loaded && s->scope_maps[k].scope_ord == scopes[i].scope_ord &&
				s->scope_maps[k].meta_gen == scopes[i].meta_gen)
			{
				next[i] = s->scope_maps[k];
				break;
			}
	pfree(s->scope_maps);
	s->scope_maps = next;
	s->nscope_maps = nscopes;
}

/* Install one partition list into an actively pinned SHM snapshot and return the zero-copy pointer if installed */
static const ShmPartList *
shm_list_install_pinned(const SiftShmManifestSnap *shm, int i, uint64 manifest_gen, const SiftPartDesc *parts, int nparts)
{
	Size		bytes = offsetof(ShmPartList, parts) + (Size) nparts * sizeof(SiftPartDesc);
	ShmPartList *l = palloc0(bytes);

	l->manifest_gen = manifest_gen;
	l->nparts = (uint32) nparts;
	if (nparts > 0)
		memcpy(l->parts, parts, (Size) nparts * sizeof(SiftPartDesc));
	(void) sift_shm_snap_part_list_install(shm, (uint32) i, l, bytes);
	pfree(l);
	return sift_shm_snap_part_list(shm, (uint32) i);
}

/* Re-bind an idle zero-copy snapshot when re-pinned on a cache hit; returns false if SHM snap was evicted or rebuilt without all lists */
static bool
repin_shm_snapshot(SiftPlanSnapshot *s)
{
	const SiftShmManifestSnap *shm;

	if (!s->shm_owned_arrays || s->shm_snap != NULL)
		return true;
	shm = sift_shm_snap_pin_cache(&s->locator, s->manifest_version);
	if (shm == NULL)
		return false;
	if (shm == s->last_shm_snap && shm->snap_uid == s->last_shm_snap_uid && s->last_shm_snap_uid != 0)
	{
		s->shm_snap = shm;
		return true;
	}
	/* Same version was evicted and rebuilt (possibly reusing the same DSA address): verify layout & all borrowed part lists before rebinding */
	if (shm->npartitions != (uint32) s->npartitions || shm->nscopes != (uint32) s->nscopes)
	{
		sift_shm_snap_unpin_cache(shm);
		return false;
	}
	for (int i = 0; i < s->npartitions; i++)
		if (s->partlists[i].shm_borrowed && s->partlists[i].nparts > 0)
		{
			const ShmPartList *l = sift_shm_snap_part_list(shm, (uint32) i);

			if (l == NULL || l->manifest_gen != s->partlists[i].manifest_gen ||
				l->nparts != (uint32) s->partlists[i].nparts)
			{
				sift_shm_snap_unpin_cache(shm);
				return false;
			}
		}
	s->partitions = (SiftPartitionEntry *) sift_shm_snap_part_entries(shm);
	s->scopes = (SiftManifestScopeRef *) sift_shm_snap_scopes(shm);
	for (int i = 0; i < s->npartitions; i++)
		if (s->partlists[i].shm_borrowed && s->partlists[i].nparts > 0)
			s->partlists[i].parts = (SiftPartDesc *) ((const ShmPartList *) sift_shm_snap_part_list(shm, (uint32) i))->parts;
	s->shm_snap = shm;
	s->last_shm_snap = shm;
	s->last_shm_snap_uid = shm->snap_uid;
	return true;
}

/* Reads the directory and the part lists that moved since s was loaded into s->cx; reads zero-copy from SiftShmManifestSnap when available */
static void
load(SiftPlanSnapshot *s, Relation rel, const SiftShmIndexMeta *registry)
{
	SiftShmIndexMeta at = *registry;
	const SiftShmIndexMeta *meta = &at;
	const SiftShmManifestSnap *volatile new_shm = NULL;
	const SiftShmManifestSnap *old_shm = s->shm_snap;
	SiftManifestScopeRef *scopes = NULL;
	int			nscopes = 0;
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift plan snapshot read");
	MemoryContext caller = MemoryContextSwitchTo(scratch);
	SiftManifestRead mr = {0};

	PG_TRY();
	{
		for (;;)
		{
			new_shm = sift_shm_snap_pin_cache(&rel->rd_locator, at.manifest_version);
			if (new_shm != NULL)
			{
				mr.entries = (SiftPartitionEntry *) sift_shm_snap_part_entries(new_shm);
				mr.n = (int) new_shm->npartitions;
				mr.version = new_shm->manifest_version;
				scopes = (SiftManifestScopeRef *) sift_shm_snap_scopes(new_shm);
				nscopes = (int) new_shm->nscopes;
				PLAN_STAT(shm_loads, 1);
				sift_stat_add(SIFT_STAT_LEAF_SHARED, 1);
				break;
			}
			sift_stat_add(SIFT_STAT_LEAF_DIR_READ, 1);
			mr = read_all_parts(rel);
			scopes = sift_manifest_read_scope_dir(rel, at.scope_dir_blk, at.nscopes, at.scope_dir_gen, &nscopes);
			if (mr.version == at.manifest_version)
			{
				if (((at.state_flags & SIFT_SHM_SLOT_VALID) || RecoveryInProgress()) &&
					!(at.state_flags & SIFT_SHM_SLOT_HAS_SNAP))
				{
					SiftShmSnapSpec spec = {
						.manifest_version = at.manifest_version,
						.scope_dir_gen = at.scope_dir_gen,
						.npartitions = (uint32) mr.n,
						.nscopes = (uint32) nscopes,
						.part_entries = mr.entries,
						.part_entry_size = sizeof(SiftPartitionEntry),
						.scopes = scopes,
						.scope_entry_size = sizeof(SiftManifestScopeRef),
						.part_order = part_order,
						.same_part_list = same_part_list
					};

					if (sift_shm_manifest_publish(&at, &spec))
						PLAN_STAT(shm_publishes, 1);
				}
				/* Try zero-copy borrow of the snapshot we (or a racing backend) just published */
				new_shm = sift_shm_snap_pin_cache(&rel->rd_locator, at.manifest_version);
				if (new_shm != NULL)
				{
					mr.entries = (SiftPartitionEntry *) sift_shm_snap_part_entries(new_shm);
					mr.n = (int) new_shm->npartitions;
					scopes = (SiftManifestScopeRef *) sift_shm_snap_scopes(new_shm);
					nscopes = (int) new_shm->nscopes;
				}
				break;
			}
			CHECK_FOR_INTERRUPTS();
			{
				SiftColMetaPageData page = sift_col_meta_read(rel);

				at = sift_col_meta_shm(rel, &page);
			}
		}

		{
			/* MEM[MEM-IDLE-07]: cachebudget plan snapshot ctx (L1 handle table; partition/part arrays zero-copy in SHM when available) */
			MemoryContext prev = MemoryContextSwitchTo(s->cx);
			SiftPlanPartList *lists = palloc0(Max(mr.n, 1) * sizeof(SiftPlanPartList));
			bool	   *reused = palloc0(Max(s->npartitions, 1));
			SiftPartitionEntry *entries = NULL;
			SiftManifestScopeRef *kept = NULL;
			bool		keep_card;

			reuse_lists(s, &mr, lists, reused, new_shm == NULL);
			for (int i = 0; i < mr.n; i++)
			{
				if (lists[i].parts != NULL)
					continue;
				lists[i].part_id = mr.entries[i].part_id;
				lists[i].manifest_gen = mr.entries[i].manifest_gen;
				if (mr.entries[i].nparts == 0)
				{
					lists[i].nparts = 0;
					lists[i].parts = NULL;
					lists[i].shm_borrowed = new_shm != NULL;
					continue;
				}
				if (new_shm != NULL)
				{
					const ShmPartList *l;

					l = sift_shm_snap_part_list(new_shm, (uint32) i);
					if (l != NULL && l->manifest_gen == mr.entries[i].manifest_gen)
					{
						lists[i].nparts = (int) l->nparts;
						lists[i].parts = (SiftPartDesc *) l->parts;
						lists[i].shm_borrowed = true;
						continue;
					}
					{
						MemoryContext cur = MemoryContextSwitchTo(prev);
						SiftPartDesc *tmp = sift_manifest_read_parts(rel, &mr.entries[i], &lists[i].nparts);

						PLAN_STAT(partlists_read, 1);
						if (lists[i].nparts > 0)
							l = shm_list_install_pinned(new_shm, i, lists[i].manifest_gen, tmp, lists[i].nparts);
						else
							l = NULL;
						MemoryContextSwitchTo(cur);
						if (l != NULL && l->manifest_gen == mr.entries[i].manifest_gen)
						{
							lists[i].parts = (SiftPartDesc *) l->parts;
							lists[i].shm_borrowed = true;
						}
						else if (lists[i].nparts > 0)
						{
							lists[i].parts = MemoryContextAlloc(s->cx, (Size) lists[i].nparts * sizeof(SiftPartDesc));
							memcpy(lists[i].parts, tmp, (Size) lists[i].nparts * sizeof(SiftPartDesc));
							lists[i].shm_borrowed = false;
						}
						else
						{
							lists[i].parts = NULL;
							lists[i].shm_borrowed = true;
						}
						pfree(tmp);
					}
				}
				else
				{
					lists[i].parts = read_parts_exact(s->cx, prev, rel, &mr.entries[i], &lists[i].nparts);
					lists[i].shm_borrowed = false;
					PLAN_STAT(partlists_read, 1);
				}
			}

			if (new_shm != NULL)
			{
				entries = mr.entries;
				kept = scopes;
			}
			else
			{
				entries = palloc(Max(mr.n, 1) * sizeof(SiftPartitionEntry));
				kept = palloc(Max(nscopes, 1) * sizeof(SiftManifestScopeRef));
				if (mr.n > 0)
					memcpy(entries, mr.entries, (Size) mr.n * sizeof(SiftPartitionEntry));
				if (nscopes > 0)
					memcpy(kept, scopes, (Size) nscopes * sizeof(SiftManifestScopeRef));
			}

			keep_card = keep_card_view(s, meta, &mr, lists, reused);
			for (int k = 0; k < s->npartitions; k++)
				if (!s->partlists[k].shm_borrowed && (!reused[k] || new_shm != NULL) && s->partlists[k].parts != NULL)
					pfree(s->partlists[k].parts);
			pfree(reused);
			if (!keep_card)
			{
				if (s->card_cx != NULL)
					MemoryContextDelete(s->card_cx);
				s->card_cx = NULL;
				s->card_view = NULL;
				s->card_built = false;
				s->card_nsampled = 0;
			}
			preserve_scope_maps(s, scopes, nscopes);
			if (s->partlists != NULL)
				pfree(s->partlists);
			if (!s->shm_owned_arrays)
			{
				if (s->partitions != NULL)
					pfree(s->partitions);
				if (s->scopes != NULL)
					pfree(s->scopes);
			}
			if (s->part_id_ht != NULL)
				pfree(s->part_id_ht);
			s->part_id_ht = mr.n > PART_ID_HT_MIN_PARTITIONS ? part_id_table(entries, mr.n, &s->part_id_mask) : NULL;
			s->partitions = entries;
			s->partlists = lists;
			s->npartitions = mr.n;
			s->scopes = kept;
			s->nscopes = nscopes;
			s->shm_owned_arrays = (new_shm != NULL);
			s->shm_snap = new_shm;
			s->last_shm_snap = new_shm;
			s->last_shm_snap_uid = new_shm != NULL ? new_shm->snap_uid : 0;
			new_shm = NULL;		/* ownership transferred to s->shm_snap */
			s->manifest_version = meta->manifest_version;
			s->scope_dir_gen = meta->scope_dir_gen;
			s->total_rows = meta->total_rows;
			s->total_dead = meta->total_dead;
			s->total_bytes = meta->total_bytes;
			MemoryContextSwitchTo(caller);
		}
	}
	PG_CATCH();
	{
		if (new_shm != NULL)
			sift_shm_snap_unpin_cache(new_shm);
		MemoryContextSwitchTo(caller);
		MemoryContextDelete(scratch);
		PG_RE_THROW();
	}
	PG_END_TRY();

	if (old_shm != NULL)
		sift_shm_snap_unpin_cache(old_shm);
	MemoryContextDelete(scratch);
	s->size = MemoryContextMemAllocated(s->cx, true);
	sift_cache_resync_context(s->cx);
}

static const SiftPlanSnapshot *
build(Relation rel, const SiftShmIndexMeta *meta, MemoryContext mcxt)
{
	MemoryContext cx = AllocSetContextCreateInternal(mcxt, "sift cache plan snapshot", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, SIFT_MEM_MAX_BLOCK);
	SiftPlanSnapshot *s = MemoryContextAllocZero(cx, sizeof(SiftPlanSnapshot));
	PlanEntry  *e;

	s->locator = rel->rd_locator;
	s->cx = cx;
	s->shm_cb = (MemoryContextCallback) {shm_cb_unpin, s, NULL};
	MemoryContextRegisterResetCallback(s->cx, &s->shm_cb);
	load(s, rel, meta);
	if (s->size > sift_cache_limit_bytes())
	{
		PLAN_STAT(private_builds, 1);
		return s;
	}
	sift_cache_adopt_in(s->cx, cache_cx);
	e = hash_search(cache, &s->locator, HASH_ENTER, NULL);
	e->snap = s;
	dlist_push_tail(&lru, &s->node);
	PLAN_STAT(builds, 1);
	pin(s, mcxt);
	(void) sift_cache_commit();
	return s;
}

/* The version of the manifest as the registry in shared memory has it, without a read of Block 0; from Block 0 when it does not know the index yet, which then tells it */
SiftShmIndexMeta
sift_f2_manifest_meta(Relation rel)
{
	SiftShmIndexMeta meta;

	if (sift_shm_manifest_peek(&rel->rd_locator, &meta))
		return meta;
	{
		SiftColMetaPageData m = sift_col_meta_read(rel);

		meta = sift_col_meta_shm(rel, &m);
	}
	if (!RecoveryInProgress() && sift_shm_manifest_publish(&meta, NULL))
	{
		SiftShmIndexMeta peeked;

		if (sift_shm_manifest_peek(&rel->rd_locator, &peeked))
			meta = peeked;
	}
	return meta;
}

SiftManifestRead
sift_plan_cache_directory(Relation rel)
{
	SiftShmIndexMeta meta = sift_f2_manifest_meta(rel);
	const SiftPlanSnapshot *s = cached(&rel->rd_locator);
	SiftManifestScopeRef *scopes;
	int nscopes;
	bool shared;
	SiftManifestRead mr;

	if (s != NULL && s->manifest_version == meta.manifest_version && (!s->shm_owned_arrays || s->shm_snap != NULL))
	{
		Size		bytes = (Size) s->npartitions * sizeof(SiftPartitionEntry);
		SiftPartitionEntry *copy = palloc(Max(bytes, 1));

		if (bytes > 0)
			memcpy(copy, s->partitions, bytes);
		return (SiftManifestRead) {.entries = copy,.n = s->npartitions,.version = s->manifest_version};
	}
	mr = read_directory_of(rel, &meta, &shared, &scopes, &nscopes);
	if (scopes != NULL)
		pfree(scopes);
	return mr;
}

const SiftPlanSnapshot *
sift_plan_cache_get(Relation rel, MemoryContext mcxt)
{
	SiftShmIndexMeta meta = sift_f2_manifest_meta(rel);
	SiftPlanSnapshot *s;

	if (cache == NULL)
		cache_init();
	s = cached(&rel->rd_locator);
	if (s != NULL && s->manifest_version == meta.manifest_version && s->scope_dir_gen == meta.scope_dir_gen &&
		repin_shm_snapshot(s))
	{
		PLAN_STAT(hits, 1);
		return pin(s, mcxt);
	}
	if (s != NULL && s->pins == 0)
	{
		load(s, rel, &meta);
		PLAN_STAT(refreshes, 1);
		return pin(s, mcxt);
	}
	if (s != NULL)
		retire(s);
	return build(rel, &meta, mcxt);
}

bool
sift_plan_card_built(const SiftPlanSnapshot *snap, uint32 schema_hash)
{
	return snap->card_built && snap->card_schema_hash == schema_hash;
}

const struct SiftCardStatsView *
sift_plan_card_get(const SiftPlanSnapshot *snap)
{
	return snap->card_view;
}

void
sift_plan_card_put(const SiftPlanSnapshot *snap, struct SiftCardStatsView *view, MemoryContext card_cx,
				   uint32 schema_hash, const SiftPlanCardPart *sampled, int nsampled)
{
	SiftPlanSnapshot *s = (SiftPlanSnapshot *) snap;

	if (s->card_cx != NULL && s->card_cx != card_cx)
		MemoryContextDelete(s->card_cx);
	s->card_view = view;
	s->card_cx = card_cx;
	s->card_built = true;
	s->card_schema_hash = schema_hash;
	s->card_version = s->manifest_version;
	s->card_live_rows = s->total_rows - Min(s->total_dead, s->total_rows);
	s->card_nparts = 0;
	for (int i = 0; i < s->npartitions; i++)
		s->card_nparts += s->partlists[i].nparts;
	s->card_nsampled = Min(nsampled, (int) lengthof(s->card_sampled));
	if (s->card_nsampled > 0)
		memcpy(s->card_sampled, sampled, s->card_nsampled * sizeof(SiftPlanCardPart));
	s->size = MemoryContextMemAllocated(s->cx, true);
	sift_cache_resync_context(s->cx);
	/* MEM[MEM-IDLE-07]: the card view joins the plan snapshot (plan->cx), so the cache budget is enforced once it is added */
	(void) sift_cache_commit();
}

bool
sift_plan_scope_map_get(const SiftPlanSnapshot *snap, int ord, uint64 meta_gen, uint32 *schema_hash, SiftScopeMapMeasures *out, SiftF2ScopeLayout *dims_out)
{
	if (snap->scope_maps == NULL)
		return false;
	for (int i = 0; i < snap->nscope_maps; i++)
	{
		const SiftPlanScopeMap *m = &snap->scope_maps[i];

		if (m->loaded && m->scope_ord == ord && m->meta_gen == meta_gen)
		{
			*schema_hash = m->schema_hash;
			*out = m->maps;
			if (dims_out != NULL)
			{
				dims_out->ndims = m->ndims;
				memcpy(dims_out->dims, m->dims, sizeof(m->dims));
				dims_out->nrollups = m->nrollups;
				memcpy(dims_out->rollups, m->rollups, sizeof(m->rollups));
			}
			return true;
		}
	}
	return false;
}

void
sift_plan_scope_map_put(const SiftPlanSnapshot *snap, int ord, uint64 meta_gen, uint32 schema_hash, const SiftScopeMapMeasures *maps, const SiftF2ScopeLayout *dims)
{
	SiftPlanSnapshot *s = (SiftPlanSnapshot *) snap;

	if (s->nscopes <= 0)
		return;
	if (s->scope_maps == NULL)
	{
		s->scope_maps = MemoryContextAllocZero(s->cx, s->nscopes * sizeof(SiftPlanScopeMap));
		s->nscope_maps = s->nscopes;
		s->size += MAXALIGN(s->nscopes * sizeof(SiftPlanScopeMap));
		sift_cache_resync_context(s->cx);
	}
	for (int i = 0; i < s->nscopes && i < s->nscope_maps; i++)
		if (s->scopes[i].scope_ord == ord)
		{
			s->scope_maps[i] = (SiftPlanScopeMap) {.scope_ord = (uint16) ord,.loaded = true,.meta_gen = meta_gen,
			.schema_hash = schema_hash,.maps = *maps};
			if (dims != NULL)
			{
				s->scope_maps[i].ndims = dims->ndims;
				memcpy(s->scope_maps[i].dims, dims->dims, sizeof(dims->dims));
				s->scope_maps[i].nrollups = dims->nrollups;
				memcpy(s->scope_maps[i].rollups, dims->rollups, sizeof(dims->rollups));
			}
			return;
		}
}

const SiftPartitionEntry *
sift_plan_entry(const SiftPlanSnapshot *snap, uint64 part_id)
{
	int			i = -1;

	if (snap->part_id_ht != NULL)
		i = part_id_place(snap->partitions, snap->part_id_ht, snap->part_id_mask, part_id);
	for (int k = 0; snap->part_id_ht == NULL && i < 0 && k < snap->npartitions; k++)
		i = snap->partitions[k].part_id == part_id ? k : i;
	if (i >= 0)
		return &snap->partitions[i];
	ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("sift: partition %llu is not in the manifest", (unsigned long long) part_id)));
}
