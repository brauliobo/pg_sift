/*
 * col/f2/uniq/parts.c - the keys of the small parts of a UNIQUE index, for its writers (f2_uniq_parts.h).
 *
 * A part is written once and never changed, so what a backend reads of one stays right for as long as the manifest names it: the 32-bit tag of the hash of each key of a small part goes to
 * one Bloom filter of the index and to a Bloom filter of the part, and the part is covered. The manifest a probe hands to the scan is the one without the covered parts when the filter of the
 * index does not hold the tag, and else the one with the covered parts whose own filter holds it. Tags of parts a compaction replaced stay (a tag that is not a key of a covered part only makes a
 * probe look at the filters of the parts), and the filter of the index is made again from the parts of the manifest when it holds twice the keys they stand for.
 *
 * The filters are kept per index under the budget of the backend caches, the one of the index at most UNION_BLOCKS_MAX blocks and 1/UNION_BITS_PER_KEY of its bits in keys; a part
 * that does not fit stays out of them and is read by the scan as before.
 *
 * check-memory: allow-allocs the filter of the index is at most UNION_BLOCKS_MAX blocks, the parts it covers at most COVERED_MAX with a filter of BLOOM_BITS_PER_KEY bits for each of their at most PART_ROWS_MAX keys, and the arrays of the manifest follow the parts of one index
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/transam.h"
#include "lib/ilist.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "col/f2/f2.h"
#include "col/f2/scan/ord_stream.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/uniq/parts.h"
#include "col/f2/uniq/persist.h"
#include "col/granule/granule.h"
#include "core/cachebudget.h"
#include "core/hash.h"
#include "core/memtrack.h"

#define PART_ROWS_MAX			1048576	/* cover large compacted parts up to 1M rows via persistent per-part Bloom */
#define DIRECT_ROWS_THRESHOLD	16384	/* parts above this keep a persisted per-part Bloom without retaining raw tag arrays */
#define COVERED_MAX				4096
#define STALE_SLACK				4096
#define BLOOM_BITS_PER_KEY		16
#define BLOOM_LARGE_BITS_PER_KEY 8
#define BLOOM_MAX_BYTES			(1024U * 1024U)
#define BLOOM_PROBES			4
#define UNION_BLOCK_WORDS		8		/* a block of the filter of the index is a cache line */
#define UNION_BLOCKS_MIN		1024
#define UNION_BLOCKS_MAX		262144
#define UNION_BITS_PER_KEY		8		/* the keys it takes: its bits over this, so that a tag it does not hold is wrongly found in 3 of 100 */

typedef SiftUniqPartId PartId;

typedef struct Covered
{
	PartId		id;
	int			partition;		/* in the directory of the manifest the filter has seen */
	int			part_idx;		/* index in plan->partlists[partition].parts */
	SiftPartDesc desc;
	uint64	   *bloom;
	uint32	   *tags;
	uint32		ntags;
	uint32		mask;			/* the filter has mask + 1 bits, a power of two */
} Covered;

typedef struct Filter
{
	uint64		used;
	MemoryContext cx;
	MemoryContext rest_cx;
	uint64	   *ubits;			/* the filter of the index: ublocks blocks of UNION_BLOCK_WORDS words, a power of two of them */
	uint32		ublocks;
	uint32		count;			/* the tags put in it */
	bool		full;
	bool		tombstone;		/* collapsed to a 128 B tombstone after !sift_cache_commit() */
	bool		parts_fp_valid;
	bool		all_covered;
	bool		has_direct;		/* true when any covered part uses direct per-part Bloom (tags == NULL) */
	bool		torn;			/* a refresh began and has not ended: an error left the filter of the index and the covered parts apart */
	int			npartitions;
	Covered    *covered;		/* ascending by generation */
	int			ncovered;
	uint64		parts_fp;
	uint64		uncov_fp;
	uint64		tomb_xact_used;
	Size		tomb_budget_bytes;
	SiftPlanPartList *rest_partlists;
} Filter;

typedef struct FilterKey
{
	uint64		partition;
	RelFileLocator locator;
} FilterKey;

typedef struct FilterEntry
{
	FilterKey	key;
	Filter	   *filter;
	dlist_node node;
} FilterEntry;

static HTAB *filters;
static dlist_head filter_lru = DLIST_STATIC_INIT(filter_lru);

static uint32
tag_of(uint64 fp)
{
	uint32		tag = (uint32) (fp >> 32);

	return tag != 0 ? tag : 1;
}

static uint64
tag_mix(uint32 tag)
{
	uint64		h = tag * UINT64CONST(0x9E3779B97F4A7C15);

	h ^= h >> 32;
	h *= UINT64CONST(0xD6E8FEB86659FD93);
	return h ^ (h >> 29);
}

static uint64 *
union_block(const Filter *f, uint64 h)
{
	return &f->ubits[(h & (f->ublocks - 1)) * UNION_BLOCK_WORDS];
}

static bool
union_has(const Filter *f, uint32 tag)
{
	const uint64 h = tag_mix(tag);
	const uint64 *block = union_block(f, h);

	for (int j = 0; j < BLOOM_PROBES; j++)
	{
		const uint32 b = (h >> (20 + 9 * j)) & 511;

		if ((block[b >> 6] & (UINT64CONST(1) << (b & 63))) == 0)
			return false;
	}
	return true;
}

static void
union_put(Filter *f, uint32 tag)
{
	const uint64 h = tag_mix(tag);
	uint64	   *block = union_block(f, h);

	for (int j = 0; j < BLOOM_PROBES; j++)
	{
		const uint32 b = (h >> (20 + 9 * j)) & 511;

		block[b >> 6] |= UINT64CONST(1) << (b & 63);
	}
	f->count++;
}

static uint32
union_capacity(const Filter *f)
{
	return (uint64) f->ublocks * UNION_BLOCK_WORDS * 64 / UNION_BITS_PER_KEY;
}

/* ---- the filter of a part ---- */

static uint32
bloom_bit(uint32 tag, int j, uint32 mask)
{
	const uint32 h1 = tag * UINT32_C(0x9E3779B1),
				h2 = (tag * UINT32_C(0x85EBCA6B)) | 1;

	return (h1 + j * h2) & mask;
}

/* The filter of n tags, NULL where the budget of the caches has no room for it + extra_bytes */
static uint64 *
bloom_make(Filter *f, const uint32 *tags, uint32 n, Size extra_bytes, uint32 *mask)
{
	const uint64 bpk = n > DIRECT_ROWS_THRESHOLD * 4 ? BLOOM_LARGE_BITS_PER_KEY : BLOOM_BITS_PER_KEY;
	uint64		bits = 64;
	uint64	   *words;

	while (bits < (uint64) n * bpk && bits / 8 < BLOOM_MAX_BYTES)
		bits <<= 1;
	if (!sift_cache_room(bits / 8 + extra_bytes))
		return NULL;
	words = MemoryContextAllocZero(f->cx, bits / 8);
	*mask = (uint32) (bits - 1);
	for (uint32 i = 0; i < n; i++)
		for (int j = 0; j < BLOOM_PROBES; j++)
		{
			const uint32 b = bloom_bit(tags[i], j, *mask);

			words[b >> 6] |= UINT64CONST(1) << (b & 63);
		}
	return words;
}

static bool
bloom_has(const Covered *c, uint32 tag)
{
	for (int j = 0; j < BLOOM_PROBES; j++)
	{
		const uint32 b = bloom_bit(tag, j, c->mask);

		if ((c->bloom[b >> 6] & (UINT64CONST(1) << (b & 63))) == 0)
			return false;
	}
	return true;
}

/* ---- the parts ---- */

static PartId
part_id(const SiftPartDesc *d)
{
	return (PartId) {.gen = d->part_gen,.xmin = U64FromFullTransactionId(d->min_xid),.blk = d->header_blk};
}

static int
covered_cmp(const void *a, const void *b)
{
	const uint64 x = ((const Covered *) a)->id.gen,
				y = ((const Covered *) b)->id.gen;

	return x < y ? -1 : x > y;
}

static Covered *
covered_find(const Filter *f, const PartId *id)
{
	const Covered key = {.id = *id};
	Covered    *c = f->ncovered > 0 ? bsearch(&key, f->covered, f->ncovered, sizeof(Covered), covered_cmp) : NULL;

	return c != NULL && c->id.xmin == id->xmin && c->id.blk == id->blk ? c : NULL;
}

static bool
eligible(const SiftPartDesc *d)
{
	return d->nrows <= PART_ROWS_MAX;
}

typedef struct PartTags
{
	uint32	   *tag;
	uint32		n;
	uint32		cap;
} PartTags;

static bool
part_tag_put(void *arg, uint64 fp)
{
	PartTags   *t = arg;

	if (t->n == t->cap)
		return false;
	t->tag[t->n++] = tag_of(fp);
	return true;
}

/* The tags of the keys of one part, from the heap tuples its rows name; false when the part holds more rows than it says */
static bool
read_part(Relation index, Relation heap, uint64 partition_id, const SiftPartDesc *d, SiftUniqSlabKeyFn key_fp, void *arg, PartTags *tags)
{
	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_scan_pin(index, d, (uint32) partition_id));
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift unique part keys");
	MemoryContext old = MemoryContextSwitchTo(cx);
	bool		room = true;

	for (uint32 g = 0; g < pin->part->hdr.ngranules && room; g++)
	{
		const uint32 n = pin->gdir[g].nrows;
		uint64	   *addr = sift_part_read_tids(index, pin->part, pin->gdir, g);
		ItemPointerData *tids = palloc(Max(n, 1) * sizeof(ItemPointerData));

		for (uint32 i = 0; i < n; i++)
			sift_f2_tid_set(&tids[i], addr[i]);
		room = sift_uniq_fold_tids(heap, tids, n, key_fp, arg, part_tag_put, tags);
		MemoryContextReset(cx);
	}
	sift_f2_pin_unhold(pin);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return room;
}

/* Reads a part not covered yet into c, its tags into the filter of the index and its own filter; false when they have no room (the filter of the index is full from then on) */
static bool
cover(Filter *f, Relation index, Relation heap, uint64 partition_id, int partition, int part_idx, const SiftPartDesc *d, SiftUniqSlabKeyFn key_fp, void *arg, Covered *c)
{
	const PartId id = part_id(d);
	const bool	large = d->nrows > DIRECT_ROWS_THRESHOLD;
	PartTags	tags = {.cap = d->nrows};
	bool		ok;
	Size		tag_bytes;

	if (large && sift_uniq_persist_load(&index->rd_locator, &id, f->cx, &c->bloom, &c->mask, &c->ntags))
	{
		c->tags = NULL;
		c->id = id;
		c->partition = partition;
		c->part_idx = part_idx;
		c->desc = *d;
		f->has_direct = true;
		return true;
	}
	tags.tag = palloc(Max(tags.cap, 1) * sizeof(uint32));
	ok = read_part(index, heap, partition_id, d, key_fp, arg, &tags);
	if (large)
	{
		c->bloom = ok ? bloom_make(f, tags.tag, tags.n, 0, &c->mask) : NULL;
		ok = c->bloom != NULL;
		if (ok)
		{
			sift_uniq_persist_store(&index->rd_locator, &id, c->bloom, c->mask, tags.n);
			c->tags = NULL;
			c->ntags = tags.n;
			c->id = id;
			c->partition = partition;
			c->part_idx = part_idx;
			c->desc = *d;
			f->has_direct = true;
		}
	}
	else
	{
		ok = ok && f->count + tags.n <= union_capacity(f);
		tag_bytes = (Size) Max(tags.n, 1) * sizeof(uint32);
		c->bloom = ok ? bloom_make(f, tags.tag, tags.n, tag_bytes, &c->mask) : NULL;
		ok = c->bloom != NULL;
		if (ok)
		{
			c->tags = MemoryContextAlloc(f->cx, tag_bytes);
			if (tags.n > 0)
				memcpy(c->tags, tags.tag, tags.n * sizeof(uint32));
			c->ntags = tags.n;
			for (uint32 i = 0; i < tags.n; i++)
				union_put(f, tags.tag[i]);
			c->id = id;
			c->partition = partition;
			c->part_idx = part_idx;
			c->desc = *d;
		}
	}
	f->full |= !ok;
	pfree(tags.tag);
	return ok;
}

/* Lets go of the filters of the parts in old (ascending by generation) that now (the same) does not hold */
static void
covered_free_unless(const Covered *old, int nold, const Covered *now, int nnow)
{
	int			j = 0;

	for (int i = 0; i < nold; i++)
	{
		while (j < nnow && now[j].id.gen < old[i].id.gen)
			j++;
		if (j == nnow || now[j].bloom != old[i].bloom)
		{
			pfree(old[i].bloom);
			if (old[i].tags != NULL)
				pfree(old[i].tags);
		}
	}
}

/* Rebuilds the index union filter of `blocks` blocks from surviving covered parts without re-reading the heap; returns how many leading parts of keep it holds, the others must be checked again */
static int
union_reset(Filter *f, uint32 blocks, const Covered *keep, int nkeep)
{
	const Size	bytes = (Size) blocks * UNION_BLOCK_WORDS * sizeof(uint64);
	int			k = 0;

	if (f->ubits != NULL)
	{
		pfree(f->ubits);
		f->ubits = NULL;
	}
	f->count = 0;
	f->full = !sift_cache_room(bytes);
	if (f->full)
		return 0;
	f->ubits = MemoryContextAllocZero(f->cx, bytes);
	f->ublocks = blocks;
	for (; k < nkeep && (keep[k].tags == NULL || f->count + keep[k].ntags <= union_capacity(f)); k++)
		for (uint32 i = 0; keep[k].tags != NULL && i < keep[k].ntags; i++)
			union_put(f, keep[k].tags[i]);
	f->full = k < nkeep;
	return k;
}

static uint64
plan_parts_fp(const SiftPlanSnapshot *plan)
{
	uint64		h = sift_fmix64((uint64) plan->npartitions);

	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPlanPartList *l = &plan->partlists[i];

		h = sift_fmix64(h ^ plan->partitions[i].part_id);
		h = sift_fmix64(h ^ (uint64) l->nparts);
		for (int p = 0; p < l->nparts; p++)
		{
			const SiftPartDesc *d = &l->parts[p];

			h = sift_fmix64(h ^ d->part_gen);
			h = sift_fmix64(h ^ d->header_blk);
			h = sift_fmix64(h ^ U64FromFullTransactionId(d->min_xid));
		}
	}
	return h;
}

static uint64
uncov_parts_fp(const SiftPlanSnapshot *plan, const Filter *f)
{
	uint64		h = 0;

	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPlanPartList *l = &plan->partlists[i];

		for (int p = 0; p < l->nparts; p++)
		{
			const SiftPartDesc *d = &l->parts[p];
			PartId		id = part_id(d);

			if (covered_find(f, &id) == NULL)
			{
				h = sift_fmix64(h ^ d->dv_blk);
				h = sift_fmix64(h ^ d->dv_gen);
				h = sift_fmix64(h ^ (((uint64) d->flags << 8) | d->ext_flags));
			}
		}
	}
	return h;
}

/* Rebuilds f->rest_partlists in f->rest_cx containing only uncovered parts of plan */
static void
build_rest_partlists(Filter *f, const SiftPlanSnapshot *plan)
{
	bool		all = true;
	uint64		uh = 0;

	if (f->rest_cx == NULL)
		f->rest_cx = sift_cache_create_context_in(f->cx, "sift cache unique part keys rest");
	else
		MemoryContextReset(f->rest_cx);
	f->rest_partlists = MemoryContextAlloc(f->rest_cx, Max(plan->npartitions, 1) * sizeof(SiftPlanPartList));
	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPlanPartList *from = &plan->partlists[i];
		SiftPlanPartList *to = &f->rest_partlists[i];

		*to = *from;
		to->parts = NULL;
		to->nparts = 0;
		for (int p = 0; p < from->nparts; p++)
		{
			const SiftPartDesc *d = &from->parts[p];
			PartId		id = part_id(d);

			if (covered_find(f, &id) == NULL)
			{
				if (to->parts == NULL)
					to->parts = MemoryContextAlloc(f->rest_cx, from->nparts * sizeof(SiftPartDesc));
				to->parts[to->nparts++] = *d;
				uh = sift_fmix64(uh ^ d->dv_blk);
				uh = sift_fmix64(uh ^ d->dv_gen);
				uh = sift_fmix64(uh ^ (((uint64) d->flags << 8) | d->ext_flags));
				all = false;
			}
		}
	}
	f->all_covered = all;
	f->uncov_fp = uh;
}

/* The filter of the index is made again when it holds twice the keys of the parts it may take (a compaction replaced the others), or is too small for them: its blocks are 32 bits for each of their rows, at most UNION_BLOCKS_MAX; returns how many leading parts of keep stay covered */
static int
union_fit(Filter *f, uint64 rows, const Covered *keep, int nkeep)
{
	uint32		blocks = UNION_BLOCKS_MIN;

	while (blocks < UNION_BLOCKS_MAX && (uint64) blocks * UNION_BLOCK_WORDS * 64 < rows * 4 * UNION_BITS_PER_KEY)
		blocks <<= 1;
	if (f->ubits == NULL || (!f->full && blocks > f->ublocks) || f->count > 2 * rows + STALE_SLACK)
		return union_reset(f, blocks, keep, nkeep);
	return nkeep;
}

/* Reads the parts of plan the table does not cover (when allow_cover), and updates the uncovered partlists */
static void
refresh(Filter *f, Relation index, Relation heap, const SiftPlanSnapshot *plan, uint64 pfp, bool allow_cover, SiftUniqSlabKeyFn key_fp, void *arg)
{
	Covered    *now;
	int			n = 0,
				nparts = 0;
	uint64		rows = 0;

	f->torn = true;
	for (int i = 0; i < plan->npartitions; i++)
		nparts += plan->partlists[i].nparts;
	now = palloc(Max(Min(nparts, COVERED_MAX), 1) * sizeof(Covered));
	for (int i = 0; i < plan->npartitions; i++)
		for (int p = 0; p < plan->partlists[i].nparts; p++)
		{
			const SiftPartDesc *d = &plan->partlists[i].parts[p];

			if (!eligible(d))
				continue;
			if (d->nrows <= DIRECT_ROWS_THRESHOLD)
				rows += d->nrows;
			if (n < COVERED_MAX)
			{
				PartId		id = part_id(d);
				Covered    *known = covered_find(f, &id);

				if (known != NULL)
				{
					now[n] = *known;
					now[n].partition = i;
					now[n].part_idx = p;
					now[n++].desc = *d;
				}
			}
		}
	n = union_fit(f, rows, now, n);
	for (int i = 0; i < plan->npartitions && allow_cover && !f->full; i++)
		for (int p = 0; p < plan->partlists[i].nparts && n < COVERED_MAX && !f->full; p++)
		{
			const SiftPartDesc *d = &plan->partlists[i].parts[p];
			PartId		id = part_id(d);

			if (eligible(d) && covered_find(f, &id) == NULL &&
				cover(f, index, heap, plan->partitions[i].part_id, i, p, d, key_fp, arg, &now[n]))
				n++;
		}
	qsort(now, n, sizeof(Covered), covered_cmp);
	covered_free_unless(f->covered, f->ncovered, now, n);
	if (f->covered != NULL)
		pfree(f->covered);
	f->covered = MemoryContextAlloc(f->cx, Max(n, 1) * sizeof(Covered));
	memcpy(f->covered, now, n * sizeof(Covered));
	f->ncovered = n;
	f->has_direct = false;
	for (int k = 0; k < n; k++)
		f->has_direct |= f->covered[k].tags == NULL;
	pfree(now);
	build_rest_partlists(f, plan);
	f->parts_fp = pfp;
	f->parts_fp_valid = true;
	f->npartitions = plan->npartitions;
	f->torn = false;
}

static SiftPlanSnapshot *
shallow_snapshot(const SiftPlanSnapshot *plan, SiftPlanPartList *partlists, MemoryContext cx)
{
	SiftPlanSnapshot *out = MemoryContextAlloc(cx, sizeof(SiftPlanSnapshot));

	*out = *plan;
	out->partlists = partlists;
	out->part_id_ht = NULL;
	out->part_id_mask = 0;
	out->nscopes = 0;
	out->scopes = NULL;
	out->card_view = NULL;
	return out;
}

/* The manifest of the rest and the covered parts whose filter holds the tag, a copy in cx using fresh SiftPartDesc from plan */
static const SiftPlanSnapshot *
narrowed(const Filter *f, const SiftPlanSnapshot *plan, uint32 tag, MemoryContext cx)
{
	SiftPlanPartList *partlists;
	int		   *pick = palloc(Max(f->ncovered, 1) * sizeof(int));
	int			npick = 0;
	int		   *counts;

	for (int i = 0; i < f->ncovered; i++)
		if (bloom_has(&f->covered[i], tag))
			pick[npick++] = i;
	if (npick == 0)
	{
		pfree(pick);
		return shallow_snapshot(plan, f->rest_partlists, cx);
	}
	partlists = MemoryContextAlloc(cx, Max(plan->npartitions, 1) * sizeof(SiftPlanPartList));
	memcpy(partlists, f->rest_partlists, plan->npartitions * sizeof(SiftPlanPartList));
	counts = palloc0(Max(plan->npartitions, 1) * sizeof(int));
	for (int i = 0; i < npick; i++)
		counts[f->covered[pick[i]].partition]++;
	for (int i = 0; i < plan->npartitions; i++)
	{
		SiftPlanPartList *list = &partlists[i];

		if (counts[i] > 0)
		{
			list->parts = MemoryContextAlloc(cx, (list->nparts + counts[i]) * sizeof(SiftPartDesc));
			if (f->rest_partlists[i].nparts > 0)
				memcpy(list->parts, f->rest_partlists[i].parts, list->nparts * sizeof(SiftPartDesc));
		}
	}
	for (int i = 0; i < npick; i++)
	{
		const Covered *c = &f->covered[pick[i]];
		SiftPlanPartList *list = &partlists[c->partition];

		list->parts[list->nparts++] = plan->partlists[c->partition].parts[c->part_idx];
	}
	pfree(counts);
	pfree(pick);
	return shallow_snapshot(plan, partlists, cx);
}

/* ---- the filters of the backend ---- */

static void
filter_drop(FilterEntry *e)
{
	dlist_delete(&e->node);
	sift_cache_delete_context(e->filter->cx);
	(void) hash_search(filters, &e->key, HASH_REMOVE, NULL);
}

static FilterEntry *
filter_oldest(void)
{
	FilterEntry *e;

	if (dlist_is_empty(&filter_lru))
		return NULL;
	e = dlist_tail_element(FilterEntry, node, &filter_lru);
	return sift_cache_used_in_xact(e->filter->used) ? NULL : e;
}

static uint64
filters_oldest(void *ctx pg_attribute_unused())
{
	FilterEntry *e = filter_oldest();

	return e != NULL ? e->filter->used : UINT64_MAX;
}

static bool
filters_evict_one(void *ctx pg_attribute_unused())
{
	FilterEntry *e = filter_oldest();

	if (e == NULL)
		return false;
	filter_drop(e);
	return true;
}

static const SiftCacheKind filters_kind = {"col_f2_uniq_parts", filters_oldest, filters_evict_one, NULL};

static Filter *
filter_make(void)
{
	MemoryContext cx = sift_cache_create_context("sift cache unique part keys");
	Filter	   *f = MemoryContextAllocZero(cx, sizeof(Filter));

	f->cx = cx;
	return f;
}

/* The filter of the entry, made again empty when a refresh an error cut short left it torn: its covered parts are no longer all in the filter of the index */
static Filter *
filter_whole(FilterEntry *e)
{
	Filter	   *torn = e->filter;

	if (!torn->torn)
		return torn;
	e->filter = filter_make();
	e->filter->used = torn->used;
	sift_cache_delete_context(torn->cx);
	return e->filter;
}

static FilterEntry *
filter_get(Relation index, const SiftPlanSnapshot *plan, bool create)
{
	FilterKey	key = {.partition = plan->npartitions == 1 ? plan->partitions[0].part_id : 0,.locator = index->rd_locator};
	FilterEntry *e;

	e = filters != NULL ? hash_search(filters, &key, HASH_FIND, NULL) : NULL;
	if (e == NULL)
	{
		if (!create || !sift_cache_room(8192))
			return NULL;
		if (filters == NULL)
		{
			HASHCTL		ctl = {.keysize = offsetof(FilterKey, locator) + sizeof(RelFileLocator),.entrysize = sizeof(FilterEntry),.hcxt = sift_cache_root_context()};

			filters = hash_create("sift unique parts filters", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
			sift_cache_register(&filters_kind);
		}
		Filter *f = filter_make();

		e = hash_search(filters, &key, HASH_ENTER, NULL);
		e->filter = f;
		dlist_push_head(&filter_lru, &e->node);
	}
	else
		dlist_move_head(&filter_lru, &e->node);
	e->filter->used = sift_cache_tick();
	return e;
}

void
sift_uniq_parts_forget(const RelFileLocator *locator)
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &filter_lru)
	{
		FilterEntry *e = dlist_container(FilterEntry, node, it.cur);

		if (RelFileLocatorEquals(e->key.locator, *locator))
			filter_drop(e);
	}
}

static const SiftPlanSnapshot *
candidate_parts(const SiftPlanSnapshot *plan, const SiftF2KeyRange *range, MemoryContext cx)
{
	sift_phase_visit(sift_resource_id(col_unique_probe, candidate_parts_visits, count));
	if (!range->has_lo && !range->has_hi)
		return plan;

	int			first = sift_f2_first_reaching(plan, range->has_lo ? range->lo : NULL);
	int			last = sift_f2_last_overlapping(plan, first, range->has_hi ? range->hi : NULL);
	int			count = last - first + 1;
	SiftF2KeySet keys = {.n = 1,.range = {*range}};
	SiftPlanPartList *lists = MemoryContextAlloc(cx, Max(count, 1) * sizeof(*lists));
	SiftPlanSnapshot *slice = shallow_snapshot(plan, lists, cx);

	slice->npartitions = count;
	slice->partitions += first;
	slice->tails += first;
	for (int i = 0; i < count; i++)
	{
		const SiftPlanPartList *src = &plan->partlists[first + i];
		SiftPlanPartList *dst = &lists[i];

		*dst = *src;
		dst->nparts = 0;
		for (int j = 0; j < src->nparts; j++)
		{
			const SiftPartDesc *part = &src->parts[j];

			if (!sift_f2_part_overlaps(part, &keys))
				continue;
			if (dst->nparts == 0)
				dst->parts = MemoryContextAlloc(cx, src->nparts * sizeof(*dst->parts));
			dst->parts[dst->nparts++] = *part;
		}
	}
	return slice;
}

const SiftPlanSnapshot *
sift_uniq_parts_prune(Relation index, Relation heap, const SiftPlanSnapshot *plan, const SiftF2KeyRange *range, uint64 fp64, SiftUniqSlabKeyFn key_fp, void *arg, bool allow_cover, MemoryContext cx)
{
	FilterEntry *e;
	const uint32 tag = tag_of(fp64);
	uint64		pfp;

	plan = candidate_parts(plan, range, cx);
	e = filter_get(index, plan, allow_cover);
	if (e == NULL)
		return plan;
	Filter	   *f = filter_whole(e);

	pfp = plan_parts_fp(plan);
	if (f->tombstone)
	{
		if (f->tomb_budget_bytes == sift_cache_limit_bytes() &&
			(f->parts_fp == pfp || sift_cache_used_in_xact(f->tomb_xact_used)))
			return plan;
		f->tombstone = false;
		f->full = false;
		f->parts_fp_valid = false;
	}
	if (!f->parts_fp_valid || f->parts_fp != pfp)
	{
		refresh(f, index, heap, plan, pfp, allow_cover, key_fp, arg);
		if (allow_cover && !sift_cache_commit())
		{
			MemoryContext old_cx = f->cx;
			MemoryContext tomb_cx = sift_cache_create_context("sift cache unique part keys");
			Filter	   *tomb = MemoryContextAllocZero(tomb_cx, sizeof(Filter));

			tomb->cx = tomb_cx;
			tomb->used = f->used;
			tomb->full = true;
			tomb->tombstone = true;
			tomb->parts_fp_valid = true;
			tomb->parts_fp = pfp;
			tomb->tomb_budget_bytes = sift_cache_limit_bytes();
			tomb->tomb_xact_used = f->used;
			e->filter = tomb;
			sift_cache_delete_context(old_cx);
			(void) sift_cache_commit();
			return plan;
		}
	}
	else if (!f->all_covered && uncov_parts_fp(plan, f) != f->uncov_fp)
		build_rest_partlists(f, plan);
	if (f->full && f->ncovered == 0)
		return plan;
	{
		bool		hit = f->ubits != NULL && union_has(f, tag);

		if (!hit && f->has_direct)
			for (int i = 0; i < f->ncovered && !hit; i++)
				if (f->covered[i].tags == NULL && bloom_has(&f->covered[i], tag))
					hit = true;
		return hit ? narrowed(f, plan, tag, cx) : shallow_snapshot(plan, f->rest_partlists, cx);
	}
}
