#include "core/host.h"

#include "col/f2/part/format.h"
#include "core/f2/fsm/fsm.h"
#include "core/hash.h"
#include "core/page_io.h"
#include "core/xlog.h"

pg_attribute_unused() static int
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
