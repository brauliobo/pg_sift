#include "core/host.h"

#include "col/f2/part/format.h"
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

SiftPartDesc *
sift_mf_read_parts_chain(Relation rel, const SiftPartitionEntry *entry, int *nparts, BlkVec *blocks, int *pages, SiftColDeltaAnchor *anchor)
{
	SiftPartDesc *out;
	int			n = 0;

	if (entry->nparts > PG_INT32_MAX ||
		(entry->nparts > SIFT_PARTLIST_CAP * SIFT_WALK_EAGER && entry->nparts / SIFT_PARTLIST_CAP >= RelationGetNumberOfBlocks(rel)))
		SIFT_CORRUPT(rel, "The directory says partition %llu has %u parts, more than its part list pages can hold.", (unsigned long long) entry->part_id, entry->nparts);
	/* check-memory: allow one huge array of part descriptors for one partition */
	out = palloc_extended(Max((Size) entry->nparts, (Size) 1) * sizeof(SiftPartDesc), MCXT_ALLOC_HUGE);
	if (anchor != NULL)
		*anchor = sift_col_delta_anchor_none();

	for (BlockNumber blk = entry->manifest_blk; blk != InvalidBlockNumber;)
	{
		Page		p = sift_mf_read_page(rel, blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, entry->manifest_gen, (uint32) entry->part_id, pages);
		SiftPartListPageData *l = PLIST(p);

		if (l->part_id != entry->part_id || l->manifest_gen != entry->manifest_gen || l->nparts == 0 || n + l->nparts > entry->nparts)
			SIFT_CORRUPT(rel, "Block %u: the part list of partition %llu holds %u parts, the directory says %u in all.", blk, (unsigned long long) entry->part_id, l->nparts, entry->nparts);
		sift_mf_decode_parts(rel, p, out + n);
		if (n == 0 && anchor != NULL)
			*anchor = partlist_anchor(rel, l, p);
		n += l->nparts;
		if (blocks != NULL)
			sift_mf_blk_add(blocks, blk);
		blk = l->next_blk;
		pfree(p);
	}
	if (n != (int) entry->nparts)
		SIFT_CORRUPT(rel, "The part list of partition %llu holds %d parts, the directory says %u.", (unsigned long long) entry->part_id, n, entry->nparts);
	*nparts = n;
	return out;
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

BlockNumber
sift_mf_write_partlist(Relation rel, uint64 part_id, uint64 gen, const SiftPartDesc *parts, int n, BlkVec *created, const SiftColDeltaAnchor *anchor)
{
	int			npages = (n + SIFT_PARTLIST_CAP - 1) / SIFT_PARTLIST_CAP;
	BlockNumber *blks,
				head;
	PGAlignedBlock img;
	SiftNewPageLog log = SIFT_NEWLOG_BEGIN(rel);

	if (n == 0)
		return InvalidBlockNumber;
	blks = palloc(npages * sizeof(BlockNumber));
	for (int p = 0; p < npages; p++)
		blks[p] = sift_mf_new_page_blk(rel, created);
	for (int p = npages - 1; p >= 0; p--)
	{
		int			from = p * SIFT_PARTLIST_CAP,
					cnt = Min(n - from, (int) SIFT_PARTLIST_CAP);
		SiftPartListPageData *l;

		sift_page_init_part(img.data, SIFT_PT_PARTLIST, gen, (uint32) part_id);
		l = PLIST(img.data);
		l->magic = SIFT_PARTLIST_MAGIC;
		l->nparts = cnt;
		l->flags = SIFT_PARTLIST_FLAG_GRANULES;
		l->next_blk = p + 1 < npages ? blks[p + 1] : InvalidBlockNumber;
		l->part_id = part_id;
		l->manifest_gen = gen;
		memcpy(l->parts, parts + from, cnt * sizeof(SiftPartDesc));
		SiftPageSetUsed(img.data, offsetof(SiftPartListPageData, parts) + cnt * sizeof(SiftPartDesc));
		if (p == 0 && anchor != NULL && sift_col_delta_anchor_has_chain(anchor))
		{
			l->flags |= SIFT_PARTLIST_FLAG_COL_DELTA;
			memcpy((char *) l->parts + cnt * sizeof(SiftPartDesc), anchor, sizeof(*anchor));
			SiftPageSetUsed(img.data, SiftPageGetUsed(img.data) + sizeof(*anchor));
		}
		sift_page_seal(img.data);
		sift_mf_log_image(&log, blks[p], img.data);
	}
	sift_newlog_end(&log);
	head = blks[0];
	pfree(blks);
	return head;
}
