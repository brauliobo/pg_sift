/*
 * test/unit/table/f2/gcache_scale.c - byte-budgeted granule & frame caches (table/f2/gcache.c):
 * caching > 64 granules and > 512 frames when sift.backend_cache_kb allows, and evicting by
 * O(1) running byte budget when sift.backend_cache_kb is tight.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "utils/hsearch.h"

/* Minimal standalone HTAB shim for gcache.c unit tests */
struct HTAB
{
	Size		keysize;
	Size		entrysize;
	long		n;
	long		cap;
	char	   *data;
	bool	   *used;
};

HTAB *
hash_create(const char *tabname, long nelem, const HASHCTL *info, int flags)
{
	HTAB	   *h = calloc(1, sizeof(HTAB));

	(void) tabname;
	(void) flags;
	h->keysize = info->keysize;
	h->entrysize = info->entrysize;
	h->cap = Max(nelem, 2048);
	h->data = calloc((size_t) h->cap, h->entrysize);
	h->used = calloc((size_t) h->cap, sizeof(bool));
	return h;
}

long
hash_get_num_entries(HTAB *hashp)
{
	return hashp != NULL ? hashp->n : 0;
}

void *
hash_search(HTAB *hashp, const void *keyPtr, HASHACTION action, bool *foundPtr)
{
	long		free_slot = -1;

	for (long i = 0; i < hashp->cap; i++)
	{
		if (hashp->used[i])
		{
			void	   *ent = hashp->data + (size_t) i * hashp->entrysize;

			if (memcmp(ent, keyPtr, hashp->keysize) == 0)
			{
				if (foundPtr != NULL)
					*foundPtr = true;
				if (action == HASH_REMOVE)
				{
					hashp->used[i] = false;
					hashp->n--;
				}
				return ent;
			}
		}
		else if (free_slot < 0)
			free_slot = i;
	}
	if (foundPtr != NULL)
		*foundPtr = false;
	if (action == HASH_ENTER)
	{
		void	   *ent;

		SIFT_CHECK(free_slot >= 0);
		hashp->used[free_slot] = true;
		hashp->n++;
		ent = hashp->data + (size_t) free_slot * hashp->entrysize;
		memset(ent, 0, hashp->entrysize);
		memcpy(ent, keyPtr, hashp->keysize);
		return ent;
	}
	return NULL;
}

#include "table/f2/gcache.c"

int			sift_backend_cache_kb = 32 * 1024;
static uint64 tick_seq = 1;
static uint32 gbuf_loads = 0;

MemoryContext
sift_cache_create_context(const char *name)
{
	(void) name;
	return CurrentMemoryContext;
}

void
sift_cache_register(const SiftCacheKind *kind)
{
	(void) kind;
}

void
sift_f2_invalidator_register(void (*fn) (uint32))
{
	(void) fn;
}

uint32
sift_f2_rel_hash(Relation rel)
{
	return (uint32) rel->rd_id;
}

bool
sift_f2_inval_hits(uint32 relhash, uint32 hashvalue)
{
	return hashvalue == 0 || relhash == hashvalue;
}

uint64
sift_cache_tick(void)
{
	return tick_seq++;
}

Size
sift_cache_limit_bytes(void)
{
	return (Size) sift_backend_cache_kb * 1024;
}

static Size scan_budget = 32 * 1024 * 1024;

Size
sift_cache_scan_bytes(void)
{
	return scan_budget;
}

bool
sift_cache_room(Size need)
{
	(void) need;
	return true;
}

bool
sift_cache_commit(void)
{
	return true;
}

void
sift_cache_adopt_in(MemoryContext cx, MemoryContext parent)
{
	(void) cx;
	(void) parent;
}

SiftF2GranuleBuf *
sift_f2_gbuf_load_lazy(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g, MemoryContext cx)
{
	SiftF2GranuleBuf *gb = palloc0(sizeof(SiftF2GranuleBuf));

	(void) rel;
	(void) store;
	(void) cx;
	gbuf_loads++;
	gb->pin = pin;
	gb->granule_id = g;
	gb->refcnt = 1;
	gb->nrows = 64;
	gb->gdesc.data_len = 1024;
	gb->on_xact_list = true;
	return gb;
}

SiftF2GranuleBuf *
sift_f2_gbuf_ref(SiftF2GranuleBuf *gb)
{
	if (gb->cache_hold && gb->refcnt == 1)
		sift_lru_hold(gb->cache_hold);
	gb->refcnt++;
	return gb;
}

void
sift_f2_gbuf_unref(SiftF2GranuleBuf *gb)
{
	if (sift_f2_gbuf_drop_ref(gb))
		pfree(gb);
}

void
sift_f2_gbuf_untrack_xact(SiftF2GranuleBuf *gb)
{
	gb->on_xact_list = false;
}

Size
sift_f2_gbuf_bytes(const SiftF2GranuleBuf *gb)
{
	(void) gb;
	return 0;
}

bool
sift_granule_frame_ref(const SiftGranuleView *view, int col, uint16 row, SiftFrameRef *out)
{
	(void) view;
	(void) col;
	out->frame = row;
	out->within = 0;
	return true;
}

void
sift_granule_frame_f8(const SiftGranuleView *view, int col, uint32 frame, double *out)
{
	(void) view;
	(void) col;
	out[0] = (double) frame;
}

int
main(void)
{
	RelationData rel = {.rd_id = 42,.rd_locator = {.spcOid = 1663,.dbOid = 5,.relNumber = 42000}};
	SiftF2Store store = {.schema_hash = 0x12345678};
	SiftF2PartPin pin = {.part_gen = 1,.desc = {.header_blk = 10}};
	int			cached = 0;

	/* 1. > 64 granules fit under 32 MB budget */
	sift_backend_cache_kb = 32 * 1024;
	for (uint32 g = 0; g < 128; g++)
	{
		SiftF2GranuleBuf *gb = sift_f2_gcache_get(&rel, &store, &pin, g);

		SIFT_CHECKF(!gb->on_xact_list, "cached gcache entry %u must be untracked from xact_gbufs", g);
		sift_f2_gbuf_unref(gb);
	}
	for (uint32 g = 0; g < 128; g++)
		cached += sift_f2_gcache_has(&rel, &store, &pin, g);
	SIFT_CHECKF(cached == 128, "expected all 128 granules cached under 32 MB budget, got %d (capped at 64?)", cached);

	SiftF2GranuleBuf *held[128];

	for (uint32 g = 0; g < 128; g++)
		held[g] = sift_f2_gcache_get(&rel, &store, &pin, g);
	SIFT_CHECK(!gcache_evict_one(NULL));
	sift_f2_gbuf_unref(sift_f2_gcache_get(&rel, &store, &pin, 1));
	SIFT_CHECK(victim() == NULL);
	sift_f2_gbuf_unref(held[1]);
	sift_f2_gbuf_unref(held[0]);
	SIFT_CHECK(victim()->key.granule_id == 1);
	for (uint32 g = 2; g < 128; g++)
		sift_f2_gbuf_unref(held[g]);
	{
		SiftF2GranuleBuf *held[128];

		for (uint32 g = 0; g < lengthof(held); g++)
			held[g] = sift_f2_gcache_get(&rel, &store, &pin, g);
		SIFT_CHECK(!gcache_evict_one(NULL));
		sift_f2_gbuf_ref(held[42]);
		sift_f2_gbuf_unref(held[42]);
		SIFT_CHECK(victim() == NULL);
		sift_f2_gbuf_unref(held[42]);
		SIFT_CHECK(victim()->gb == held[42]);
		for (uint32 g = 0; g < lengthof(held); g++)
			if (g != 42)
				sift_f2_gbuf_unref(held[g]);
	}

	/* 2. > 512 frames fit under 32 MB budget */
	{
		SiftF2GranuleBuf *gb = sift_f2_gcache_get(&rel, &store, &pin, 0);

		for (uint16 f = 0; f < 1024; f++)
		{
			double		v = 0.0;

			SIFT_CHECK(sift_f2_gcache_cell_f8(&rel, gb, 0, f, NULL, &v));
			SIFT_CHECKF(v == (double) f, "frame %u value %.0f", f, v);
		}
		SIFT_CHECKF(hash_get_num_entries(fcache) == 1024,
					"expected 1024 frames cached under 32 MB budget, got %ld (capped at 512?)",
					hash_get_num_entries(fcache));
		sift_f2_gbuf_unref(gb);
	}

	scan_budget = 32 * 1024;
	sift_f2_gbuf_unref(sift_f2_gcache_get(&rel, &store, &pin, 1));
	SIFT_CHECK(gcache_cached_bytes <= scan_budget);
	scan_budget = 32 * 1024 * 1024;

	/* 3. Tight byte budget evicts granules and frames cleanly */
	sift_backend_cache_kb = 64; /* 32 KB limit per cache */
	for (uint32 g = 128; g < 200; g++)
	{
		SiftF2GranuleBuf *gb = sift_f2_gcache_get(&rel, &store, &pin, g);

		sift_f2_gbuf_unref(gb);
	}
	SIFT_CHECKF(hash_get_num_entries(gcache) <= 32,
				"tight 64 KB budget bounded granules to %ld", hash_get_num_entries(gcache));

	held[0] = sift_f2_gcache_get(&rel, &store, &pin, 199);
	sift_f2_gcache_forget(&rel.rd_locator);
	sift_f2_gbuf_unref(held[0]);
	SIFT_CHECK(victim() == NULL);
	SIFT_CHECKF(hash_get_num_entries(gcache) == 0 && hash_get_num_entries(fcache) == 0,
				"forget cleared caches");
	pgshim_reset();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_f2_gbuf_track_xact(SiftF2GranuleBuf *gb) { pgshim_unreached("sift_f2_gbuf_track_xact"); }
int sift_granule_frame_str(const SiftGranuleView *v, int col, uint32 frame, uint32 **off, char **bytes) { pgshim_unreached("sift_granule_frame_str"); }

void sift_cache_free(void *ptr) { pfree(ptr); }
