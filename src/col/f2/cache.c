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
#include "col/f2/preagg/v2.h"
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
	bool		has_entity_month;
	uint64		meta_gen;
	uint32		schema_hash;
	SiftScopeMapMeasures maps;
	bool		has_base_bins;
	SiftScopeBaseBins base_bins;
	int			ndims;
	SiftScopeLayoutDim dims[SIFT_SCOPE_LAYOUT_DIMS];
	int			nrollups;
	SiftScopeLayoutRollup rollups[SIFT_SCOPE_LAYOUT_ROLLUPS];
} SiftPlanScopeMap;

typedef struct SiftPlanPreagg
{
	uint64		part_gen;
	BlockNumber header_blk;
	uint32		schema_hash;
	int			ncubes;
	uint64		cov_loaded;
	int			nphys;
	int16	   *phys;
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	double		cov[SIFT_PREAGG_MAX_CUBES];
} SiftPlanPreagg;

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
unlink_entry(SiftPlanSnapshot *s)
{
	if (s->retired)
		return;
	dlist_delete(&s->node);
	hash_search(cache, &s->locator, HASH_REMOVE, NULL);
	s->retired = true;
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
victim(void)
{
	dlist_iter	it;

	dlist_foreach(it, &lru)
	{
		SiftPlanSnapshot *s = dlist_container(SiftPlanSnapshot, node, it.cur);

		if (s->pins == 0)
			return s;
	}
	return NULL;
}

static uint64
plan_oldest(void *ctx pg_attribute_unused())
{
	SiftPlanSnapshot *s = victim();

	return s ? s->used : UINT64_MAX;
}

static bool
plan_evict_one(void *ctx pg_attribute_unused())
{
	SiftPlanSnapshot *s = victim();

	if (s == NULL)
		return false;
	retire(s);
	return true;
}

void
sift_plan_cache_evict_all(void)
{
	while (plan_evict_one(NULL))
		;
}

/* The snapshot of a relation file whose generations start again */
void
sift_plan_cache_forget(const RelFileLocator *locator)
{
	SiftPlanSnapshot *s = cached(locator);

	if (s != NULL)
		retire(s);
}

static SiftCacheCounts plan_counts;

static Size plan_bytes(void *ctx pg_attribute_unused()) { return sift_cache_cx_bytes(cache_cx); }

static const SiftCacheKind plan_kind = {"col_f2_part_cache", plan_oldest, plan_evict_one, NULL, &plan_counts, plan_bytes};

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
unpin(void *arg)
{
	SiftPlanSnapshot *s = ((Unpin *) arg)->snap;

	if (--s->pins > 0)
		return;
	if (s->retired)
		sift_cache_delete_context(s->cx);
	else if (s->card_old != NULL)
	{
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

/* The lists of s that are those of the partition entries, found by part_id in a table of the old ones: a partition a split added is told from the others in one probe, however many of them there are */
static void
reuse_lists(const SiftPlanSnapshot *s, const SiftManifestRead *mr, SiftPlanPartList *out, bool *reused)
{
	uint32		mask;
	uint32	   *ht;

	if (s->npartitions == 0)
		return;
	ht = s->part_id_ht != NULL ? s->part_id_ht : part_id_table(s->partitions, s->npartitions, &mask);
	mask = s->part_id_ht != NULL ? s->part_id_mask : mask;
	for (int i = 0; i < mr->n; i++)
	{
		int			k = part_id_place(s->partitions, ht, mask, mr->entries[i].part_id);

		if (k >= 0 && s->partlists[k].manifest_gen == mr->entries[i].manifest_gen)
		{
			out[i] = s->partlists[k];
			reused[k] = true;
		}
	}
	if (ht != s->part_id_ht)
		pfree(ht);
}

/* The part list of one partition in the shared snapshot: the parts first, then the generation that says they are all there */
typedef struct ShmPartList
{
	uint64		manifest_gen;
	uint32		nparts;
	uint32		pad;
	SiftPartDesc parts[FLEXIBLE_ARRAY_MEMBER];
} ShmPartList;

typedef struct ShmListGet
{
	int			i;
	const SiftPartitionEntry *entry;
	SiftPlanPartList *out;
	bool		found;
} ShmListGet;

static void
shm_list_get_in(const SiftShmManifestSnap *shm, void *arg)
{
	ShmListGet *g = arg;
	const ShmPartList *l = sift_shm_snap_part_list(shm, g->i);

	if (l == NULL || g->entry->nparts == 0 || l->manifest_gen != g->entry->manifest_gen)
		return;
	g->out->nparts = l->nparts;
	g->out->parts = palloc(l->nparts * sizeof(SiftPartDesc));
	memcpy(g->out->parts, l->parts, l->nparts * sizeof(SiftPartDesc));
	g->found = true;
}

static bool
shm_list_get(const RelFileLocator *loc, uint64 version, int i, const SiftPartitionEntry *e, SiftPlanPartList *out)
{
	ShmListGet	g = {.i = i,.entry = e,.out = out};

	return sift_shm_snap_with_epoch(loc, version, shm_list_get_in, &g) && g.found;
}

typedef struct ShmListPut
{
	int			i;
	const void *bytes;
	Size		size;
} ShmListPut;

static void
shm_list_put_in(const SiftShmManifestSnap *shm, void *arg)
{
	ShmListPut *p = arg;

	(void) sift_shm_snap_part_list_install(shm, p->i, p->bytes, p->size);
}

static void
shm_list_put(const RelFileLocator *loc, uint64 version, int i, const SiftPlanPartList *list)
{
	Size		bytes = offsetof(ShmPartList, parts) + list->nparts * sizeof(SiftPartDesc);
	ShmPartList *l = palloc0(bytes);
	ShmListPut	p = {.i = i,.bytes = l,.size = bytes};

	l->manifest_gen = list->manifest_gen;
	l->nparts = list->nparts;
	memcpy(l->parts, list->parts, list->nparts * sizeof(SiftPartDesc));
	(void) sift_shm_snap_with_epoch(loc, version, shm_list_put_in, &p);
	pfree(l);
}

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
	mr = sift_manifest_read_range(rel, NULL, NULL);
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
	uint32		backoff_us = 100;

	for (uint32 retry = 0; mr.version != meta->manifest_version; retry++)
	{
		SiftColMetaPageData page;
		uint32		jitter = (uint32) sift_fmix64((uint64) MyProcPid ^ retry);

		CHECK_FOR_INTERRUPTS();
		pg_usleep((long) (backoff_us / 2 + jitter % (backoff_us / 2 + 1)));
		backoff_us = Min(backoff_us * 2, 10000U);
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

/* The scope maps of s that the scopes still name, in their order: NULL when s kept none or no scope is left */
static SiftPlanScopeMap *
next_scope_maps(const SiftPlanSnapshot *s, const SiftManifestScopeRef *scopes, int nscopes)
{
	SiftPlanScopeMap *next;

	if (s->scope_maps == NULL || nscopes <= 0)
		return NULL;
	next = palloc0(nscopes * sizeof(SiftPlanScopeMap));
	for (int i = 0; i < nscopes; i++)
		for (int k = 0; k < s->nscope_maps; k++)
			if (s->scope_maps[k].loaded && s->scope_maps[k].scope_ord == scopes[i].scope_ord &&
				s->scope_maps[k].meta_gen == scopes[i].meta_gen)
			{
				next[i] = s->scope_maps[k];
				break;
			}
	return next;
}

/*
 * Reads the directory and the part lists that moved since s was loaded, in scratch memory that an error or a cancel frees with the statement; only a read that completed is copied into
 * s->cx (no interrupt is taken after it), so s is left as it was when a read fails; every allocation into s->cx comes before the first pfree of what s held, so an out-of-memory
 * error leaves s whole
 */
static void
load(SiftPlanSnapshot *s, Relation rel, const SiftShmIndexMeta *registry)
{
	SiftShmIndexMeta at = *registry;
	const SiftShmIndexMeta *meta = &at;
	bool		shared;
	SiftManifestScopeRef *scopes;
	int			nscopes;
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift plan snapshot read");
	MemoryContext caller = MemoryContextSwitchTo(scratch);
	SiftManifestRead mr = read_directory_of(rel, &at, &shared, &scopes, &nscopes);
	SiftPlanPartList *read = palloc0(Max(mr.n, 1) * sizeof(SiftPlanPartList));
	bool	   *reused = palloc0(Max(s->npartitions, 1));
	bool	   *fresh = palloc0(Max(mr.n, 1));
	SiftPlanPartList *lists;
	SiftPartitionEntry *entries;
	SiftManifestScopeRef *kept;
	SiftPlanScopeMap *scope_maps;
	uint32	   *part_id_ht = NULL;
	uint32		part_id_mask = 0;
	bool		keep_card;

	reuse_lists(s, &mr, read, reused);
	for (int i = 0; i < mr.n; i++)
	{
		if (read[i].parts != NULL)
			continue;
		read[i].part_id = mr.entries[i].part_id;
		read[i].manifest_gen = mr.entries[i].manifest_gen;
		fresh[i] = true;
		if (shared && shm_list_get(&rel->rd_locator, mr.version, i, &mr.entries[i], &read[i]))
			continue;
		read[i].parts = read_parts_exact(scratch, scratch, rel, &mr.entries[i], &read[i].nparts);
		PLAN_STAT(partlists_read, 1);
		if (shared && read[i].nparts > 0)
			shm_list_put(&rel->rd_locator, mr.version, i, &read[i]);
	}
	/* MEM[MEM-IDLE-07]: cachebudget plan snapshot ctx (1 KB init + partitions + part lists + card view; evictable LRU) */
	MemoryContextSwitchTo(s->cx);
	lists = palloc(Max(mr.n, 1) * sizeof(SiftPlanPartList));
	entries = palloc(Max(mr.n, 1) * sizeof(SiftPartitionEntry));
	kept = palloc(Max(nscopes, 1) * sizeof(SiftManifestScopeRef));
	for (int i = 0; i < mr.n; i++)
	{
		lists[i] = read[i];
		if (fresh[i])
			lists[i].parts = memcpy(palloc(Max(read[i].nparts, 1) * sizeof(SiftPartDesc)), read[i].parts, read[i].nparts * sizeof(SiftPartDesc));
	}
	memcpy(entries, mr.entries, mr.n * sizeof(SiftPartitionEntry));
	if (nscopes > 0)
		memcpy(kept, scopes, nscopes * sizeof(SiftManifestScopeRef));
	if (mr.n > PART_ID_HT_MIN_PARTITIONS)
		part_id_ht = part_id_table(entries, mr.n, &part_id_mask);
	scope_maps = next_scope_maps(s, scopes, nscopes);
	keep_card = keep_card_view(s, meta, &mr, lists, reused);
	for (int k = 0; k < s->npartitions; k++)
		if (!reused[k])
			pfree(s->partlists[k].parts);
	if (!keep_card)
	{
		sift_cache_delete_context(s->card_cx);
		s->card_cx = NULL;
		s->card_view = NULL;
		s->card_built = false;
		s->card_nsampled = 0;
	}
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
	if (s->partlists != NULL)
	{
		pfree(s->partlists);
		pfree(s->partitions);
		pfree(s->scopes);
	}
	if (s->part_id_ht != NULL)
		pfree(s->part_id_ht);
	s->part_id_ht = part_id_ht;
	s->part_id_mask = part_id_mask;
	s->partitions = entries;
	s->partlists = lists;
	s->npartitions = mr.n;
	s->scopes = kept;
	s->nscopes = nscopes;
	s->manifest_version = meta->manifest_version;
	s->scope_dir_gen = meta->scope_dir_gen;
	s->total_rows = meta->total_rows;
	s->total_dead = meta->total_dead;
	s->total_bytes = meta->total_bytes;
	MemoryContextSwitchTo(caller);
	MemoryContextDelete(scratch);
	s->size = MemoryContextMemAllocated(s->cx, true);
	sift_cache_resync_context(s->cx);
}

static const SiftPlanSnapshot *
build(Relation rel, const SiftShmIndexMeta *meta, MemoryContext mcxt)
{
	SiftPlanSnapshot fresh = {.locator = rel->rd_locator};
	SiftPlanSnapshot *s;
	PlanEntry  *e;

	fresh.cx = AllocSetContextCreateInternal(mcxt, "sift cache plan snapshot", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, SIFT_MEM_MAX_BLOCK);
	load(&fresh, rel, meta);
	s = MemoryContextAlloc(fresh.cx, sizeof(fresh));
	*s = fresh;
	if (s->size > sift_cache_limit_bytes() || !sift_cache_room(s->size))
	{
		s->retired = true;
		PLAN_STAT(private_builds, 1);
		return s;
	}
	sift_cache_adopt_in(s->cx, cache_cx);
	e = hash_search(cache, &s->locator, HASH_ENTER, NULL);
	e->snap = s;
	dlist_push_tail(&lru, &s->node);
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

	if (s != NULL && s->manifest_version == meta.manifest_version)
	{
		Size bytes = s->npartitions * sizeof(SiftPartitionEntry);

		return (SiftManifestRead) {.entries = memcpy(palloc(bytes), s->partitions, bytes),.n = s->npartitions,.version = s->manifest_version};
	}
	mr = read_directory_of(rel, &meta, &shared, &scopes, &nscopes);
	if (scopes != NULL)
		pfree(scopes);
	return mr;
}

bool
sift_plan_cache_open_cached(Relation rel)
{
	const SiftShmIndexMeta meta = sift_f2_manifest_meta(rel);

	return (meta.state_flags & SIFT_SHM_SLOT_HAS_SNAP) || snapshot_matches(cached(&rel->rd_locator), &meta);
}

const SiftPlanSnapshot *
sift_plan_cache_get(Relation rel, MemoryContext mcxt)
{
	SiftShmIndexMeta meta = sift_f2_manifest_meta(rel);
	SiftPlanSnapshot *s;

	if (cache == NULL)
		cache_init();
	s = cached(&rel->rd_locator);
	if (sift_cache_counted(&plan_counts, snapshot_matches(s, &meta)))
	{
		PLAN_STAT(hits, 1);
		return pin(s, mcxt);
	}
	if (s != NULL && s->pins == 0)
	{
		load(s, rel, &meta);
		PLAN_STAT(refreshes, 1);
		s->pins++;
		if (s->size > sift_cache_limit_bytes() || !sift_cache_commit())
		{
			s->pins--;
			unlink_entry(s);
			sift_cache_adopt_in(s->cx, mcxt);
			return s;
		}
		s->pins--;
		return pin(s, mcxt);
	}
	if (s != NULL)
		retire(s);
	return build(rel, &meta, mcxt);
}

/* Another statement may still read the view: it joins card_old, which the last unpin frees */
static void
retire_card(SiftPlanSnapshot *s)
{
	if (s->card_old == NULL)
		s->card_old = s->card_cx;
	else
		sift_cache_adopt_in(s->card_cx, s->card_old);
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

	if (card_cx != NULL)
		sift_cache_adopt_in(card_cx, s->cx);
	if (s->card_cx != NULL && s->pins > 1)
		retire_card(s);
	else
		sift_cache_delete_context(s->card_cx);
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
	if (!s->retired && !sift_cache_commit())
	{
		bool		keep = s->pins > 0;

		retire(s);
		if (keep)
			sift_cache_retire_context(s->cx);
	}
}

bool
sift_plan_scope_map_get(const SiftPlanSnapshot *snap, int ord, uint64 meta_gen, uint32 *schema_hash, SiftScopeMapMeasures *out, SiftF2ScopeLayout *dims_out, bool *has_base_bins_out, SiftScopeBaseBins *base_bins_out)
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
				dims_out->has_entity_month = m->has_entity_month;
				dims_out->ndims = m->ndims;
				memcpy(dims_out->dims, m->dims, sizeof(m->dims));
				dims_out->nrollups = m->nrollups;
				memcpy(dims_out->rollups, m->rollups, sizeof(m->rollups));
			}
			if (has_base_bins_out != NULL)
				*has_base_bins_out = m->has_base_bins;
			if (base_bins_out != NULL)
				*base_bins_out = m->base_bins;
			return true;
		}
	}
	return false;
}

void
sift_plan_scope_map_put(const SiftPlanSnapshot *snap, int ord, uint64 meta_gen, uint32 schema_hash, const SiftScopeMapMeasures *maps, const SiftF2ScopeLayout *dims, bool has_base_bins, const SiftScopeBaseBins *base_bins)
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
		if (!s->retired && !sift_cache_commit())
		{
			bool		keep = s->pins > 0;

			retire(s);
			if (keep)
				sift_cache_retire_context(s->cx);
		}
	}
	for (int i = 0; i < s->nscopes && i < s->nscope_maps; i++)
		if (s->scopes[i].scope_ord == ord)
		{
			s->scope_maps[i] = (SiftPlanScopeMap) {.scope_ord = (uint16) ord,.loaded = true,.meta_gen = meta_gen,
			.schema_hash = schema_hash,.maps = *maps,.has_base_bins = has_base_bins};
			if (base_bins != NULL)
				s->scope_maps[i].base_bins = *base_bins;
			if (dims != NULL)
			{
				s->scope_maps[i].has_entity_month = dims->has_entity_month;
				s->scope_maps[i].ndims = dims->ndims;
				memcpy(s->scope_maps[i].dims, dims->dims, sizeof(dims->dims));
				s->scope_maps[i].nrollups = dims->nrollups;
				memcpy(s->scope_maps[i].rollups, dims->rollups, sizeof(dims->rollups));
			}
			return;
		}
}

bool
sift_plan_preagg_get(const SiftPlanSnapshot *snap, uint64 part_gen, BlockNumber header_blk, uint32 schema_hash,
					 int nphys, int *ncubes, const SiftPreaggCubeDesc **cubes, const int16 **phys,
					 uint64 *cov_loaded, const double **cov)
{
	const SiftPlanPreagg *pa = snap->preagg;

	if (pa == NULL || pa->part_gen != part_gen || pa->header_blk != header_blk || pa->schema_hash != schema_hash ||
		(pa->phys != NULL && pa->nphys != nphys))
		return false;
	*ncubes = pa->ncubes;
	*cubes = pa->cube;
	*phys = pa->phys;
	*cov_loaded = pa->cov_loaded;
	*cov = pa->cov;
	return true;
}

void
sift_plan_preagg_put(const SiftPlanSnapshot *snap, uint64 part_gen, BlockNumber header_blk, uint32 schema_hash,
					 int ncubes, const SiftPreaggCubeDesc *cubes, const int16 *phys, int nphys,
					 uint64 cov_loaded, const double *cov)
{
	SiftPlanSnapshot *s = (SiftPlanSnapshot *) snap;
	SiftPlanPreagg *old = s->preagg;
	SiftPlanPreagg *pa;

	pa = MemoryContextAllocZero(s->cx, sizeof(*pa));
	pa->part_gen = part_gen;
	pa->header_blk = header_blk;
	pa->schema_hash = schema_hash;
	pa->ncubes = Min(ncubes, SIFT_PREAGG_MAX_CUBES);
	pa->cov_loaded = cov_loaded;
	if (pa->ncubes > 0 && cubes != NULL)
		memcpy(pa->cube, cubes, (Size) pa->ncubes * sizeof(*cubes));
	if (cov != NULL)
		memcpy(pa->cov, cov, sizeof(pa->cov));
	if (phys != NULL && nphys > 0)
	{
		pa->nphys = nphys;
		pa->phys = MemoryContextAlloc(s->cx, (Size) nphys * sizeof(int16));
		memcpy(pa->phys, phys, (Size) nphys * sizeof(int16));
	}
	s->preagg = pa;
	if (old != NULL)
	{
		Size		old_sz = MAXALIGN(sizeof(*old)) + (old->phys != NULL ? MAXALIGN((Size) old->nphys * sizeof(int16)) : 0);

		s->size = s->size > old_sz ? s->size - old_sz : 0;
		if (old->phys != NULL)
			pfree(old->phys);
		pfree(old);
	}
	s->size += MAXALIGN(sizeof(*pa)) + (pa->phys != NULL ? MAXALIGN((Size) nphys * sizeof(int16)) : 0);
	sift_cache_resync_context(s->cx);
	if (!s->retired && !sift_cache_commit())
	{
		bool		keep = s->pins > 0;

		retire(s);
		if (keep)
			sift_cache_retire_context(s->cx);
	}
}

void
sift_plan_preagg_set_cov(const SiftPlanSnapshot *snap, uint64 part_gen, BlockNumber header_blk, uint32 schema_hash, int cube, double cov)
{
	SiftPlanPreagg *pa = snap->preagg;

	if (pa != NULL && pa->part_gen == part_gen && pa->header_blk == header_blk && pa->schema_hash == schema_hash &&
		cube >= 0 && cube < pa->ncubes)
	{
		pa->cov[cube] = cov;
		pa->cov_loaded |= UINT64_C(1) << cube;
	}
}
