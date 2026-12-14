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
#include "col/f2/uniq/bloom.h"
#include "col/f2/uniq/parts.h"
#include "col/f2/uniq/persist.h"
#include "col/granule/granule.h"
#include "col/f2/uniq/filter.h"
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
	uint32		nblocks;		/* blocked Bloom: nblocks 64-byte (512-bit) cache-line blocks */
} Covered;

typedef struct Filter
{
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
	uint64		visibility_fp;
	uint64		tomb_xact_used;
	Size		tomb_budget_bytes;
	SiftPlanPartList *rest_partlists;
} Filter;

static uint32
tag_of(uint64 fp)
{
	return sift_uniq_bloom_tag(fp);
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

/* The blocked Bloom filter of n tags, NULL where the budget of the caches has no room for it + extra_bytes */
static uint64 *
bloom_make(Filter *f, const uint32 *tags, uint32 n, Size extra_bytes, uint32 *nblocks_out)
{
	const uint32 bpk = n > DIRECT_ROWS_THRESHOLD * 4 ? BLOOM_LARGE_BITS_PER_KEY : BLOOM_BITS_PER_KEY;
	const uint32 nblocks = sift_uniq_bloom_nblocks(n, bpk);
	const Size	bytes = sift_uniq_bloom_bytes(nblocks);
	uint64	   *words;

	if (!sift_cache_room(bytes + extra_bytes))
		return NULL;
	words = MemoryContextAllocZero(f->cx, bytes);
	*nblocks_out = nblocks;
	for (uint32 i = 0; i < n; i++)
		sift_uniq_bloom_put(words, nblocks, tags[i]);
	return words;
}

static bool
bloom_has(const Covered *c, uint32 tag)
{
	return sift_uniq_bloom_has(c->bloom, c->nblocks, tag);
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

/* Reads SEC_UNIQUE_FILTER directly from a Format 2.3 part without touching the heap; sets *oom if cache budget is full */
static bool
load_persisted_filter(Filter *f, Relation index, uint64 partition_id, const SiftPartDesc *d, Covered *c, bool *oom)
{
	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_scan_pin(index, d, (uint32) partition_id));
	uint64		len = 0;
	void	   *raw = sift_part_read_section(index, pin->part, SEC_UNIQUE_FILTER, &len);
	SiftUniqFilterHdr hdr;
	const void *words = NULL;
	bool		ok = false;

	sift_f2_pin_unhold(pin);
	if (raw == NULL)
		return false;
	if (sift_uniq_filter_parse(raw, len, &hdr, &words))
	{
		Size		bytes = sift_uniq_bloom_bytes(hdr.nblocks);

		if (!sift_cache_room(bytes))
			*oom = true;
		else
		{
			c->bloom = MemoryContextAlloc(f->cx, bytes);
			memcpy(c->bloom, words, bytes);
			c->nblocks = hdr.nblocks;
			c->ntags = hdr.nkeys;
			c->tags = NULL;
			ok = true;
		}
	}
	pfree(raw);
	return ok;
}

/* Reads a part not covered yet into c, its tags into the filter of the index and its own filter; false when they have no room (the filter of the index is full from then on) */
static bool
cover(Filter *f, Relation index, Relation heap, uint64 partition_id, int partition, int part_idx, const SiftPartDesc *d, SiftUniqSlabKeyFn key_fp, void *arg, Covered *c)
{
	const PartId id = part_id(d);
	const bool	has_sec = (d->section_flags & SIFT_PART_DESC_UNIQUE_FILTER) != 0;
	const bool	large = d->nrows > DIRECT_ROWS_THRESHOLD;
	PartTags	tags = {.cap = d->nrows};
	bool		ok;
	Size		tag_bytes;

	if ((large || has_sec) && sift_uniq_persist_load(&index->rd_locator, &id, f->cx, &c->bloom, &c->nblocks, &c->ntags))
	{
		c->tags = NULL;
		c->id = id;
		c->partition = partition;
		c->part_idx = part_idx;
		c->desc = *d;
		f->has_direct = true;
		return true;
	}
	if (has_sec)
	{
		bool		oom = false;

		if (load_persisted_filter(f, index, partition_id, d, c, &oom))
		{
			sift_uniq_persist_store(&index->rd_locator, &id, c->bloom, c->nblocks, c->ntags);
			c->id = id;
			c->partition = partition;
			c->part_idx = part_idx;
			c->desc = *d;
			f->has_direct = true;
			return true;
		}
		if (oom)
		{
			f->full = true;
			return false;
		}
	}
	tags.tag = palloc(Max(tags.cap, 1) * sizeof(uint32));
	ok = read_part(index, heap, partition_id, d, key_fp, arg, &tags);
	if (large)
	{
		c->bloom = ok ? bloom_make(f, tags.tag, tags.n, 0, &c->nblocks) : NULL;
		ok = c->bloom != NULL;
		if (ok)
		{
			sift_uniq_persist_store(&index->rd_locator, &id, c->bloom, c->nblocks, tags.n);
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
		c->bloom = ok ? bloom_make(f, tags.tag, tags.n, tag_bytes, &c->nblocks) : NULL;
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

/* Rebuilds f->rest_partlists in f->rest_cx containing only uncovered parts of plan */
static void
build_rest_partlists(Filter *f, const SiftPlanSnapshot *plan)
{
	bool		all = true;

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
				all = false;
			}
		}
	}
	f->all_covered = all;
	f->visibility_fp = plan->visibility_fp;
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

typedef struct ProbeRange
{
	int			first;
	int			count;
	SiftF2KeySet keys;
} ProbeRange;

/* Reads the parts of plan the table does not cover (when allow_cover), and updates the uncovered partlists */
static void
refresh(Filter *f, Relation index, Relation heap, const SiftPlanSnapshot *plan, const ProbeRange *probe, uint64 pfp, bool allow_cover, SiftUniqSlabKeyFn key_fp, void *arg)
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
	for (int i = probe->first; i < probe->first + probe->count && allow_cover && !f->full; i++)
		for (int p = 0; p < plan->partlists[i].nparts && n < COVERED_MAX && !f->full; p++)
		{
			const SiftPartDesc *d = &plan->partlists[i].parts[p];
			PartId		id = part_id(d);

			if (eligible(d) && sift_f2_part_overlaps(d, &probe->keys) && covered_find(f, &id) == NULL &&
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
	out->fingerprinted = false;
	out->part_id_ht = NULL;
	out->part_id_mask = 0;
	out->nscopes = 0;
	out->scopes = NULL;
	out->card_view = NULL;
	return out;
}

/* The manifest of the rest and the covered parts whose filter holds the tag, a copy in cx using fresh SiftPartDesc from plan */
static SiftPlanPartList *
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
		return f->rest_partlists;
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
	return partlists;
}

/* ---- the filters of the backend ---- */

static void
filter_drop(void *entry)
{
	FilterEntry *e = entry;
	Filter *f = e->filter;

	sift_cache_delete_context(f->cx);
}

static SiftCacheLru filters;
static const SiftCacheKind filters_kind = SIFT_CACHE_LRU_KIND("col_f2_uniq_parts", &filters);
static SiftCacheLru filters = {
	.name = "sift cache unique parts filters",
	.keysize = offsetof(FilterKey, locator) + sizeof(RelFileLocator),
	.entrysize = sizeof(FilterEntry),
	.node_off = offsetof(FilterEntry, node),
	.drop = filter_drop,
	.hold_in_xact = true,
	.kind = &filters_kind
};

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
	sift_cache_delete_context(torn->cx);
	return e->filter;
}

static FilterEntry *
filter_get(Relation index, uint64 partition, bool create)
{
	FilterKey	key = {.part_id = partition,.locator = index->rd_locator};
	FilterEntry *e;

	e = sift_cache_lru_find(&filters, &key);
	if (e == NULL)
	{
		Filter *f;

		if (!create || !sift_cache_room(8192))
			return NULL;
		f = filter_make();
		e = sift_cache_lru_enter(&filters, &key);
		e->filter = f;
	}
	else
		sift_cache_lru_touch(&filters, e);
	return e;
}

void
sift_uniq_parts_forget(const RelFileLocator *locator)
{
	sift_uniq_filter_forget(&filters, locator);
}

static const SiftPlanSnapshot *
candidate_parts(const SiftPlanSnapshot *plan, SiftPlanPartList *parts, const ProbeRange *probe, MemoryContext cx)
{
	sift_phase_visit(sift_resource_id(col_unique_probe, candidate_parts_visits, count));
	const SiftF2KeyRange *range = &probe->keys.range[0];
	int			first = probe->first;
	int			count = probe->count;

	if (!range->has_lo && !range->has_hi)
		return parts == plan->partlists ? plan : shallow_snapshot(plan, parts, cx);

	SiftPlanPartList *lists = MemoryContextAlloc(cx, Max(count, 1) * sizeof(*lists));
	SiftPlanSnapshot *slice = shallow_snapshot(plan, lists, cx);

	slice->npartitions = count;
	slice->partitions += first;
	slice->tails += first;
	for (int i = 0; i < count; i++)
	{
		const SiftPlanPartList *src = &parts[first + i];
		SiftPlanPartList *dst = &lists[i];

		*dst = *src;
		dst->nparts = 0;
		for (int j = 0; j < src->nparts; j++)
		{
			const SiftPartDesc *part = &src->parts[j];

			if (!sift_f2_part_overlaps(part, &probe->keys))
				continue;
			if (dst->nparts == 0)
				dst->parts = MemoryContextAlloc(cx, src->nparts * sizeof(*dst->parts));
			dst->parts[dst->nparts++] = *part;
		}
	}
	return slice;
}

static SiftPlanPartList *
filtered_lists(Relation index, Relation heap, const SiftPlanSnapshot *plan, const ProbeRange *probe, uint64 fp64, SiftUniqSlabKeyFn key_fp, void *arg, bool allow_cover, MemoryContext cx)
{
	FilterEntry *e;
	const uint32 tag = tag_of(fp64);
	uint64		pfp;

	e = filter_get(index, probe->count == 1 ? plan->partitions[probe->first].part_id : 0, allow_cover);
	if (e == NULL)
		return plan->partlists;
	Filter	   *f = filter_whole(e);

	Assert(plan->fingerprinted);
	pfp = plan->parts_fp;
	if (f->tombstone)
	{
		if (f->tomb_budget_bytes == sift_cache_limit_bytes() &&
			(f->parts_fp == pfp || sift_cache_used_in_xact(f->tomb_xact_used)))
			return plan->partlists;
		f->tombstone = false;
		f->full = false;
		f->parts_fp_valid = false;
	}
	if (!f->parts_fp_valid || f->parts_fp != pfp)
	{
		refresh(f, index, heap, plan, probe, pfp, allow_cover, key_fp, arg);
		if (allow_cover && !sift_cache_commit())
		{
			MemoryContext old_cx = f->cx;
			MemoryContext tomb_cx = sift_cache_create_context("sift cache unique part keys");
			Filter	   *tomb = MemoryContextAllocZero(tomb_cx, sizeof(Filter));

			tomb->cx = tomb_cx;
			tomb->full = true;
			tomb->tombstone = true;
			tomb->parts_fp_valid = true;
			tomb->parts_fp = pfp;
			tomb->tomb_budget_bytes = sift_cache_limit_bytes();
			tomb->tomb_xact_used = e->node.used;
			e->filter = tomb;
			sift_cache_delete_context(old_cx);
			(void) sift_cache_commit();
			return plan->partlists;
		}
	}
	else if (!f->all_covered && plan->visibility_fp != f->visibility_fp)
		build_rest_partlists(f, plan);
	if (f->full && f->ncovered == 0)
		return plan->partlists;
	{
		bool		hit = f->ubits != NULL && union_has(f, tag);

		if (!hit && f->has_direct)
			for (int i = 0; i < f->ncovered && !hit; i++)
				if (f->covered[i].tags == NULL && bloom_has(&f->covered[i], tag))
					hit = true;
		return hit ? narrowed(f, plan, tag, cx) : f->rest_partlists;
	}
}

const SiftPlanSnapshot *
sift_uniq_parts_prune(Relation index, Relation heap, const SiftPlanSnapshot *plan, const SiftF2KeyRange *range, uint64 fp64, SiftUniqSlabKeyFn key_fp, void *arg, bool allow_cover, MemoryContext cx)
{
	int			first = sift_f2_first_reaching(plan, range->has_lo ? range->lo : NULL);
	int			last = sift_f2_last_overlapping(plan, first, range->has_hi ? range->hi : NULL);
	ProbeRange	probe = {.first = first,.count = last - first + 1,.keys = {.n = 1,.range = {*range}}};
	SiftPlanPartList *parts = filtered_lists(index, heap, plan, &probe, fp64, key_fp, arg, allow_cover, cx);

	return candidate_parts(plan, parts, &probe, cx);
}
