#include "core/host.h"

#include "col/f2/part/format.h"
#include "core/f2/fsm/fsm.h"
#include "core/hash.h"
#include "core/page_io.h"
#include "core/xlog.h"

static uint32
live_home(const SiftLivePackedSet *set, BlockNumber blk, uint64 part_gen)
{
	return (uint32) (sift_fmix64(part_gen ^ ((uint64) blk << 32)) & set->mask);
}

static void
live_add(SiftLivePackedSet *set, BlockNumber blk, uint64 part_gen)
{
	uint32		h = live_home(set, blk, part_gen);

	while (set->slots[h].header_blk != InvalidBlockNumber)
		h = (h + 1) & set->mask;
	set->slots[h] = (SiftLivePackedKey) {blk, part_gen};
	set->count++;
}

static SiftLivePackedKey *
live_find(const SiftLivePackedSet *set, BlockNumber blk, uint64 part_gen)
{
	for (uint32 h = live_home(set, blk, part_gen); set->slots[h].header_blk != InvalidBlockNumber; h = (h + 1) & set->mask)
		if (set->slots[h].header_blk == blk && set->slots[h].part_gen == part_gen)
			return &set->slots[h];
	return NULL;
}

void
sift_live_packed_set_remove(SiftLivePackedSet *set, BlockNumber blk, uint64 part_gen)
{
	SiftLivePackedKey *key = live_find(set, blk, part_gen);

	if (key != NULL)
		key->part_gen = 0;
}

static void
live_grow(SiftLivePackedSet *set)
{
	SiftLivePackedKey *old = set->slots;
	uint32		n = set->mask + 1;

	set->mask = n * 2 - 1;
	set->slots = palloc((set->mask + 1) * sizeof(SiftLivePackedKey));
	for (uint32 i = 0; i <= set->mask; i++)
		set->slots[i].header_blk = InvalidBlockNumber;
	set->count = 0;
	for (uint32 i = 0; i < n; i++)
		if (old[i].header_blk != InvalidBlockNumber && old[i].part_gen != 0)
			live_add(set, old[i].header_blk, old[i].part_gen);
	pfree(old);
}
void
sift_live_packed_set_add(SiftLivePackedSet *set, BlockNumber blk, uint64 part_gen)
{
	if ((uint64) (set->count + 1) * 2 > (uint64) set->mask + 1)
		live_grow(set);
	live_add(set, blk, part_gen);
}
void
sift_live_packed_set_build(Relation rel, SiftLivePackedSet *set)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	set->version = mr.version;
	set->mask = 63;
	set->slots = palloc((set->mask + 1) * sizeof(SiftLivePackedKey));
	for (uint32 i = 0; i <= set->mask; i++)
		set->slots[i].header_blk = InvalidBlockNumber;
	set->count = 0;
	for (int k = 0; k < mr.n; k++)
	{
		int			np;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, &mr.entries[k], &np);
		for (int j = 0; j < np; j++)
			if ((parts[j].flags & SIFT_PART_FLAG_PACKED_SLOT) != 0)
				sift_live_packed_set_add(set, parts[j].header_blk, parts[j].part_gen);
		pfree(parts);
	}
	pfree(mr.entries);
}

void
sift_live_packed_set_free(SiftLivePackedSet *set)
{
	pfree(set->slots);
	set->slots = NULL;
}

bool
sift_packed_unreferenced_in(Relation rel, BlockNumber blk, const SiftPartRef *leaving, int nleaving, const SiftLivePackedSet *live)
{
	PGAlignedBlock img;
	Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
	Page		page = img.data;
	const SiftPackedPageData *pp = (const SiftPackedPageData *) SiftPageGetData(page);

	memcpy(page, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect(rel, page, blk, SIFT_PT_PACKED_PART, 0, 0);
	if (pp->magic != SIFT_PACKED_MAGIC || !sift_page_sum_ok(page) || pp->nslots == 0 || pp->nslots > SIFT_PACKED_MAX_SLOTS)
		SIFT_CORRUPT(rel, "Block %u: the packed page has the wrong magic, slot count or checksum.", blk);
	for (int i = 0; i < pp->nslots; i++)
	{
		const SiftPackedSlot *s = &pp->slots[i];
		int			lo = 0,
					hi = nleaving;

		while (lo < hi)
		{
			int			mid = lo + (hi - lo) / 2;

			if (leaving[mid].part_gen < s->part_gen)
				lo = mid + 1;
			else
				hi = mid;
		}
		if ((lo == nleaving || leaving[lo].part_gen != s->part_gen) && live_find(live, blk, s->part_gen) != NULL)
			return false;
	}
	return true;
}

bool
sift_packed_unreferenced(Relation rel, BlockNumber blk, const SiftPartRef *leaving, int nleaving)
{
	SiftLivePackedSet live;
	bool		free;

	sift_live_packed_set_build(rel, &live);
	free = sift_packed_unreferenced_in(rel, blk, leaving, nleaving, &live);
	sift_live_packed_set_free(&live);
	return free;
}

static int pg_attribute_unused()
sift_pack_fit(const SiftPackItem *items, int n)
{
	uint32		end = sizeof(SiftPackedPageData);
	int			k = 0;

	while (k < n && k < SIFT_PACKED_MAX_SLOTS && MAXALIGN(end) + items[k].len <= SIFT_PAGE_PAYLOAD)
		end = MAXALIGN(end) + items[k++].len;
	return k;
}

BlockNumber
sift_pack_write(Relation rel, const SiftPackItem *items, int n)
{
	PGAlignedBlock img;
	Page		page = img.data;
	SiftPackedPageData *pp;
	uint32		end = sizeof(SiftPackedPageData);
	BlockNumber blk;
	SiftXlog	x;

	Assert(n >= 1 && n == sift_pack_fit(items, n));
	sift_page_init_part(page, SIFT_PT_PACKED_PART, 0, 0);
	pp = (SiftPackedPageData *) SiftPageGetData(page);
	pp->magic = SIFT_PACKED_MAGIC;
	pp->version = SIFT_PACKED_VERSION;
	pp->nslots = n;
	for (int i = 0; i < n; i++)
	{
		end = MAXALIGN(end);
		pp->slots[i] = (SiftPackedSlot) {.part_gen = items[i].part_gen,.part_id = items[i].part_id,.off = end,.len = items[i].len};
		memcpy(SiftPageGetData(page) + end, items[i].image, items[i].len);
		end += items[i].len;
	}
	pp->used_end = end;
	SiftPageSetUsed(page, end);
	sift_page_seal(page);
	blk = sift_fsm_alloc_meta_page(rel);
	x = sift_xlog_start(rel);
	memcpy(sift_xlog_register(&x, sift_blk_new(rel, blk), GENERIC_XLOG_FULL_IMAGE), page, BLCKSZ);
	sift_xlog_done(&x);
	return blk;
}

/* ---- the part moved piece by piece ---- */
