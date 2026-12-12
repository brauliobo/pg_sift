/*
 * core/stream.c - what every store does the same way (core/f1/store/store.h): the page layout of its pages and the padding of its byte
 * streams, on top of PageInit, sift_sw_tell and sift_sw_write.
 */
#include "core/host.h"

#include "core/f1/store/store.h"

/* The header page of a segment: the fixed part of h, its n extents and the extra bytes after them; the block it went to */
BlockNumber
sift_wt_write_seghdr(SiftWriteTarget *wt, const SiftSegHeaderData *h, const SiftExtent *ext, uint32 n, const void *extra, uint32 extralen)
{
	PGIOAlignedBlock page;
	SiftSegHeaderData *hdr = (SiftSegHeaderData *) SiftPageGetData(page.data);
	uint64		used = offsetof(SiftSegHeaderData, extents) + (uint64) n * sizeof(SiftExtent) + extralen;

	if (used > SIFT_PAGE_PAYLOAD)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: the header page of a segment would take %llu bytes, its page holds %zu", (unsigned long long) used, (size_t) SIFT_PAGE_PAYLOAD),
						errdetail("%u extents and %u bytes after them.", n, extralen)));
	sift_page_init(page.data, SIFT_PT_SEGHEADER, h->gen);
	memcpy(hdr, h, offsetof(SiftSegHeaderData, extents));
	hdr->nextents = n;
	memcpy(hdr->extents, ext, n * sizeof(SiftExtent));
	if (extralen > 0)
		memcpy((char *) hdr->extents + n * sizeof(SiftExtent), extra, extralen);
	SiftPageSetUsed(page.data, used);
	return sift_wt_write_page(wt, page.data);
}

/*
 * The state of the page is a function of the stream position alone: a page holds SIFT_PAGE_PAYLOAD bytes from
 * SIFT_PAGE_DATA_OFFSET, and a full page (or none yet) is the same as an empty one for the next byte. When the padding would
 * reach the end of the page the next byte lands on the unaligned start of the next one: that page is filled first and the
 * padding repeated.
 */
void
sift_sw_align(SiftStreamWriter *sw, size_t align)
{
	static const char zeros[SIFT_SIMD_ALIGN];

	SIFT_INVARIANT(align != 0 && (align & (align - 1)) == 0 && align <= SIFT_SIMD_ALIGN, "sift: invalid stream alignment %zu", align);
	for (;;)
	{
		size_t		used = SIFT_PAYLOAD_OFF(sift_sw_tell(sw));
		size_t		room = SIFT_PAGE_PAYLOAD - used;
		size_t		pad = (size_t) -(SIFT_PAGE_DATA_OFFSET + used) & (align - 1);

		if (pad < room)
		{
			sift_sw_write(sw, zeros, pad);
			return;
		}
		sift_sw_write(sw, zeros, room);
	}
}

#define SPOOL_CHUNK		65536

void
sift_sw_write_file(SiftStreamWriter *sw, BufFile *file, uint64 len)
{
	char	   *buf = palloc(SPOOL_CHUNK);

	SIFT_INVARIANT(BufFileSeek(file, 0, 0, SEEK_SET) == 0, "sift: could not rewind a spool file");
	for (uint64 n; len > 0; len -= n)
	{
		n = Min(len, SPOOL_CHUNK);
		BufFileReadExact(file, buf, n);
		sift_sw_write(sw, buf, n);
	}
	pfree(buf);
}

void
sift_sw_write_spool(SiftStreamWriter *sw, SiftSpool *sp)
{
	uint64		len = sift_spool_len(sp);
	char	   *buf = palloc(Min(len, SPOOL_CHUNK));

	sift_spool_rewind(sp);
	for (uint64 n; len > 0; len -= n)
	{
		n = Min(len, SPOOL_CHUNK);
		sift_spool_read(sp, buf, n);
		sift_sw_write(sw, buf, n);
	}
	pfree(buf);
	sift_spool_close(sp);
}

void
sift_sw_write_spool32(SiftStreamWriter *sw, SiftSpool *sp)
{
	uint64		wide[256];
	uint32		narrow[lengthof(wide)];

	sift_spool_rewind(sp);
	for (uint64 left = sift_spool_len(sp) / sizeof(uint64), k; left > 0; left -= k)
	{
		k = Min(left, lengthof(wide));
		sift_spool_read(sp, wide, k * sizeof(uint64));
		for (uint32 i = 0; i < k; i++)
			narrow[i] = (uint32) wide[i];
		sift_sw_write(sw, narrow, k * sizeof(uint32));
	}
	sift_spool_close(sp);
}
