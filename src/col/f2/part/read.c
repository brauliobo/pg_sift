/*
 * col/f2/part/read.c - the bytes of an opened part of format major 2: its sections, its pages and the ranges of its stream (col/f2/part/format.h).
 */
#include "core/limits.h"
#include "core/host.h"

#include "executor/instrument.h"
#include "pgstat.h"

#include "col/f2/part/format.h"
#include "col/f2/part/wide.h"
#include "core/f2/bulk_io.h"
#include "core/f2/extent.h"
#include "core/f2/io_stream.h"
#include "core/page_io.h"
#include "core/progress.h"

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	int			lo = 0,
				hi = part->hdr.nsec - 1;

	while (lo <= hi)
	{
		int			mid = (lo + hi) / 2;

		if (part->secdir[mid].tag == tag)
			return &part->secdir[mid];
		if (part->secdir[mid].tag < tag)
			lo = mid + 1;
		else
			hi = mid - 1;
	}
	return NULL;
}

/* The block of page p of the stream */
BlockNumber
sift_part_page_block(const SiftPart *part, uint64 page)
{
	uint32		lo = 0,
				hi;

	SIFT_INVARIANT(part->hdr.total_extents > 0, "sift: part %llu has zero extents (page %llu)",
				   (unsigned long long) part->hdr.part_gen, (unsigned long long) page);
	hi = part->hdr.total_extents - 1;
	while (lo < hi)
	{
		uint32		mid = lo + ((hi - lo + 1) >> 1);

		if (part->pagestart[mid] <= page)
			lo = mid;
		else
			hi = mid - 1;
	}
	return part->extents[lo].start + (page - part->pagestart[lo]);
}

static bool
is_inline(const SiftPart *part)
{
	return (part->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0;
}

static void
check_range(Relation rel, const SiftPart *part, uint64 off, uint64 len)
{
	uint64		limit = is_inline(part) ? part->inline_len : part->hdr.stream_bytes;

	if (!sift_range_within(off, len, limit))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A read of %llu bytes at %llu is past the %llu bytes of the stream.", (unsigned long long) len, (unsigned long long) off,
						 (unsigned long long) limit);
}

static inline SiftPartReadPage *
read_page_slot(const SiftPart *part, BlockNumber block)
{
	if (part->read_page == NULL)
		return NULL;
	return &part->read_page[block & part->read_page_mask];
}

static inline SiftPartReadPage *
read_page_find(const SiftPart *part, BlockNumber block)
{
	SiftPartReadPage *slot = read_page_slot(part, block);

	return slot != NULL && slot->part == part && slot->block == block ? slot : NULL;
}

static inline void
read_page_store(const SiftPart *part, BlockNumber block, const char *data)
{
	SiftPartReadPage *slot = read_page_slot(part, block);

	if (slot == NULL)
		return;
	slot->part = part;
	slot->block = block;
	memcpy(slot->data, data, SIFT_PAGE_PAYLOAD);
}

static const char *
read_page(Relation rel, const SiftPart *part, BlockNumber block, Buffer *buf)
{
	SiftPartReadPage *hit = read_page_find(part, block);
	const char *data;

	*buf = InvalidBuffer;
	if (hit != NULL)
		return hit->data;
	*buf = sift_blk_read(rel, block, BUFFER_LOCK_SHARE);
	sift_page_expect(rel, BufferGetPage(*buf), block, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id);
	data = SiftPageGetData(BufferGetPage(*buf));
	read_page_store(part, block, data);
	return data;
}

static void
read_in_page(Relation rel, const SiftPart *part, uint64 page, uint64 in_page, uint64 n, char *out)
{
	BlockNumber blk = sift_part_page_block(part, page);
	SiftPartReadPage *hit = read_page_find(part, blk);
	Buffer		buf;
	const char *data;

	if (hit != NULL)
	{
		memcpy(out, hit->data + in_page, n);
		return;
	}
	data = read_page(rel, part, blk, &buf);
	memcpy(out, data + in_page, n);
	if (BufferIsValid(buf))
		UnlockReleaseBuffer(buf);
}

/* len bytes of the payload at off, over more than one page, read as one stream of the part's extents */
static void
read_streamed(Relation rel, const SiftPart *part, uint64 off, uint64 len, char *out)
{
	SiftPartReadPage *hit = read_page_find(part, sift_part_page_block(part, SIFT_PAYLOAD_PAGE(off)));
	SiftExtentReadStream ios;
	Buffer		buf;

	if (hit != NULL)
	{
		uint64		in_page = SIFT_PAYLOAD_OFF(off),
					n = Min(len, SIFT_PAGE_PAYLOAD - in_page);

		memcpy(out, hit->data + in_page, n);
		out += n;
		off += n;
		len -= n;
		if (len == 0)
			return;
		if (SIFT_PAYLOAD_PAGE(off) == SIFT_PAYLOAD_PAGE(off + len - 1))
		{
			read_in_page(rel, part, SIFT_PAYLOAD_PAGE(off), SIFT_PAYLOAD_OFF(off), len, out);
			return;
		}
	}
	sift_ios_begin_range(&ios, rel, part->extents, part->pagestart, part->hdr.total_extents, SIFT_PAYLOAD_PAGE(off),
						 SIFT_PAYLOAD_PAGE(off + len - 1) + 1, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id, part->io_mode);
	while (BufferIsValid(buf = sift_ios_next(&ios, NULL)))
	{
		uint64		in_page = SIFT_PAYLOAD_OFF(off),
					n = Min(len, SIFT_PAGE_PAYLOAD - in_page);
		const char *data = SiftPageGetData(BufferGetPage(buf));

		memcpy(out, data + in_page, n);
		if (n == len)
			read_page_store(part, BufferGetBlockNumber(buf), data);
		UnlockReleaseBuffer(buf);
		out += n;
		off += n;
		len -= n;
	}
	sift_ios_end(&ios);
}

/* Raw physical read from a part's WAL-logged PG extents (used by Format 2.1 wide column-stream parts) */
void
sift_part_read_phys_bytes(Relation rel, const SiftPart *part, uint64 phys_off, uint64 len, void *dst)
{
	uint64		first;

	if (len == 0)
		return;
	first = SIFT_PAYLOAD_PAGE(phys_off);
	if (first == SIFT_PAYLOAD_PAGE(phys_off + len - 1))
		read_in_page(rel, part, first, SIFT_PAYLOAD_OFF(phys_off), len, dst);
	else
		read_streamed(rel, part, phys_off, len, dst);
}

void
sift_part_read_bytes(Relation rel, const SiftPart *part, uint64 off, uint64 len, void *dst)
{
	char	   *out = dst;
	uint64		first = SIFT_PAYLOAD_PAGE(off),
				last;

	check_range(rel, part, off, len);
	if (len == 0)
		return;
	if (part->remote != NULL)
	{
		sift_tier_host_read(rel, part->remote, off, len, dst);
		return;
	}
	if (part->wide != NULL)
	{
		sift_wide_read_bytes(rel, part, off, len, dst);
		return;
	}
	if (is_inline(part))
	{
		memcpy(dst, part->inline_payload + off, len);
		return;
	}
	last = SIFT_PAYLOAD_PAGE(off + len - 1);
	if (first == last)
	{
		read_in_page(rel, part, first, SIFT_PAYLOAD_OFF(off), len, out);
		return;
	}
	read_streamed(rel, part, off, len, out);
}

static int
byte_range_cmp(const void *a, const void *b)
{
	uint64		x = ((const SiftByteRange *) a)->off,
				y = ((const SiftByteRange *) b)->off;

	return x < y ? -1 : x > y;
}

uint32
sift_part_slice_ranges(const SiftPart *part, const SiftByteRange *sorted, int n, SiftBlockReq *reqs, SiftCopySlice *slices)
{
	uint32		nreqs = 0,
				nslices = 0;

	for (int i = 0; i < n; i++)
	{
		uint64		off = sorted[i].off,
					len = sorted[i].len;
		uint32		done = 0;

		while (len > 0)
		{
			uint64		page = SIFT_PAYLOAD_PAGE(off),
						in_page = SIFT_PAYLOAD_OFF(off),
						k = Min(len, SIFT_PAGE_PAYLOAD - in_page);

			if (nreqs == 0 || reqs[nreqs - 1].logical_page != page)
				reqs[nreqs++] = (SiftBlockReq) {.blkno = sift_part_page_block(part, page),.logical_page = (uint32) page,.slice_first = nslices};
			reqs[nreqs - 1].slice_count++;
			slices[nslices++] = (SiftCopySlice) {.page_off = (uint16) in_page,.len = (uint16) k,.dst_off = sorted[i].dst_off + done};
			off += k;
			len -= k;
			done += k;
		}
	}
	return nreqs;
}

void
sift_part_read_ranges(Relation rel, const SiftPart *part, const SiftByteRange *ranges, int n, char *dst_base, SiftIoMode mode)
{
	SiftByteRange *sorted;
	uint64		cap = 0;
	SiftBlockReq *reqs;
	SiftCopySlice *slices;
	uint32		nreqs;

	if (part->wide != NULL)
	{
		for (int i = 0; i < n; i++)
			check_range(rel, part, ranges[i].off, ranges[i].len);
		sift_wide_read_ranges(rel, part, ranges, n, dst_base, mode);
		return;
	}
	if (part->remote != NULL)
	{
		for (int i = 0; i < n; i++)
			check_range(rel, part, ranges[i].off, ranges[i].len);
		sift_tier_host_read_ranges(rel, part->remote, ranges, n, dst_base);
		return;
	}
	if (is_inline(part))
	{
		for (int i = 0; i < n; i++)
			sift_part_read_bytes(rel, part, ranges[i].off, ranges[i].len, dst_base + ranges[i].dst_off);
		return;
	}
	sorted = palloc(Max(n, 1) * sizeof(SiftByteRange));
	memcpy(sorted, ranges, n * sizeof(SiftByteRange));
	qsort(sorted, n, sizeof(SiftByteRange), byte_range_cmp);
	for (int i = 0; i < n; i++)
	{
		check_range(rel, part, sorted[i].off, sorted[i].len);
		if (sorted[i].len > 0)
			cap += SIFT_PAYLOAD_PAGE(sorted[i].off + sorted[i].len - 1) - SIFT_PAYLOAD_PAGE(sorted[i].off) + 1;
	}
	reqs = palloc(Max(cap, 1) * sizeof(SiftBlockReq));
	slices = palloc(Max(cap, 1) * sizeof(SiftCopySlice));
	nreqs = sift_part_slice_ranges(part, sorted, n, reqs, slices);
	if (nreqs == 1)
	{
		Buffer		buf;
		const char *data = read_page(rel, part, reqs[0].blkno, &buf);
		uint32		end = reqs[0].slice_first + reqs[0].slice_count;

		for (uint32 s = reqs[0].slice_first; s < end; s++)
			memcpy(dst_base + slices[s].dst_off, data + slices[s].page_off, slices[s].len);
		if (BufferIsValid(buf))
			UnlockReleaseBuffer(buf);
	}
	else if (nreqs > 1)
		sift_ios_exec_slices(rel, reqs, nreqs, slices, dst_base, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id, mode);
	pfree(sorted);
	pfree(reqs);
	pfree(slices);
}

static char *
read_stored_section(Relation rel, const SiftPart *part, const SiftSecDirEntry *s)
{
	const uint16 tag = s->tag;
	char	   *out;

	/* check-memory: allow one whole section, bounded by the part */
	out = MemoryContextAllocHuge(CurrentMemoryContext, Max(s->len, 1));
	if (s->flags & SIFT_SEC_FLAG_INLINE)
		memcpy(out, part->inline_payload + s->off, s->len);
	else
		sift_part_read_bytes(rel, part, s->off, s->len, out);
	if (!(s->flags & SIFT_SEC_FLAG_NO_CRC) && s->crc32c != sift_crc32c(out, s->len))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x of the part does not match its checksum.", tag);
	return out;
}

typedef struct SiftSecDecoded
{
	const char *data;
	uint64		len;
	SiftSecBlockDir *blk_dir;
} SiftSecDecoded;

static char *
read_compressed_section(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	if (sec->len >= SIFT_SEC_DECOMP_MAX)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Compressed section 0x%04x exceeds its size limit.", sec->tag);
	return read_stored_section(rel, part, sec);
}

static SiftSecDecoded *
decoded_slot(const SiftPart *part, const SiftSecDirEntry *sec, MemoryContext *cx_out)
{
	MemoryContext cx = GetMemoryChunkContext(part->extents);
	SiftSecDecoded *decoded = part->decoded;

	if (decoded == NULL)
		((SiftPart *) part)->decoded = decoded = MemoryContextAllocZero(cx, part->hdr.nsec * sizeof(*decoded));
	if (cx_out != NULL)
		*cx_out = cx;
	return &decoded[sec - part->secdir];
}

static SiftSecBlockDir *
blocked_dir(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	MemoryContext cx;
	SiftSecDecoded *entry = decoded_slot(part, sec, &cx);

	if (entry->blk_dir == NULL)
		entry->blk_dir = sift_part_blocked_dir_open(rel, part, sec, cx);
	return entry->blk_dir;
}

static const SiftSecDecoded *
decoded_section(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	MemoryContext cx;
	SiftSecDecoded *entry = decoded_slot(part, sec, &cx);

	if (entry->data == NULL)
	{
		if (sec->flags & SIFT_SEC_FLAG_BLOCKED)
		{
			SiftSecBlockDir *dir = entry->blk_dir != NULL ? entry->blk_dir :
				(entry->blk_dir = sift_part_blocked_dir_open(rel, part, sec, cx));

			entry->data = sift_part_blocked_decompress_all(rel, part, sec, dir, cx, &entry->len);
		}
		else
		{
			char	   *stored = read_compressed_section(rel, part, sec);

			entry->data = sift_part_decompress_section(rel, part, sec, stored, cx, &entry->len);
			pfree(stored);
		}
	}
	return entry;
}

uint64
sift_part_section_length(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	if (sec->flags & SIFT_SEC_FLAG_BLOCKED)
		return sift_part_blocked_dir_raw_len(blocked_dir(rel, part, sec));
	return sec->flags & SIFT_SEC_FLAG_COMPRESSED ? decoded_section(rel, part, sec)->len : sec->len;
}

void *
sift_part_read_section(Relation rel, const SiftPart *part, uint16 tag, uint64 *len)
{
	const SiftSecDirEntry *sec = sift_part_section(part, tag);

	if (sec == NULL)
		return NULL;
	if (sec->flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED))
	{
		const SiftSecDecoded *entry = decoded_section(rel, part, sec);

		*len = entry->len;
		return memcpy(palloc(entry->len), entry->data, entry->len);
	}
	*len = sec->len;
	return read_stored_section(rel, part, sec);
}

const void *
sift_part_view_section(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	if (sec->flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED))
		return decoded_section(rel, part, sec)->data;
	return read_stored_section(rel, part, sec);
}

void
sift_part_read_section_prefix(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 len, void *dst)
{
	if (sec->flags & SIFT_SEC_FLAG_BLOCKED)
	{
		sift_part_read_section_bytes(rel, part, sec, 0, len, dst);
		return;
	}
	if ((sec->flags & SIFT_SEC_FLAG_COMPRESSED) &&
		(part->decoded == NULL || part->decoded[sec - part->secdir].data == NULL))
	{
		char	   *stored = read_compressed_section(rel, part, sec);

		sift_part_decompress_prefix(rel, part, sec, stored, dst, len);
		pfree(stored);
	}
	else
		sift_part_read_section_bytes(rel, part, sec, 0, len, dst);
}

void
sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, void *dst)
{
	if (sec->flags & SIFT_SEC_FLAG_BLOCKED)
	{
		if (part->decoded != NULL && part->decoded[sec - part->secdir].data != NULL)
		{
			const SiftSecDecoded *entry = &part->decoded[sec - part->secdir];

			if (!sift_range_within(off, len, entry->len))
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A read of %llu bytes at %llu is past the %llu bytes of section 0x%04x.", (unsigned long long) len, (unsigned long long) off,
								 (unsigned long long) entry->len, sec->tag);
			memcpy(dst, entry->data + off, len);
			return;
		}
		sift_part_blocked_read_slice(rel, part, sec, blocked_dir(rel, part, sec), off, len, dst);
		return;
	}
	{
		const SiftSecDecoded *entry = sec->flags & SIFT_SEC_FLAG_COMPRESSED ? decoded_section(rel, part, sec) : NULL;
		const uint64 size = entry != NULL ? entry->len : sec->len;

		if (!sift_range_within(off, len, size))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A read of %llu bytes at %llu is past the %llu bytes of section 0x%04x.", (unsigned long long) len, (unsigned long long) off,
							 (unsigned long long) size, sec->tag);
		if (entry != NULL)
			memcpy(dst, entry->data + off, len);
		else if (sec->flags & SIFT_SEC_FLAG_INLINE)
			memcpy(dst, part->inline_payload + sec->off + off, len);
		else
			sift_part_read_bytes(rel, part, sec->off + off, len, dst);
	}
}

void *
sift_part_read_section_kept(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, MemoryContext cx)
{
	/* check-memory: allow a slice of one section of one part, which the caller bounds */
	void	   *kept = MemoryContextAlloc(cx, Max(len, 1));

	PG_TRY();
	{
		sift_part_read_section_bytes(rel, part, sec, off, len, kept);
	}
	PG_CATCH();
	{
		pfree(kept);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return kept;
}

SiftExtent *
sift_part_blocks(const SiftPart *part, int *n)
{
	int			total = 1 + part->nextlist_pages + part->hdr.total_extents;
	/* check-memory: allow the extents of one part, which the size of the part bounds */
	SiftExtent *out = palloc(total * sizeof(SiftExtent));
	int			k = 0;

	if (part->is_packed || part->remote != NULL)
	{
		*n = 0;
		return out;
	}
	out[k++] = (SiftExtent) {part->header_blk, 1};
	for (int i = 0; i < part->nextlist_pages; i++)
		out[k++] = (SiftExtent) {part->extlist_pages[i], 1};
	memcpy(out + k, part->extents, part->hdr.total_extents * sizeof(SiftExtent));
	*n = total;
	return out;
}
