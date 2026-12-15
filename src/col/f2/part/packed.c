#include "core/host.h"
#include "common/pg_lzcompress.h"

#include "col/f2/part/format.h"
#include "core/f2/fsm/fsm.h"
#include "core/hash.h"
#include "core/page_io.h"
#include "core/xlog.h"

#define PACKED_PGLZ UINT32_C(0x50475A33)

SiftPackItem
sift_pack_item(Relation rel, const SiftPartDesc *d, uint32 part_id)
{
	const SiftPart *p = sift_part_open_desc(rel, d, part_id);
	SiftPackItem item = {.part_gen = d->part_gen, .part_id = p->hdr.part_id};

	if (!(p->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) || p->inline_len > SIFT_PACKED_SLOT_MAX_BYTES)
		return item;
	item.image = p->inline_payload;
	item.len = p->inline_len;
	if (p->hdr.version >= SIFT_PARTHDR_VERSION_2_3 && p->hdr.inline_meta_len > 0)
	{
		const uint32 off = p->hdr.inline_meta_off;
		char	   *image = palloc(PGLZ_MAX_OUTPUT(item.len));
		int32		n = pglz_compress(item.image + off, item.len - off, image + off, PGLZ_strategy_always);

		if (n > 0 && off + n < item.len)
		{
			memcpy(image, item.image, off);
			((SiftPartHeaderData *) image)->magic = PACKED_PGLZ;
			item.image = image;
			item.len = off + n;
		}
	}
	return item;
}

char *
sift_pack_read(Relation rel, const SiftPackedSlot *slot, const char *bytes, uint32 *len)
{
	const SiftPartHeaderData *h = (const SiftPartHeaderData *) bytes;
	char	   *raw;

	if (slot->len < sizeof(*h) || h->magic != PACKED_PGLZ)
	{
		*len = slot->len;
		return memcpy(palloc(*len), bytes, *len);
	}
	if (h->inline_meta_off < sizeof(*h) || h->inline_meta_off >= slot->len ||
		(uint64) h->inline_meta_off + h->inline_meta_len > SIFT_PACKED_SLOT_MAX_BYTES)
		SIFT_SEG_CORRUPT(rel, slot->part_gen, "Invalid compressed slot bounds.");
	*len = h->inline_meta_off + h->inline_meta_len;
	raw = memcpy(palloc(*len), bytes, h->inline_meta_off);
	((SiftPartHeaderData *) raw)->magic = SIFT_PARTHDR_MAGIC;
	if (pglz_decompress(bytes + h->inline_meta_off, slot->len - h->inline_meta_off,
						raw + h->inline_meta_off, h->inline_meta_len, true) != (int32) h->inline_meta_len)
		SIFT_SEG_CORRUPT(rel, slot->part_gen, "Invalid compressed packed image.");
	return raw;
}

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
		const SiftPartHeaderData *h = (const SiftPartHeaderData *) items[i].image;

		if (items[i].len >= sizeof(*h))
			sift_part_publish_caps(rel, h->version, h->fmt21_flags, 0);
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
