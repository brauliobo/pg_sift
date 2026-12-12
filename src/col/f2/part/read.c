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
#include "core/shm/block_cache.h"

#define BC_MAX_SECTION_BYTES	((uint64) 1024 * 1024)

static inline void
bc_count_data_hit(Relation rel)
{
	pgstat_count_buffer_read(rel);
	pgstat_count_buffer_hit(rel);
	pgBufferUsage.shared_blks_hit++;
}

static inline bool
part_bc_eligible(Relation rel, const SiftPart *part)
{
	return !part->read_uncached && sift_shm_block_cache_enabled() && rel != NULL &&
		rel->rd_rel->relpersistence != RELPERSISTENCE_TEMP &&
		part->header_blk != InvalidBlockNumber && part->hdr.part_gen != 0 &&
		part->remote == NULL && (part->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) == 0;
}

static inline SiftShmBlockKind
section_bc_kind(uint16 tag)
{
	if (tag == SEC_ZONES || tag == SEC_RANGE_ZONES || tag == SEC_LEAF_STATS)
		return SIFT_SHM_BLK_ZONE_MAP;
	if (tag == SEC_KEY_MARKS || tag == SEC_GRANULE_DIR)
		return SIFT_SHM_BLK_MARKS;
	if (tag == SEC_DICTS)
		return SIFT_SHM_BLK_DICT;
	return SIFT_SHM_BLK_PART_HDR;
}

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

static const char *
read_page(Relation rel, const SiftPart *part, BlockNumber block, Buffer *buf)
{
	SiftPartReadPage *saved = part->read_page;
	const char *data;

	*buf = InvalidBuffer;
	if (saved != NULL && saved->part == part && saved->block == block)
		return saved->data;
	*buf = sift_blk_read(rel, block, BUFFER_LOCK_SHARE);
	sift_page_expect(rel, BufferGetPage(*buf), block, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id);
	data = SiftPageGetData(BufferGetPage(*buf));
	if (saved != NULL)
	{
		saved->part = part;
		saved->block = block;
		memcpy(saved->data, data, SIFT_PAGE_PAYLOAD);
	}
	return data;
}

static void
read_in_page(Relation rel, const SiftPart *part, uint64 page, uint64 in_page, uint64 n, char *out)
{
	BlockNumber blk = sift_part_page_block(part, page);
	SiftPartReadPage *saved = part->read_page;
	Buffer		buf;
	const char *data;

	if (saved != NULL && saved->part == part && saved->block == blk)
	{
		memcpy(out, saved->data + in_page, n);
		return;
	}
	if (part_bc_eligible(rel, part) && page <= PG_UINT32_MAX)
	{
		SiftShmBlockKey key;
		SiftShmBlockPin pin;
		char		page_copy[SIFT_PAGE_PAYLOAD];

		/* Key by immutable logical stream page, not physical blk: sift_part_move_tail relocates extents under the same part_gen. */
		sift_shm_block_key_init(&key, &rel->rd_locator, part->hdr.part_gen, (uint32) page, part->hdr.part_id, SIFT_SHM_BLK_CHUNK, 0);
		if (sift_shm_block_cache_get(&key, &pin))
		{
			if (pin.bytes == SIFT_PAGE_PAYLOAD)
			{
				memcpy(out, (const char *) pin.data + in_page, n);
				if (saved != NULL)
				{
					saved->part = part;
					saved->block = blk;
					memcpy(saved->data, pin.data, SIFT_PAGE_PAYLOAD);
				}
				sift_shm_block_cache_unpin(&pin);
				bc_count_data_hit(rel);
				return;
			}
			sift_shm_block_cache_unpin(&pin);
		}
		data = read_page(rel, part, blk, &buf);
		memcpy(out, data + in_page, n);
		if (saved == NULL)
			memcpy(page_copy, data, SIFT_PAGE_PAYLOAD);
		if (BufferIsValid(buf))
			UnlockReleaseBuffer(buf);
		(void) sift_shm_block_cache_put(&key, saved != NULL ? saved->data : page_copy,
										SIFT_PAGE_PAYLOAD, SIFT_PT_DATA, part->hdr.part_id, NULL);
		return;
	}
	data = read_page(rel, part, blk, &buf);
	memcpy(out, data + in_page, n);
	if (BufferIsValid(buf))
		UnlockReleaseBuffer(buf);
}

/* Raw physical read from a part's WAL-logged PG extents (used by Format 2.1 wide column-stream parts) */
void
sift_part_read_phys_bytes(Relation rel, const SiftPart *part, uint64 phys_off, uint64 len, void *dst)
{
	char	   *out = dst;
	uint64		first,
				last;
	SiftExtentReadStream ios;
	Buffer		buf;

	if (len == 0)
		return;
	first = SIFT_PAYLOAD_PAGE(phys_off);
	last = SIFT_PAYLOAD_PAGE(phys_off + len - 1);
	if (first == last)
	{
		read_in_page(rel, part, first, SIFT_PAYLOAD_OFF(phys_off), len, out);
		return;
	}
	sift_ios_begin_range(&ios, rel, part->extents, part->pagestart, part->hdr.total_extents, first, last + 1,
						 SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id, part->io_mode);
	while (BufferIsValid(buf = sift_ios_next(&ios, NULL)))
	{
		uint64		in_page = SIFT_PAYLOAD_OFF(phys_off),
					n = Min(len, SIFT_PAGE_PAYLOAD - in_page);

		memcpy(out, SiftPageGetData(BufferGetPage(buf)) + in_page, n);
		UnlockReleaseBuffer(buf);
		out += n;
		phys_off += n;
		len -= n;
	}
	sift_ios_end(&ios);
}

void
sift_part_read_bytes(Relation rel, const SiftPart *part, uint64 off, uint64 len, void *dst)
{
	char	   *out = dst;
	uint64		first = SIFT_PAYLOAD_PAGE(off),
				last;
	SiftExtentReadStream ios;
	Buffer		buf;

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
	if (last - first < 8 && part_bc_eligible(rel, part))
	{
		uint32		npages = (uint32) (last - first) + 1;

		for (uint32 i = 0; i < npages; i++)
		{
			uint64		in_page = SIFT_PAYLOAD_OFF(off),
						n = Min(len, SIFT_PAGE_PAYLOAD - in_page);

			read_in_page(rel, part, first + i, in_page, n, out);
			out += n;
			off += n;
			len -= n;
		}
		return;
	}
	sift_ios_begin_range(&ios, rel, part->extents, part->pagestart, part->hdr.total_extents, first, last + 1, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id, part->io_mode);
	while (BufferIsValid(buf = sift_ios_next(&ios, NULL)))
	{
		uint64		in_page = SIFT_PAYLOAD_OFF(off),
					n = Min(len, SIFT_PAGE_PAYLOAD - in_page);

		memcpy(out, SiftPageGetData(BufferGetPage(buf)) + in_page, n);
		UnlockReleaseBuffer(buf);
		out += n;
		off += n;
		len -= n;
	}
	sift_ios_end(&ios);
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
	if (part_bc_eligible(rel, part) && nreqs > 0)
	{
		uint32		nmiss = 0;

		for (uint32 r = 0; r < nreqs; r++)
		{
			SiftShmBlockKey key;
			SiftShmBlockPin pin;

			sift_shm_block_key_init(&key, &rel->rd_locator, part->hdr.part_gen, reqs[r].logical_page,
									part->hdr.part_id, SIFT_SHM_BLK_CHUNK, 0);
			if (sift_shm_block_cache_get(&key, &pin))
			{
				if (pin.bytes == SIFT_PAGE_PAYLOAD)
				{
					uint32		end = reqs[r].slice_first + reqs[r].slice_count;

					for (uint32 s = reqs[r].slice_first; s < end; s++)
						memcpy(dst_base + slices[s].dst_off, (const char *) pin.data + slices[s].page_off, slices[s].len);
					sift_shm_block_cache_unpin(&pin);
					bc_count_data_hit(rel);
					continue;
				}
				sift_shm_block_cache_unpin(&pin);
			}
			reqs[nmiss++] = reqs[r];
		}
		nreqs = nmiss;
	}
	if (nreqs == 1)
	{
		Buffer		buf;
		const char *data = read_page(rel, part, reqs[0].blkno, &buf);
		uint32		end = reqs[0].slice_first + reqs[0].slice_count;
		bool		do_put = part_bc_eligible(rel, part) && mode != SIFT_IOS_MAINT_SEQ;
		char		page_copy[SIFT_PAGE_PAYLOAD];

		for (uint32 s = reqs[0].slice_first; s < end; s++)
			memcpy(dst_base + slices[s].dst_off, data + slices[s].page_off, slices[s].len);
		if (do_put && part->read_page == NULL)
			memcpy(page_copy, data, SIFT_PAGE_PAYLOAD);
		if (BufferIsValid(buf))
			UnlockReleaseBuffer(buf);
		if (do_put)
		{
			SiftShmBlockKey key;

			sift_shm_block_key_init(&key, &rel->rd_locator, part->hdr.part_gen, reqs[0].logical_page,
									part->hdr.part_id, SIFT_SHM_BLK_CHUNK, 0);
			(void) sift_shm_block_cache_put(&key, part->read_page != NULL ? part->read_page->data : page_copy,
											SIFT_PAGE_PAYLOAD, SIFT_PT_DATA, part->hdr.part_id, NULL);
		}
	}
	else if (nreqs > 1)
	{
		if (part_bc_eligible(rel, part) && mode != SIFT_IOS_MAINT_SEQ)
		{
			SiftExtentReadStream ios;
			SiftIoBufMeta meta;
			Buffer		buf;
			char		page_copy[SIFT_PAGE_PAYLOAD];

			sift_ios_begin_reqs(&ios, rel, reqs, nreqs, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id, mode);
			while (BufferIsValid(buf = sift_ios_next(&ios, &meta)))
			{
				const SiftBlockReq *r = &reqs[meta.req_idx];
				const char *data = SiftPageGetData(BufferGetPage(buf));
				SiftShmBlockKey key;

				for (uint32 s = r->slice_first; s < r->slice_first + r->slice_count; s++)
					memcpy(dst_base + slices[s].dst_off, data + slices[s].page_off, slices[s].len);
				memcpy(page_copy, data, SIFT_PAGE_PAYLOAD);
				UnlockReleaseBuffer(buf);
				sift_shm_block_key_init(&key, &rel->rd_locator, part->hdr.part_gen, r->logical_page,
										part->hdr.part_id, SIFT_SHM_BLK_CHUNK, 0);
				(void) sift_shm_block_cache_put(&key, page_copy, SIFT_PAGE_PAYLOAD, SIFT_PT_DATA, part->hdr.part_id, NULL);
			}
			sift_ios_end(&ios);
		}
		else
			sift_ios_exec_slices(rel, reqs, nreqs, slices, dst_base, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id, mode);
	}
	pfree(sorted);
	pfree(reqs);
	pfree(slices);
}

static char *
read_stored_section(Relation rel, const SiftPart *part, const SiftSecDirEntry *s)
{
	const uint16 tag = s->tag;
	char	   *out;
	bool		use_bc;
	SiftShmBlockKey key;

	/* check-memory: allow one whole section, bounded by the part */
	out = MemoryContextAllocHuge(CurrentMemoryContext, Max(s->len, 1));
	use_bc = !(s->flags & SIFT_SEC_FLAG_INLINE) && s->len > 0 && s->len <= BC_MAX_SECTION_BYTES && part_bc_eligible(rel, part);
	if (use_bc)
	{
		SiftShmBlockPin pin;

		sift_shm_block_key_init(&key, &rel->rd_locator, part->hdr.part_gen, part->hdr.part_id,
								(uint32) tag, section_bc_kind(tag), SIFT_SHM_BLK_F_F21);
		if (sift_shm_block_cache_get(&key, &pin))
		{
			if (pin.bytes == s->len)
			{
				memcpy(out, pin.data, s->len);
				sift_shm_block_cache_unpin(&pin);
				return out;
			}
			sift_shm_block_cache_unpin(&pin);
		}
	}
	if (s->flags & SIFT_SEC_FLAG_INLINE)
		memcpy(out, part->inline_payload + s->off, s->len);
	else
		sift_part_read_bytes(rel, part, s->off, s->len, out);
	if (!(s->flags & SIFT_SEC_FLAG_NO_CRC) && s->crc32c != sift_crc32c(out, s->len))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x of the part does not match its checksum.", tag);
	if (use_bc)
		(void) sift_shm_block_cache_put(&key, out, (uint32) s->len, (uint32) tag, part->hdr.part_id, NULL);
	return out;
}

typedef struct SiftSecDecoded
{
	const char *data;
	uint64		len;
} SiftSecDecoded;

static char *
read_compressed_section(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	if (sec->len >= SIFT_SEC_DECOMP_MAX)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Compressed section 0x%04x exceeds its size limit.", sec->tag);
	return read_stored_section(rel, part, sec);
}

static const SiftSecDecoded *
decoded_section(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	MemoryContext cx = GetMemoryChunkContext(part->extents);
	SiftSecDecoded *decoded = part->decoded;
	SiftSecDecoded *entry;

	if (decoded == NULL)
		((SiftPart *) part)->decoded = decoded = MemoryContextAllocZero(cx, part->hdr.nsec * sizeof(*decoded));
	entry = &decoded[sec - part->secdir];
	if (entry->data == NULL)
	{
		char *stored = read_compressed_section(rel, part, sec);

		entry->data = sift_part_decompress_section(rel, part, sec, stored, cx, &entry->len);
		pfree(stored);
	}
	return entry;
}

uint64
sift_part_section_length(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	return sec->flags & SIFT_SEC_FLAG_COMPRESSED ? decoded_section(rel, part, sec)->len : sec->len;
}

void *
sift_part_read_section(Relation rel, const SiftPart *part, uint16 tag, uint64 *len)
{
	const SiftSecDirEntry *sec = sift_part_section(part, tag);

	if (sec == NULL)
		return NULL;
	if (sec->flags & SIFT_SEC_FLAG_COMPRESSED)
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
	if (sec->flags & SIFT_SEC_FLAG_COMPRESSED)
		return decoded_section(rel, part, sec)->data;
	return read_stored_section(rel, part, sec);
}

void
sift_part_read_section_prefix(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 len, void *dst)
{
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
