/*
 * core/extent.c - the indirect extent list of a part (core/extent.h).
 */
#include "core/host.h"

#include "core/f2/chain_io.h"
#include "core/f2/extent.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/walk.h"
#include "core/page_io.h"

#define EXTL(p)		((SiftExtentListPageData *) SiftPageGetData(p))

typedef struct ExtListArg
{
	uint64		part_gen;
	uint32		part_id;
	const SiftExtent *ext;
} ExtListArg;

static BlockNumber
meta_page(Relation rel, void *arg)
{
	return sift_fsm_alloc_meta_page(rel);
}

static void
extlist_fill(char *img, int from, int cnt, BlockNumber next, void *arg)
{
	const ExtListArg *a = arg;

	sift_page_init_part(img, SIFT_PT_EXTLIST, a->part_gen, a->part_id);
	EXTL(img)->magic = SIFT_EXTLIST_MAGIC;
	EXTL(img)->nentries = cnt;
	EXTL(img)->next_blk = next;
	EXTL(img)->part_gen = a->part_gen;
	memcpy(EXTL(img)->ext, a->ext + from, cnt * sizeof(SiftExtent));
	SiftPageSetUsed(img, offsetof(SiftExtentListPageData, ext) + cnt * sizeof(SiftExtent));
	sift_page_seal(img);
}

/* STOR[STOR-WAL-03]: batch GenericXLog writes (up to 4 pages/record; -15% meta WAL) */
BlockNumber
sift_extlist_write(Relation rel, uint64 part_gen, uint32 part_id, const SiftExtent *ext, int n)
{
	ExtListArg	a = {part_gen, part_id, ext};

	return sift_f2_chain_write(rel, &(SiftChainSpec) {n, SIFT_EXTLIST_CAP, meta_page, NULL, extlist_fill, &a});
}

SiftExtent *
sift_extlist_read(Relation rel, BlockNumber head, uint64 part_gen, uint32 part_id, int n, BlockNumber **pages, int *npages)
{
	SiftExtent *out;
	int			got = 0,
				np = 0;
	SiftWalk	w = SIFT_WALK_INIT(rel, "the extent list of a part");

	if (n < 0 || !AllocSizeIsValid((Size) Max(n, 1) * sizeof(SiftExtent)))
		SIFT_CORRUPT(rel, "The part %llu names %d extents, more than one allocation holds.", (unsigned long long) part_gen, n);
	out = palloc(Max(n, 1) * sizeof(SiftExtent));
	if (pages != NULL)
		*pages = palloc(Max(n, 1) * sizeof(BlockNumber));
	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
		Page		page = BufferGetPage(buf);
		SiftExtentListPageData *l = EXTL(page);

		sift_page_expect(rel, page, blk, SIFT_PT_EXTLIST, part_gen, part_id);
		if (l->magic != SIFT_EXTLIST_MAGIC || l->part_gen != part_gen || !sift_page_sum_ok(page) || l->nentries == 0 ||
			l->nentries > SIFT_EXTLIST_CAP || got + l->nentries > n)
			SIFT_CORRUPT(rel, "Block %u: the extent list of part %llu is damaged.", blk, (unsigned long long) part_gen);
		memcpy(out + got, l->ext, l->nentries * sizeof(SiftExtent));
		got += l->nentries;
		if (pages != NULL)
			(*pages)[np] = blk;
		np++;
		blk = l->next_blk;
		UnlockReleaseBuffer(buf);
	}
	if (got != n)
		SIFT_CORRUPT(rel, "The extent list of part %llu holds %d extents, its header says %d.", (unsigned long long) part_gen, got, n);
	if (npages != NULL)
		*npages = np;
	return out;
}
