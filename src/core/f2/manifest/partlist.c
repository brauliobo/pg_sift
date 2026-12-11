#include "core/host.h"

#include "col/f2/part/format.h"
#include "core/f2/chain_io.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/test.h"
#include "core/f2/walk.h"
#include "core/page_io.h"

typedef struct PartReadArg
{
	const SiftPartitionEntry *entry;
	SiftPartDesc *out;
	int			n;
	BlkVec	   *blocks;
	SiftColDeltaAnchor *anchor;
} PartReadArg;

#ifdef SIFT_TESTING
uint64 sift_test_manifest_partlist_reads;
#endif

void
sift_mf_decode_parts(Relation rel, Page page, SiftPartDesc *out)
{
	const SiftPartListPageData *l = PLIST(page);
	Size		stride = sift_partlist_stride(l);

	if (SiftPageGetUsed(page) < offsetof(SiftPartListPageData, parts) + l->nparts * stride)
		SIFT_CORRUPT(rel, "The part list of partition %llu is too short for its descriptors.", (unsigned long long) l->part_id);
	if (stride == sizeof(SiftPartDesc))
		memcpy(out, l->parts, l->nparts * stride);
	else
		for (int i = 0; i < l->nparts; i++)
		{
			out[i] = (SiftPartDesc) {0};
			memcpy(&out[i], (const char *) l->parts + i * stride, stride);
		}
}

static BlockNumber
partlist_page(Relation rel, BlockNumber blk, Page p, void *arg)
{
	PartReadArg *a = arg;
	SiftPartListPageData *l = PLIST(p);

	if (l->part_id != a->entry->part_id || l->manifest_gen != a->entry->manifest_gen || l->nparts == 0 || l->nparts > a->entry->nparts - a->n)
		SIFT_CORRUPT(rel, "Block %u: the part list of partition %llu holds %u parts, the directory says %u in all.", blk, (unsigned long long) a->entry->part_id, l->nparts, a->entry->nparts);
	sift_mf_decode_parts(rel, p, a->out + a->n);
	if (a->n == 0 && a->anchor != NULL)
		*a->anchor = sift_mf_partlist_anchor(rel, l, p);
	a->n += l->nparts;
	if (a->blocks != NULL)
		sift_mf_blk_add(a->blocks, blk);
	return l->next_blk;
}

SiftPartDesc *
sift_mf_read_parts(Relation rel, const SiftPartitionEntry *entry, int *nparts, BlkVec *blocks, int *pages, SiftColDeltaAnchor *anchor, int *left)
{
	PartReadArg a = {.entry = entry,.blocks = blocks,.anchor = anchor};
	SiftWalk	w = SIFT_WALK_INIT(rel, "the list of a partition");
	const Size max_per_page = (SIFT_PAGE_PAYLOAD - offsetof(SiftPartListPageData, parts)) / SIFT_PARTDESC_LEGACY_SIZE;

#ifdef SIFT_TESTING
	sift_test_manifest_partlist_reads += entry->manifest_blk != InvalidBlockNumber;
#endif
	if (entry->nparts > PG_INT32_MAX ||
		(entry->nparts > SIFT_PARTLIST_CAP * SIFT_WALK_EAGER && entry->nparts / SIFT_PARTLIST_CAP >= RelationGetNumberOfBlocks(rel)))
		SIFT_CORRUPT(rel, "The directory says partition %llu has %u parts, more than its part list pages can hold.", (unsigned long long) entry->part_id, entry->nparts);
	if (left != NULL && entry->nparts > (uint64) *left * max_per_page)
		return NULL;
	if (anchor != NULL)
		*anchor = sift_col_delta_anchor_none();
	for (BlockNumber blk = entry->manifest_blk; sift_walk_on(&w, blk);)
	{
		Page		p;

		if (left != NULL && *left == 0)
		{
			if (a.out != NULL)
				pfree(a.out);
			return NULL;
		}
		if (left != NULL)
			--*left;
		p = sift_mf_read_page(rel, blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, entry->manifest_gen, (uint32) entry->part_id, pages);
		if (a.out == NULL && (PLIST(p)->flags & SIFT_PARTLIST_FLAG_DELTA) != 0)
			return sift_mf_read_delta_chain(rel, entry, p, nparts, blocks, pages, anchor, left);
		if (a.out == NULL)
			a.out = palloc_extended((Size) Max(entry->nparts, 1) * sizeof(SiftPartDesc), MCXT_ALLOC_HUGE);
		blk = partlist_page(rel, blk, p, &a);
		pfree(p);
	}
	if (a.n != (int) entry->nparts)
		SIFT_CORRUPT(rel, "The part list of partition %llu holds %d parts, the directory says %u.", (unsigned long long) entry->part_id, a.n, entry->nparts);
	*nparts = a.n;
	return a.out != NULL ? a.out : palloc(sizeof(SiftPartDesc));
}

SiftPartDesc *
sift_mf_read_parts_chain(Relation rel, const SiftPartitionEntry *entry, int *nparts, BlkVec *blocks, int *pages, SiftColDeltaAnchor *anchor)
{
	return sift_mf_read_parts(rel, entry, nparts, blocks, pages, anchor, NULL);
}

SiftPartDesc *
sift_manifest_read_parts(Relation rel, const SiftPartitionEntry *entry, int *nparts)
{
	return sift_mf_read_parts(rel, entry, nparts, NULL, NULL, NULL, NULL);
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

	if (sift_partentry_is_tail_backed(entry))
	{
		SiftPartTailView v;

		sift_part_tail_read(rel, entry, &v);
		return v.col_delta;
	}
	if ((entry->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0)
		return sift_col_delta_anchor_none();
	if (sift_mf_anchor_get(&rel->rd_locator, entry, &a))
		return a;
	p = sift_mf_read_page(rel, entry->manifest_blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, entry->manifest_gen, (uint32) entry->part_id, NULL);
	a = sift_mf_partlist_anchor(rel, PLIST(p), p);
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
