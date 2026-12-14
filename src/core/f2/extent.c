/*
 * core/extent.c - the indirect extent list of a part (core/extent.h).
 */
#include "core/host.h"

#include "core/f2/chain_io.h"
#include "core/f2/extent.h"
#include "core/f2/fsm/release_guard.h"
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
	return sift_uncommitted_guard_alloc_meta(arg, rel);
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
sift_extlist_write_guarded(Relation rel, uint64 part_gen, uint32 part_id, const SiftExtent *ext, int n, SiftUncommittedGuard *guard)
{
	ExtListArg	a = {part_gen, part_id, ext};

	return sift_f2_chain_write(rel, &(SiftChainSpec) {n, SIFT_EXTLIST_CAP, meta_page, guard, extlist_fill, &a});
}

BlockNumber
sift_extlist_write(Relation rel, uint64 part_gen, uint32 part_id, const SiftExtent *ext, int n)
{
	return sift_extlist_write_guarded(rel, part_gen, part_id, ext, n, NULL);
}

typedef struct ExtReadArg
{
	uint64		part_gen;
	int			n;
	int			got;
	int			np;
	SiftExtent *out;
	BlockNumber *pages;
} ExtReadArg;

static BlockNumber
extlist_page(Relation rel, BlockNumber blk, Page page, void *arg)
{
	ExtReadArg *a = arg;
	SiftExtentListPageData *l = EXTL(page);

	if (l->part_gen != a->part_gen || l->nentries == 0 ||
		l->nentries > SIFT_EXTLIST_CAP || a->got + l->nentries > a->n)
		SIFT_CORRUPT(rel, "Block %u: the extent list of part %llu is damaged.", blk, (unsigned long long) a->part_gen);
	memcpy(a->out + a->got, (const char *) l + offsetof(SiftExtentListPageData, ext), l->nentries * sizeof(SiftExtent));
	a->got += l->nentries;
	if (a->pages != NULL)
		a->pages[a->np] = blk;
	a->np++;
	return l->next_blk;
}

SiftExtent *
sift_extlist_read(Relation rel, BlockNumber head, uint64 part_gen, uint32 part_id, int n, BlockNumber **pages, int *npages)
{
	ExtReadArg	a = {.part_gen = part_gen,.n = n};

	if (n < 0 || !AllocSizeIsValid((Size) Max(n, 1) * sizeof(SiftExtent)))
		SIFT_CORRUPT(rel, "The part %llu names %d extents, more than one allocation holds.", (unsigned long long) part_gen, n);
	a.out = palloc(Max(n, 1) * sizeof(SiftExtent));
	if (pages != NULL)
		a.pages = *pages = palloc(Max(n, 1) * sizeof(BlockNumber));
	sift_f2_chain_read(rel, head, &(SiftChainReadSpec) {
		.what = "the extent list of a part",.type = SIFT_PT_EXTLIST,.magic = SIFT_EXTLIST_MAGIC,
		.gen = part_gen,.part_id = part_id,.on_page = extlist_page,.arg = &a
	});
	if (a.got != n)
		SIFT_CORRUPT(rel, "The extent list of part %llu holds %d extents, its header says %d.", (unsigned long long) part_gen, a.got, n);
	if (npages != NULL)
		*npages = a.np;
	return a.out;
}
