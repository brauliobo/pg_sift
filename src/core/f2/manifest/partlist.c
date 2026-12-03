#include "core/host.h"

#include "col/f2/part/format.h"
#include "core/f2/manifest/int.h"
#include "core/page_io.h"

SiftPartDesc *
sift_mf_read_parts_chain(Relation rel, const SiftPartitionEntry *entry, int *nparts, BlkVec *blocks, int *pages, SiftColDeltaAnchor *anchor)
{
	/* check-memory: allow one huge array of part descriptors for one partition */
	SiftPartDesc *out;
	int			n = 0;

	if (anchor != NULL)
		*anchor = sift_col_delta_anchor_none();
	if (entry->manifest_blk != InvalidBlockNumber)
	{
		Page		first = sift_mf_read_page(rel, entry->manifest_blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, entry->manifest_gen, (uint32) entry->part_id, pages);

		if ((PLIST(first)->flags & SIFT_PARTLIST_FLAG_DELTA) != 0)
			return sift_mf_read_delta_chain(rel, entry, first, nparts, blocks, pages, anchor);
		out = palloc_extended(Max((Size) entry->nparts, (Size) 1) * sizeof(SiftPartDesc), MCXT_ALLOC_HUGE);
		for (BlockNumber blk = entry->manifest_blk; blk != InvalidBlockNumber;)
		{
			Page		p = first != NULL ? first : sift_mf_read_page(rel, blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, entry->manifest_gen, (uint32) entry->part_id, pages);
			SiftPartListPageData *l = PLIST(p);

			first = NULL;
			if (l->part_id != entry->part_id || l->manifest_gen != entry->manifest_gen || l->nparts == 0 || n + l->nparts > (int) entry->nparts)
				SIFT_CORRUPT(rel, "Block %u: the part list of partition %llu holds %u parts, the directory says %u in all.", blk, (unsigned long long) entry->part_id, l->nparts, entry->nparts);
			sift_mf_decode_parts(rel, p, out + n);
			if (n == 0 && anchor != NULL)
				*anchor = sift_mf_partlist_anchor(rel, l, p);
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
	if (entry->nparts != 0)
		SIFT_CORRUPT(rel, "The part list of partition %llu holds 0 parts, the directory says %u.", (unsigned long long) entry->part_id, entry->nparts);
	*nparts = 0;
	return palloc(sizeof(SiftPartDesc));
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
	a = sift_mf_partlist_anchor(rel, PLIST(p), p);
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
