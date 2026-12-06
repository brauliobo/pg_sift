#include "core/host.h"

#include "col/f2/part/format.h"
#include "core/f2/chain_io.h"
#include "core/f2/manifest/int.h"
#include "core/f2/walk.h"
#include "core/page_io.h"

/* The anchor the first page of a list keeps behind its parts: none when the page does not say it has one */
static SiftColDeltaAnchor
partlist_anchor(Relation rel, const SiftPartListPageData *l, const char *page)
{
	SiftColDeltaAnchor a = sift_col_delta_anchor_none();
	uint32		at = offsetof(SiftPartListPageData, parts) + l->nparts * sift_partlist_stride(l);

	if ((l->flags & SIFT_PARTLIST_FLAG_COL_DELTA) == 0)
		return a;
	if (SiftPageGetUsed(page) < at + sizeof(a))
		SIFT_CORRUPT(rel, "The part list of partition %llu says it has a column delta anchor and is too short to hold it.", (unsigned long long) l->part_id);
	memcpy(&a, SiftPageGetData(page) + at, sizeof(a));
	if (!sift_col_delta_anchor_sane(&a))
		SIFT_CORRUPT(rel, "The column delta anchor of partition %llu is not one of this format.", (unsigned long long) l->part_id);
	return a;
}

typedef struct PartReadArg
{
	const SiftPartitionEntry *entry;
	SiftPartDesc *out;
	int			n;
	BlkVec	   *blocks;
	SiftColDeltaAnchor *anchor;
} PartReadArg;

static BlockNumber
partlist_page(Relation rel, BlockNumber blk, Page p, void *arg)
{
	PartReadArg *a = arg;
	SiftPartListPageData *l = PLIST(p);

	if (l->part_id != a->entry->part_id || l->manifest_gen != a->entry->manifest_gen || l->nparts == 0 || l->nparts > a->entry->nparts - a->n)
		SIFT_CORRUPT(rel, "Block %u: the part list of partition %llu holds %u parts, the directory says %u in all.", blk, (unsigned long long) a->entry->part_id, l->nparts, a->entry->nparts);
	sift_mf_decode_parts(rel, p, a->out + a->n);
	if (a->n == 0 && a->anchor != NULL)
		*a->anchor = partlist_anchor(rel, l, p);
	a->n += l->nparts;
	if (a->blocks != NULL)
		sift_mf_blk_add(a->blocks, blk);
	return l->next_blk;
}

SiftPartDesc *
sift_mf_read_parts_chain(Relation rel, const SiftPartitionEntry *entry, int *nparts, BlkVec *blocks, int *pages, SiftColDeltaAnchor *anchor)
{
	PartReadArg a = {.entry = entry,.blocks = blocks,.anchor = anchor};

	if (entry->nparts > PG_INT32_MAX ||
		(entry->nparts > SIFT_PARTLIST_CAP * SIFT_WALK_EAGER && entry->nparts / SIFT_PARTLIST_CAP >= RelationGetNumberOfBlocks(rel)))
		SIFT_CORRUPT(rel, "The directory says partition %llu has %u parts, more than its part list pages can hold.", (unsigned long long) entry->part_id, entry->nparts);
	/* check-memory: allow one huge array of part descriptors for one partition */
	a.out = palloc_extended(Max((Size) entry->nparts, (Size) 1) * sizeof(SiftPartDesc), MCXT_ALLOC_HUGE);
	if (anchor != NULL)
		*anchor = sift_col_delta_anchor_none();
	sift_f2_chain_read(rel, entry->manifest_blk, &(SiftChainReadSpec) {
		.what = "the part list of a partition",.type = SIFT_PT_PARTLIST,.magic = SIFT_PARTLIST_MAGIC,
		.gen = entry->manifest_gen,.part_id = (uint32) entry->part_id,.pages = pages,.on_page = partlist_page,.arg = &a
	});
	if (a.n != (int) entry->nparts)
		SIFT_CORRUPT(rel, "The part list of partition %llu holds %d parts, the directory says %u.", (unsigned long long) entry->part_id, a.n, entry->nparts);
	*nparts = a.n;
	return a.out;
}

SiftPartDesc *
sift_manifest_read_parts(Relation rel, const SiftPartitionEntry *entry, int *nparts)
{
	return sift_mf_read_parts_chain(rel, entry, nparts, NULL, NULL, NULL);
}

void
sift_manifest_anchor_forget(void)
{
	while (sift_mf_anchor_evict())
		;
}

SiftColDeltaAnchor
sift_manifest_read_col_delta(Relation rel, const SiftPartitionEntry *entry)
{
	Page		p;
	SiftColDeltaAnchor a;

	if ((entry->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0)
		return sift_col_delta_anchor_none();
	if (sift_mf_anchor_get(&rel->rd_locator, entry, &a))
		return a;
	p = sift_mf_read_page(rel, entry->manifest_blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, entry->manifest_gen, (uint32) entry->part_id, NULL);
	a = partlist_anchor(rel, PLIST(p), p);
	pfree(p);
	sift_mf_anchor_put(&rel->rd_locator, entry, a);
	return a;
}

typedef struct PartListArg
{
	uint64		part_id;
	uint64		gen;
	const SiftPartDesc *parts;
	const SiftColDeltaAnchor *anchor;
} PartListArg;

static void
partlist_fill(char *img, int from, int cnt, BlockNumber next, void *arg)
{
	const PartListArg *a = arg;
	SiftPartListPageData *l;

	sift_page_init_part(img, SIFT_PT_PARTLIST, a->gen, (uint32) a->part_id);
	l = PLIST(img);
	l->magic = SIFT_PARTLIST_MAGIC;
	l->nparts = cnt;
	l->flags = SIFT_PARTLIST_FLAG_GRANULES;
	l->next_blk = next;
	l->part_id = a->part_id;
	l->manifest_gen = a->gen;
	memcpy(l->parts, a->parts + from, cnt * sizeof(SiftPartDesc));
	SiftPageSetUsed(img, offsetof(SiftPartListPageData, parts) + cnt * sizeof(SiftPartDesc));
	if (from == 0 && a->anchor != NULL && sift_col_delta_anchor_has_chain(a->anchor))
	{
		l->flags |= SIFT_PARTLIST_FLAG_COL_DELTA;
		memcpy((char *) l->parts + cnt * sizeof(SiftPartDesc), a->anchor, sizeof(*a->anchor));
		SiftPageSetUsed(img, SiftPageGetUsed(img) + sizeof(*a->anchor));
	}
	sift_page_seal(img);
}

BlockNumber
sift_mf_write_partlist(Relation rel, uint64 part_id, uint64 gen, const SiftPartDesc *parts, int n, BlkVec *created, const SiftColDeltaAnchor *anchor)
{
	PartListArg a = {part_id, gen, parts, anchor};

	return sift_f2_chain_write(rel, &(SiftChainSpec) {n, SIFT_PARTLIST_CAP, sift_mf_chain_blk, created, partlist_fill, &a});
}
