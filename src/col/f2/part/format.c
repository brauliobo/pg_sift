/*
 * col/part_format.c - write and open an immutable part of format major 2 (col/part_format.h).
 */
#include "core/host.h"

#include "access/xact.h"

#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "col/f2/part/wide.h"
#include "col/granule/granule.h"
#include "core/dispatch.h"
#include "core/errctx.h"
#include "core/f2/bulk_io.h"
#include "core/f2/bulk_run.h"
#include "core/f2/extent.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/chain_io.h"
#include "core/f2/io_stream.h"
#include "core/maint/maint.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "col/f2/tier/tier.h"
#include "core/hash.h"
#include "core/meta_peek.h"
#include "core/page_io.h"
#include "core/sift.h"
#include "core/tempfile.h"

#define PHDR(p)		((SiftPartHeaderData *) SiftPageGetData(p))

int
sift_part_secin_cmp(const void *a, const void *b)
{
	return (int) ((const SiftSecInput *) a)->tag - (int) ((const SiftSecInput *) b)->tag;
}

/* The stream as pages: each is made from the sections that cover it (a section that has a fill is asked for its bytes, the checksum of its whole made as they go by) */
static void
write_stream(Relation rel, const SiftPartIn *in, const SiftSecInput *secs, SiftSecDirEntry *dir, int nsec, uint64 stream_bytes, const SiftExtent *ext, int next, bool pre_extended)
{
	uint64		npages = SIFT_PAYLOAD_PAGES(stream_bytes),
				g = 0;
	pg_crc32c  *crc = palloc(Max(nsec, 1) * sizeof(pg_crc32c));
	SiftPartBulkWriter *w = palloc(sizeof(*w));
	MemoryContext cx = CurrentMemoryContext;
	const uint32 holdoff = InterruptHoldoffCount;
	SiftBulkRun *run = pre_extended ? sift_bulk_run_start_fresh(rel, ext, next) : in->bulk_tail ? sift_bulk_run_begin(rel, ext, next) : NULL;

	for (int i = 0; i < nsec; i++)
		INIT_CRC32C(crc[i]);
	sift_bulk_begin(w, rel);
	PG_TRY();
	{
		if (run == NULL)
			sift_bulk_extend(rel, ext, next);
		for (int e = 0; e < next && g < npages; e++)
			for (uint32 b = 0; b < ext[e].nblocks && g < npages; b++, g++)
			{
				BlockNumber blk = ext[e].start + b;
				bool		fresh = run != NULL && sift_bulk_run_fresh(run, blk);
				Page		pg = fresh ? sift_bulk_run_page(run) : sift_bulk_page(w, blk);
				uint64		from = SIFT_PAYLOAD_BYTES(g),
							n = Min(stream_bytes - from, (uint64) SIFT_PAGE_PAYLOAD);

				sift_page_init_part(pg, SIFT_PT_DATA, in->part_gen, in->part_id);
				memset(SiftPageGetData(pg), 0, n);
				for (int i = 0; i < nsec; i++)
				{
					uint64		lo = Max(from, (uint64) dir[i].off),
								hi = Min(from + n, (uint64) dir[i].off + secs[i].len);
					char	   *to = SiftPageGetData(pg) + (lo - from);

					if (secs[i].inline_in_header || lo >= hi)
						continue;
					if (secs[i].fill == NULL)
						memcpy(to, (const char *) secs[i].data + (lo - dir[i].off), hi - lo);
					else
					{
						secs[i].fill(secs[i].fill_arg, lo - dir[i].off, hi - lo, to);
						COMP_CRC32C(crc[i], to, hi - lo);
					}
				}
				SiftPageSetUsed(pg, n);
				if (fresh)
					sift_bulk_run_write(run, blk, pg);
			}
		if (w->n > 0)
			SIFT_POINT("sift-part-stream-buffered");
		sift_bulk_end(w);
		if (run != NULL)
			sift_bulk_run_end(run);
	}
	PG_CATCH();
	{
		MemoryContextSwitchTo(cx);
		sift_bulk_abort(w, holdoff);
		pfree(w);
		if (run != NULL)
		{
			ErrorData  *err = sift_error_take(cx);

			sift_bulk_run_abort(run);
			sift_error_rethrow(err);
		}
		PG_RE_THROW();
	}
	PG_END_TRY();
	pfree(w);
	for (int i = 0; i < nsec; i++)
		if (secs[i].fill != NULL)
		{
			FIN_CRC32C(crc[i]);
			dir[i].crc32c = (secs[i].flags & SIFT_SEC_FLAG_NO_CRC) ? 0 : crc[i];
		}
	pfree(crc);
}

static bool
fits_header_page(const SiftSecInput *secs, int nsec)
{
	uint64		bytes = sizeof(SiftPartHeaderData) + nsec * sizeof(SiftSecDirEntry);

	for (int i = 0; i < nsec; i++)
		bytes += MAXALIGN(secs[i].len);
	return bytes <= SIFT_PAGE_PAYLOAD;
}

/* The sections the readers reach through sift_part_read_section or sift_part_read_section_bytes, which may sit in the header page */
static bool
sift_part_section_inlinable(uint16 tag)
{
	return tag == SEC_SCHEMA || tag == SEC_GRANULE_DIR || tag == SEC_DICTS || tag == SEC_TID_INDEX || tag == SEC_TID_OFFSETS || tag == SEC_GRANULE_TSTRIDE || tag == SEC_VARIANT_EXC || tag == SEC_WIDE_STREAMS || tag == SEC_DYN_JSONB || tag == SEC_PREAGG || tag == SEC_POINT ||
		tag == SEC_SKIP_INDEX || tag == SEC_KLL || tag == SEC_KEY_MARKS || tag == SEC_COL_STATS || tag == SEC_SCHEMA_DEFAULTS || tag == SEC_ZONES || tag == SEC_RANGE_ZONES || tag == SEC_DERIVED_LIST || tag == SEC_AGG_TOTALS || tag == SEC_LOOKUP_DEPS;
}

static int
len_cmp(const void *a, const void *b)
{
	uint64		x = (*(const SiftSecInput *const *) a)->len,
				y = (*(const SiftSecInput *const *) b)->len;

	return x < y ? -1 : x > y;
}

/* The bytes the header page keeps for the extents of the stream: a stream takes at most one extent a page, so a short one needs fewer than SIFT_INLINE_EXTENT_RESERVE */
static uint64
extent_reserve(const SiftSecInput *secs, int nsec)
{
	uint64		stream = 0;

	for (int i = 0; i < nsec; i++)
		if (!secs[i].inline_in_header)
			stream += MAXALIGN(secs[i].len);
	return Min((uint64) SIFT_INLINE_EXTENT_RESERVE, SIFT_PAYLOAD_PAGES(stream) * sizeof(SiftExtent));
}

/* STOR[STOR-COL-01]: greedy inline of the small metadata sections in SIFT_PT_PARTHDR (reclaims ~7.3 KB of header slack and a tail page per part) */
void
sift_part_inline_sections(SiftSecInput *secs, int nsec, uint64 extent_reserve_bytes)
{
	uint64		room = SIFT_PAGE_PAYLOAD - sizeof(SiftPartHeaderData) - (uint64) nsec * sizeof(SiftSecDirEntry) - extent_reserve_bytes;
	/* check-memory: allow one pointer for each section of the part */
	const SiftSecInput **cand = palloc(Max(nsec, 1) * sizeof(*cand));
	int			n = 0;

	for (int i = 0; i < nsec; i++)
	{
		if (secs[i].inline_in_header)
			room -= Min(room, (uint64) MAXALIGN(secs[i].len));
		else if (secs[i].fill == NULL && sift_part_section_inlinable(secs[i].tag))
			cand[n++] = &secs[i];
	}
	qsort(cand, n, sizeof(*cand), len_cmp);
	for (int i = 0; i < n && MAXALIGN(cand[i]->len) <= room; i++)
	{
		room -= MAXALIGN(cand[i]->len);
		((SiftSecInput *) cand[i])->inline_in_header = true;
	}
	pfree(cand);
}

static void
init_part_hdr(SiftPartHeaderData *h, const SiftPartIn *in, uint16 version, int nsec, uint64 stream_bytes,
			  uint32 ninline, uint32 total_extents, BlockNumber extlist, uint32 inline_bytes, bool inline_stream)
{
	*h = (SiftPartHeaderData) {
		.magic = SIFT_PARTHDR_MAGIC,
		.version = version,
		.nsec = (uint16) nsec,
		.flags = in->flags | (inline_stream ? SIFT_PART_FLAG_INLINE_STREAM : 0),
		.part_gen = in->part_gen,
		.part_id = in->part_id,
		.level = in->level,
		.ncols = in->ncols,
		.nrows = in->nrows,
		.stream_bytes = stream_bytes,
		.ngranules = in->ngranules,
		.granule_rows = in->granule_rows,
		.min_xid = in->min_xid,
		.max_xid = in->max_xid,
		.total_extents = total_extents,
		.ninline_extents = ninline,
		.extlist_blk = extlist,
		.secdir_off = sizeof(SiftPartHeaderData),
		.extents_off = sizeof(SiftPartHeaderData) + (uint32) nsec * sizeof(SiftSecDirEntry),
		.inline_meta_off = inline_bytes > 0 ? sizeof(SiftPartHeaderData) + (uint32) nsec * sizeof(SiftSecDirEntry) + ninline * sizeof(SiftExtent) : 0,
		.inline_meta_len = inline_bytes,
		.fmt21_flags = in->fmt21_flags,
	};
}

void
sift_part_write_header_page(Relation rel, BlockNumber hdr_blk, const SiftPartIn *in, const SiftSecInput *secs,
							SiftSecDirEntry *dir, int nsec, uint64 stream_bytes, const SiftExtent *ext,
							uint32 ninline, uint32 total_extents, BlockNumber extlist, uint32 inline_bytes,
							bool inline_stream)
{
	PGAlignedBlock img;
	Page		page = img.data;
	SiftPartHeaderData *h;
	uint32		fixed = sizeof(SiftPartHeaderData) + (uint32) nsec * sizeof(SiftSecDirEntry);
	SiftXlog	x;

	sift_page_init_part(page, SIFT_PT_PARTHDR, in->part_gen, in->part_id);
	h = PHDR(page);
	init_part_hdr(h, in, sift_part_write_version(rel, in->fmt21_flags), nsec, stream_bytes, ninline, total_extents, extlist, inline_bytes, inline_stream);
	if (ninline > 0)
		memcpy(SiftPageGetData(page) + h->extents_off, ext, (Size) ninline * sizeof(SiftExtent));
	for (int i = 0; i < nsec; i++)
	{
		if (!secs[i].inline_in_header)
			continue;
		dir[i].off += h->inline_meta_off;
		char	   *dst = SiftPageGetData(page) + dir[i].off;
		if (secs[i].fill == NULL)
			memcpy(dst, secs[i].data, secs[i].len);
		else
		{
			secs[i].fill(secs[i].fill_arg, 0, secs[i].len, dst);
			if (!(secs[i].flags & SIFT_SEC_FLAG_NO_CRC))
				dir[i].crc32c = sift_crc32c(dst, secs[i].len);
		}
	}
	memcpy(SiftPageGetData(page) + h->secdir_off, dir, (Size) nsec * sizeof(SiftSecDirEntry));
	SiftPageSetUsed(page, fixed + ninline * sizeof(SiftExtent) + inline_bytes);
	sift_page_seal(page);

	x = sift_xlog_start(rel);
	memcpy(sift_xlog_register(&x, sift_blk_new(rel, hdr_blk), GENERIC_XLOG_FULL_IMAGE), page, BLCKSZ);
	sift_xlog_done(&x);
	sift_maint_written(BLCKSZ);
}

static void
tid_envelope(const SiftPartIn *in, SiftPartDesc *d)
{
	d->tid_min = UINT64_MAX;
	d->tid_max = 0;
	for (int i = 0; i < in->nsections; i++)
	{
		const SiftTidIndexEntry *tix = in->sections[i].data;

		if (in->sections[i].tag != SEC_TID_INDEX)
			continue;
		for (uint64 g = 0; g < in->sections[i].len / sizeof(SiftTidIndexEntry); g++)
		{
			d->tid_min = Min(d->tid_min, tix[g].tid_min);
			d->tid_max = Max(d->tid_max, tix[g].tid_max);
		}
	}
}

uint16
sift_part_write_version(Relation rel, uint32 fmt21_flags)
{
	if (rel != NULL)
	{
		uint16		minor = sift_meta_resolve_minor(rel);

		if (minor >= SIFT_F2_FMT_2_3)
			return SIFT_PARTHDR_VERSION_2_3;
		if (minor >= SIFT_F2_FMT_2_1)
			return SIFT_PARTHDR_VERSION_2_1;
	}
	return fmt21_flags != 0 ? SIFT_PARTHDR_VERSION_2_1 : SIFT_PARTHDR_VERSION_2_0;
}

static SiftPartDesc
part_desc(const SiftPartIn *in, BlockNumber header_blk, uint64 nbytes, uint16 hdr_version, uint32 fmt21_flags)
{
	SiftPartDesc d = {0};
	const SiftSecInput *exc = NULL;

	d.part_gen = in->part_gen;
	d.level = in->level;
	d.flags = (uint16) in->flags;
	d.header_blk = header_blk;
	d.dv_blk = InvalidBlockNumber;
	d.col_delta_blk = InvalidBlockNumber;
	tid_envelope(in, &d);
	d.min_xid = in->min_xid;
	d.max_xid = in->max_xid;
	d.dv_max_xid = InvalidFullTransactionId;
	d.nrows = in->nrows;
	d.ngranules = in->ngranules;
	d.nbytes = nbytes;
	d.section_flags = SIFT_PART_DESC_KNOWN_SECTIONS | sift_part_desc_f21_flags(hdr_version, fmt21_flags);
	for (int i = 0; i < in->nsections; i++)
	{
		if (in->sections[i].tag == SEC_VARIANT_EXC)
			exc = &in->sections[i];
		else if (in->sections[i].tag == SEC_AGG_TOTALS)
			d.section_flags |= SIFT_PART_DESC_AGG_TOTALS;
		else if (in->sections[i].tag == SEC_UNIQUE_FILTER)
			d.section_flags |= SIFT_PART_DESC_UNIQUE_FILTER;
	}
	sift_part_desc_set_exact_mask(&d, exc != NULL ? exc->data : NULL, exc != NULL ? exc->len : 0, exc != NULL);
	return d;
}

/* The extents of a stream of npages pages: those of the preferred run first (*taken of them), then from the allocator, a bulk run of the tail when it may (*pre_extended); how many */
void
sift_part_alloc(Relation rel, const SiftPartIn *in, uint64 npages, uint64 chunk, SiftExtent *ext, volatile int *next_out, volatile int *taken, volatile bool *pre_extended)
{
	uint64		remaining = npages;
	int			next = 0;

	while (remaining > 0 && sift_part_preferred_of(rel))
	{
		uint64		want = remaining;

		next += sift_part_take_preferred(rel, &want, chunk, ext + next);
		*taken = *next_out = next;
		remaining = want;
	}
	*pre_extended = remaining > 0 && next == 0 && in->bulk_tail && sift_bulk_run_eligible(rel);
	while (remaining > 0 && *pre_extended)
	{
		uint32		want = Min(remaining, chunk);

		*pre_extended = sift_fsm_try_bulk_extent(rel, want, &ext[next]);
		if (*pre_extended)
		{
			*next_out = ++next;
			remaining -= want;
		}
	}
	if (remaining > 0)
		sift_fsm_alloc_stream_into(rel, remaining, chunk, ext, (int) (npages + 1), next_out);
}

static void
part_abandon_quiet(Relation rel, const SiftPartIn *in, const SiftExtent *ext, int n, BlockNumber extlist, int nlisted, BlockNumber hdr_blk)
{
	if (extlist == InvalidBlockNumber)
	{
		sift_fsm_release_quiet(rel, ext, n, InvalidFullTransactionId);
		if (hdr_blk != InvalidBlockNumber)
			sift_fsm_release_blocks_quiet(rel, &hdr_blk, 1);
		return;
	}
	SIFT_PG_TRY_QUIET();
	{
		BlockNumber *pages = NULL;
		int			npages = 0;
		SiftExtent *back;

		(void) sift_extlist_read(rel, extlist, in->part_gen, in->part_id, nlisted, &pages, &npages);
		back = palloc(Max(n + npages + 1, 1) * sizeof(SiftExtent));
		if (n > 0)
			memcpy(back, ext, n * sizeof(SiftExtent));
		for (int i = 0; i < npages; i++)
			back[n + i] = (SiftExtent) {pages[i], 1};
		if (hdr_blk != InvalidBlockNumber)
			back[n + npages++] = (SiftExtent) {hdr_blk, 1};
		if (n + npages > 0)
			sift_fsm_release_quiet(rel, back, n + npages, InvalidFullTransactionId);
		pfree(back);
		if (pages != NULL)
			pfree(pages);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		sift_fsm_note_orphans(&rel->rd_locator);
	}
	SIFT_PG_END_TRY_QUIET();
}

uint64
sift_part_write_cost(Relation rel, uint64 pages, uint32 ninline)
{
	const uint64 listed = pages - Min(pages, ninline);

	return sift_maint_page_write_cost(rel, 1 + pages + (listed + SIFT_EXTLIST_CAP - 1) / SIFT_EXTLIST_CAP);
}

bool
sift_part_admission_accept(Relation rel, const SiftPartAdmission *admission, uint64 bytes)
{
	if (admission->before_write != NULL)
		return admission->before_write(rel, bytes, admission->arg);
	return sift_maint_step_can_write_since(sift_f2_step_budget(), bytes, true, admission->started);
}

bool
sift_part_admit(Relation rel, SiftPartIn *in, uint64 pages, uint32 ninline)
{
	if (in->admission == NULL)
		return true;
	if (!sift_part_admission_accept(rel, in->admission, sift_part_write_cost(rel, pages, ninline)))
		return false;
	in->part_gen = sift_manifest_new_gen(rel, 1);
	return true;
}

SiftPartDesc
sift_part_write(Relation rel, const SiftPartIn *input)
{
	SiftPartIn *in = palloc(sizeof(*in));
	int			nsec = input->nsections;
	SiftSecInput *secs = palloc((Max(nsec, 1) + 2) * sizeof(SiftSecInput));
	SiftSecDirEntry *dir = palloc0((Max(nsec, 1) + 2) * sizeof(SiftSecDirEntry));
	uint64		stream_bytes = 0, npages = 0;
	uint32		inline_bytes = 0, fixed;
	bool		inline_stream, wide_mode = false;
	SiftWideMeta wmeta;
	uint32		fmt21_flags = input->fmt21_flags;
	SiftExtent *volatile ext = NULL;
	volatile bool pre_extended = false, admitted = true;
	volatile uint32 ninline = 0;
	volatile int next = 0, taken = 0;
	uint64		chunk = input->max_extent_blocks > 0 ? input->max_extent_blocks : SIFT_FSM_MAX_EXTENT;
	volatile BlockNumber extlist = InvalidBlockNumber,
				hdr_blk = InvalidBlockNumber;
	MemoryContext cx, compressed = NULL;
	uint16		hdr_ver;
	SiftPartDesc result;
	bool		lineage = false;

	*in = *input;
	memcpy(secs, in->sections, nsec * sizeof(SiftSecInput));
	hdr_ver = sift_part_write_version(rel, fmt21_flags);
	if (sift_dyn_part_build_sec(rel, in, secs, &nsec, hdr_ver))
		fmt21_flags |= SIFT_PART_F21_DYN_JSONB;
	qsort(secs, nsec, sizeof(SiftSecInput), sift_part_secin_cmp);
	if (hdr_ver >= SIFT_PARTHDR_VERSION_2_1)
	{
		compressed = sift_part_compress_sections(secs, nsec, hdr_ver >= SIFT_PARTHDR_VERSION_2_3);
		for (int i = 0; i < nsec; i++)
		{
			if (secs[i].flags & SIFT_SEC_FLAG_COMPRESSED)
				fmt21_flags |= SIFT_PART_F21_SEC_COMP;
			if (secs[i].flags & SIFT_SEC_FLAG_BLOCKED)
				fmt21_flags |= SIFT_PART_F24_BLOCKED_SEC;
		}
	}
	inline_stream = fits_header_page(secs, nsec);
	if (!inline_stream)
		sift_part_inline_sections(secs, nsec, extent_reserve(secs, nsec));
	for (int i = 0; i < nsec; i++)
	{
		if (hdr_ver < SIFT_PARTHDR_VERSION_2_1 && secs[i].tag == SEC_GRANULE_SOURCE_GENS)
			secs[i].tag = SEC_COMPACT_SOURCE_GENS;
		lineage |= secs[i].tag == SEC_GRANULE_SOURCE_GENS;
		secs[i].inline_in_header |= inline_stream;
		if (i > 0 && secs[i].tag == secs[i - 1].tag)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: section 0x%04x given twice", secs[i].tag)));
		dir[i].tag = secs[i].tag;
		dir[i].flags = secs[i].flags | (secs[i].inline_in_header ? SIFT_SEC_FLAG_INLINE : 0);
		dir[i].len = secs[i].len;
		dir[i].crc32c = (secs[i].flags & SIFT_SEC_FLAG_NO_CRC) || secs[i].fill != NULL ? 0 : sift_crc32c(secs[i].data, secs[i].len);
		if (secs[i].inline_in_header)
		{
			dir[i].off = inline_bytes;
			inline_bytes += MAXALIGN(secs[i].len);
		}
		else
		{
			stream_bytes = MAXALIGN(stream_bytes);
			dir[i].off = stream_bytes;
			stream_bytes += secs[i].len;
		}
	}
	fixed = sizeof(SiftPartHeaderData) + nsec * sizeof(SiftSecDirEntry);
	if (fixed + inline_bytes > SIFT_PAGE_PAYLOAD)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: the inline sections and the section table of a part take %u bytes, a header page holds %zu",
																		fixed + inline_bytes, (size_t) SIFT_PAGE_PAYLOAD),
						errhint("Write the larger sections as data extents, not inline.")));
	if (sift_wide_should_write(rel, in, secs, nsec, hdr_ver, inline_stream, stream_bytes) &&
		fixed + sizeof(SiftSecDirEntry) + inline_bytes + MAXALIGN(sizeof(SiftWideMeta)) <= SIFT_PAGE_PAYLOAD)
	{
		wide_mode = true;
		fmt21_flags |= SIFT_PART_F21_WIDE;
	}
	else
	{
		npages = SIFT_PAYLOAD_PAGES(stream_bytes);
		ninline = Min((SIFT_PAGE_PAYLOAD - fixed - inline_bytes) / sizeof(SiftExtent), in->inline_extent_cap >= 0 ? (uint32) in->inline_extent_cap : UINT32_MAX);
		admitted = sift_part_admit(rel, in, npages, ninline);
		if (!admitted)
		{
			if (compressed != NULL)
				MemoryContextDelete(compressed);
			pfree(secs);
			pfree(dir);
			pfree(in);
			return (SiftPartDesc) {.header_blk = InvalidBlockNumber};
		}
		ext = palloc((npages + 1) * sizeof(SiftExtent));
	}
	cx = CurrentMemoryContext;
	PG_TRY();
	{
		if (wide_mode)
		{
			admitted = sift_wide_write(rel, in, secs, dir, &nsec, &inline_bytes, stream_bytes, chunk,
									   &ext, &next, &taken, &extlist, &ninline, &wmeta);
			fixed = sizeof(SiftPartHeaderData) + nsec * sizeof(SiftSecDirEntry);
			if (admitted)
				hdr_blk = sift_fsm_alloc_meta_page(rel);
		}
		else
		{
			sift_part_alloc(rel, in, npages, chunk, ext, &next, &taken, &pre_extended);
			ninline = Min(ninline, (uint32) next);
			if ((int) ninline < next)
				extlist = sift_extlist_write(rel, in->part_gen, in->part_id, ext + ninline, next - ninline);
			hdr_blk = sift_fsm_alloc_meta_page(rel);
			if (npages > 0)
				write_stream(rel, in, secs, dir, nsec, stream_bytes, ext, next, pre_extended);
		}
		if (admitted)
		{
			SiftPartIn actual = *in;

			actual.fmt21_flags = fmt21_flags;
			sift_part_write_header_page(rel, hdr_blk, &actual, secs, dir, nsec, stream_bytes, ext, ninline, next, extlist, inline_bytes, inline_stream);
		}
	}
	PG_CATCH();
	{
		ErrorData  *e;

		MemoryContextSwitchTo(cx);
		e = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		part_abandon_quiet(rel, in, ext != NULL ? ext + taken : NULL, next - taken, extlist, next - (int) ninline, hdr_blk);
		if (taken > 0)
			sift_fsm_note_orphans(&rel->rd_locator);
		RESUME_INTERRUPTS();
		sift_error_rethrow(e);
	}
	PG_END_TRY();

	if (compressed != NULL)
		MemoryContextDelete(compressed);
	if (!admitted)
	{
		pfree(secs);
		pfree(dir);
		pfree(in);
		return (SiftPartDesc) {.header_blk = InvalidBlockNumber};
	}
	if (rel != NULL && RelationGetNumberOfBlocks(rel) > 0 && sift_meta_is_f2(rel))
	{
		uint64		add_bits = ((fmt21_flags & SIFT_PART_F21_WIDE) ? SIFT_F21_WIDE_PARTS : 0) |
			((fmt21_flags & SIFT_PART_F21_DYN_JSONB) ? SIFT_F21_DYN_JSONB : 0) |
			((fmt21_flags & SIFT_PART_F21_SEC_COMP) ? SIFT_F21_SEC_COMP : 0) |
			((fmt21_flags & SIFT_PART_F24_BLOCKED_SEC) ? SIFT_F24_BLOCKED_SECTIONS : 0) |
			((fmt21_flags & SIFT_PART_F24_COMPACT_VERS) ? SIFT_F24_COMPACT_VERS : 0) | (lineage ? SIFT_F21_GRANULE_SOURCES : 0);
		uint16		target_minor = (fmt21_flags & SIFT_PART_F24_COMPACT_VERS) ? SIFT_F2_FMT_2_4 : ((fmt21_flags & SIFT_PART_F24_BLOCKED_SEC) ? SIFT_F2_FMT_2_3 : (add_bits != 0 ? SIFT_F2_FMT_2_1 : 0));

		for (int i = 0; i < nsec; i++)
			if (secs[i].tag == SEC_PREAGG || secs[i].tag == SEC_PREAGG_ROLLUP || secs[i].tag == SEC_DERIVED_LIST)
				add_bits |= SIFT_F24_PAG2_COMPACT;
		if (add_bits != 0 && (sift_col_meta_read(rel).common.compat_flags & add_bits) != add_bits)
			sift_col_meta_upgrade_minor(rel, target_minor, add_bits);
	}

	result = part_desc(in, hdr_blk, inline_stream ? fixed + inline_bytes : stream_bytes, hdr_ver, fmt21_flags);
	if (in->write_out != NULL)
		*in->write_out = (SiftPartWriteOut) {
			.total_extents = next,
			.extlist_pages = (next - ninline + SIFT_EXTLIST_CAP - 1) / SIFT_EXTLIST_CAP,
			.data_pages = wide_mode ? SIFT_PAYLOAD_PAGES(wmeta.phys_bytes) : npages
		};
	pfree(in);
	return result;
}

static SiftPart *parse_part(Relation rel, char *payload, uint32 used, BlockNumber header_blk, uint64 part_gen, uint32 part_id, bool remote);

/* The part of in with every section inline in an image of its own, as a slot of a packed page is, and nothing written: its descriptor names no block */
SiftPart *
sift_part_in_memory(Relation rel, const SiftPartIn *in, SiftPartDesc *d)
{
	int			nsec = in->nsections;
	SiftSecInput *secs = palloc(Max(nsec, 1) * sizeof(SiftSecInput));
	SiftSecDirEntry *dir = palloc0(Max(nsec, 1) * sizeof(SiftSecDirEntry));
	uint32		fixed = sizeof(SiftPartHeaderData) + nsec * sizeof(SiftSecDirEntry),
				inline_bytes = 0;
	char	   *image;
	SiftPartHeaderData *h;

	memcpy(secs, in->sections, nsec * sizeof(SiftSecInput));
	qsort(secs, nsec, sizeof(SiftSecInput), sift_part_secin_cmp);
	for (int i = 0; i < nsec; i++)
	{
		if (secs[i].fill != NULL || (i > 0 && secs[i].tag == secs[i - 1].tag))
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: a part in memory takes its sections as they are, once each")));
		dir[i].tag = secs[i].tag;
		dir[i].flags = secs[i].flags | SIFT_SEC_FLAG_INLINE;
		dir[i].len = secs[i].len;
		dir[i].crc32c = (secs[i].flags & SIFT_SEC_FLAG_NO_CRC) ? 0 : sift_crc32c(secs[i].data, secs[i].len);
		dir[i].off = fixed + inline_bytes;
		inline_bytes += MAXALIGN(secs[i].len);
	}
	uint16		hdr_ver = sift_part_write_version(rel, in->fmt21_flags);

	image = palloc0(fixed + inline_bytes);
	h = (SiftPartHeaderData *) image;
	init_part_hdr(h, in, hdr_ver, nsec, 0, 0, 0, InvalidBlockNumber, inline_bytes, true);
	if (inline_bytes == 0)
		h->inline_meta_off = 0;
	memcpy(image + h->secdir_off, dir, nsec * sizeof(SiftSecDirEntry));
	for (int i = 0; i < nsec; i++)
		memcpy(image + dir[i].off, secs[i].data, secs[i].len);
	*d = part_desc(in, InvalidBlockNumber, fixed + inline_bytes, hdr_ver, in->fmt21_flags);
	return parse_part(rel, image, fixed + inline_bytes, InvalidBlockNumber, in->part_gen, in->part_id, false);
}

static void
read_page_into(Relation rel, BlockNumber blk, Page out)
{
	Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);

	memcpy(out, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
}

static Page
read_page_copy(Relation rel, BlockNumber blk)
{
	Page		page = palloc(BLCKSZ);

	read_page_into(rel, blk, page);
	return page;
}

/* The header at the start of payload, its table of sections and the extents of the stream, checked against the bytes in use; the payload stays in the part */
static SiftPart *
parse_part(Relation rel, char *payload, uint32 used, BlockNumber header_blk, uint64 part_gen, uint32 part_id, bool remote)
{
	SiftPart   *p = palloc0(sizeof(SiftPart));
	const SiftPartHeaderData *h = (const SiftPartHeaderData *) payload;
	uint64		pages = 0;

	if (used < sizeof(SiftPartHeaderData) || h->magic != SIFT_PARTHDR_MAGIC)
		SIFT_SEG_CORRUPT(rel, part_gen, "Block %u: the header of the part has the wrong magic.", header_blk);
	if (h->version < SIFT_PARTHDR_VERSION_2_0 || h->version > SIFT_PARTHDR_VERSION_2_3)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift index \"%s\": part %llu has header version %u, this build reads %u..%u", RelationGetRelationName(rel),
																	   (unsigned long long) part_gen, h->version, SIFT_PARTHDR_VERSION_2_0, SIFT_PARTHDR_VERSION_2_3),
						errhint("Upgrade pg_sift, or REINDEX the index with this version.")));
	if ((h->fmt21_flags & ~SIFT_PART_F21_KNOWN_MASK) != 0)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift index \"%s\": part %llu needs Format 2.1 feature bits 0x%x this build does not know",
																	   RelationGetRelationName(rel), (unsigned long long) part_gen, h->fmt21_flags & ~SIFT_PART_F21_KNOWN_MASK),
						errhint("Install the pg_sift release that wrote the index.")));
	if (h->version == SIFT_PARTHDR_VERSION_2_0 && h->fmt21_flags != 0)
		SIFT_SEG_CORRUPT(rel, part_gen, "Block %u: Format 2.0 part carries non-zero fmt21_flags 0x%x.", header_blk, h->fmt21_flags);
	if (h->part_gen != part_gen || h->part_id != part_id || h->secdir_off != sizeof(SiftPartHeaderData) ||
		h->extents_off != h->secdir_off + h->nsec * sizeof(SiftSecDirEntry) || h->ninline_extents > h->total_extents ||
		h->extents_off + h->ninline_extents * sizeof(SiftExtent) > used || !sift_range_within(h->inline_meta_off, h->inline_meta_len, used) ||
		(h->total_extents > h->ninline_extents) != (h->extlist_blk != InvalidBlockNumber) || (remote && h->total_extents != 0) ||
		(!remote && (h->fmt21_flags & SIFT_PART_F21_WIDE) != 0 && h->total_extents == 0) ||
		((h->flags & SIFT_PART_FLAG_INLINE_STREAM) && (h->total_extents != 0 || h->stream_bytes != 0)))
		SIFT_SEG_CORRUPT(rel, part_gen, "Block %u: the header of the part is inconsistent.", header_blk);

	p->hdr = *h;
	p->header_blk = header_blk;
	p->inline_payload = payload;
	p->inline_len = used;
	p->secdir = (SiftSecDirEntry *) (payload + h->secdir_off);
	for (int i = 0; i < h->nsec; i++)
	{
		const SiftSecDirEntry *s = &p->secdir[i];
		bool		inl = (s->flags & SIFT_SEC_FLAG_INLINE) != 0;

		if (i > 0 && s->tag <= p->secdir[i - 1].tag)
			SIFT_SEG_CORRUPT(rel, part_gen, "The sections of the part are not in strict tag order at 0x%04x.", s->tag);
		if (!sift_section_known(s->tag) && (s->flags & SIFT_SEC_FLAG_REQUIRED))
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift index \"%s\": part %llu has a required section 0x%04x this pg_sift does not know",
																		   RelationGetRelationName(rel), (unsigned long long) part_gen, s->tag),
							errhint("Install the pg_sift release that wrote the index.")));
		if ((s->flags & SIFT_SEC_FLAG_COMPRESSED) && (s->flags & SIFT_SEC_FLAG_BLOCKED))
			SIFT_SEG_CORRUPT(rel, part_gen, "Section 0x%04x carries conflicting compression flags.", s->tag);
		if ((s->flags & SIFT_SEC_FLAG_COMPRESSED) &&
			(!(h->fmt21_flags & SIFT_PART_F21_SEC_COMP) ||
			 (s->tag != SEC_PREAGG && s->tag != SEC_PREAGG_ROLLUP && s->tag != SEC_DERIVED_LIST &&
			  s->tag != SEC_TRANSFORM_EVENT && s->tag != SEC_TRANSFORM_CORRECTIONS)))
			SIFT_SEG_CORRUPT(rel, part_gen, "Section 0x%04x has an invalid compression flag.", s->tag);
		if ((s->flags & SIFT_SEC_FLAG_BLOCKED) &&
			(!(h->fmt21_flags & SIFT_PART_F24_BLOCKED_SEC) ||
			 (s->tag != SEC_PREAGG && s->tag != SEC_PREAGG_ROLLUP && s->tag != SEC_DERIVED_LIST)))
			SIFT_SEG_CORRUPT(rel, part_gen, "Section 0x%04x has an invalid blocked compression flag.", s->tag);
		if (inl ? (s->off < h->inline_meta_off || !sift_range_within(s->off - h->inline_meta_off, s->len, h->inline_meta_len))
			: ((h->flags & SIFT_PART_FLAG_INLINE_STREAM) || s->off % 8 != 0 || !sift_range_within(s->off, s->len, h->stream_bytes)))
			SIFT_SEG_CORRUPT(rel, part_gen, "Section 0x%04x of the part lies outside its bytes.", s->tag);
	}
	p->extents = palloc(Max(h->total_extents, 1) * sizeof(SiftExtent));
	memcpy(p->extents, payload + h->extents_off, h->ninline_extents * sizeof(SiftExtent));
	if (h->total_extents > h->ninline_extents)
	{
		SiftExtent *rest = sift_extlist_read(rel, h->extlist_blk, part_gen, part_id, h->total_extents - h->ninline_extents, &p->extlist_pages, &p->nextlist_pages);

		memcpy(p->extents + h->ninline_extents, rest, (h->total_extents - h->ninline_extents) * sizeof(SiftExtent));
	}
	p->pagestart = palloc(Max(h->total_extents, 1) * sizeof(uint64));
	for (uint32 i = 0; i < h->total_extents; i++)
	{
		p->pagestart[i] = pages;
		pages += p->extents[i].nblocks;
	}
	if (!remote && (h->fmt21_flags & SIFT_PART_F21_WIDE) != 0)
		p->wide = sift_wide_open(rel, p);
	else if (!remote && SIFT_PAYLOAD_BYTES(pages) < h->stream_bytes)
		SIFT_SEG_CORRUPT(rel, part_gen, "The extents of the part hold %llu pages, its stream needs %llu bytes.", (unsigned long long) pages, (unsigned long long) h->stream_bytes);
	return p;
}

/* The slot of the part in a packed page: the one the descriptor names (hint < 0: any) */
static SiftPart *
open_packed(Relation rel, Page page, BlockNumber blk, uint64 part_gen, uint32 part_id, int hint)
{
	const SiftPackedPageData *pp = (const SiftPackedPageData *) SiftPageGetData(page);
	uint32		used = SiftPageGetUsed(page);
	int			at = -1;
	const SiftPackedSlot *s;
	char	   *payload;
	SiftPart   *p;

	sift_page_expect(rel, page, blk, SIFT_PT_PACKED_PART, 0, 0);
	if (used < sizeof(SiftPackedPageData) || pp->magic != SIFT_PACKED_MAGIC || !sift_page_sum_ok(page) || pp->version != SIFT_PACKED_VERSION || pp->nslots == 0 ||
		pp->nslots > SIFT_PACKED_MAX_SLOTS || pp->used_end > used)
		SIFT_SEG_CORRUPT(rel, part_gen, "Block %u: the packed page has the wrong magic, version, slot count or checksum.", blk);
	for (int i = 0; i < pp->nslots && at < 0; i++)
		if ((hint < 0 || hint == i) && pp->slots[i].part_gen == part_gen)
			at = i;
	if (at < 0)
		SIFT_SEG_CORRUPT(rel, part_gen, "Block %u: the packed page has no slot for part %llu.", blk, (unsigned long long) part_gen);
	s = &pp->slots[at];
	if (s->off < sizeof(SiftPackedPageData) || s->off % MAXIMUM_ALIGNOF != 0 || (uint32) s->off + s->len > pp->used_end)
		SIFT_SEG_CORRUPT(rel, part_gen, "Block %u: slot %d of the packed page lies outside its bytes.", blk, at);
	uint32		len;

	payload = sift_pack_read(rel, s, SiftPageGetData(page) + s->off, &len);
	p = parse_part(rel, payload, len, blk, part_gen, s->part_id, false);
	if (!(p->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM))
		SIFT_SEG_CORRUPT(rel, part_gen, "Block %u: slot %d of the packed page holds a part with a data page.", blk, at);
	p->is_packed = true;
	p->pack_slot = at;
	return p;
}

static SiftPart *
open_at(Relation rel, BlockNumber header_blk, uint64 part_gen, uint32 part_id, int slot_hint)
{
	PGAlignedBlock img;
	Page		page = (Page) img.data;
	uint32		used;
	char	   *payload;

	read_page_into(rel, header_blk, page);
	if (sift_page_layout_ok(page) && SiftPageGetOpaque(page)->type == SIFT_PT_PACKED_PART)
		return open_packed(rel, page, header_blk, part_gen, part_id, slot_hint);
	if (slot_hint >= 0)
		SIFT_SEG_CORRUPT(rel, part_gen, "Block %u: the descriptor names a packed slot, the page is not a packed page.", header_blk);
	sift_page_expect(rel, page, header_blk, SIFT_PT_PARTHDR, part_gen, SIFT_PART_ID_ANY);
	if (!sift_page_sum_ok(page))
		SIFT_SEG_CORRUPT(rel, part_gen, "Block %u: the header of the part has the wrong checksum.", header_blk);
	used = SiftPageGetUsed(page);
	payload = palloc(Max(used, 1));
	memcpy(payload, SiftPageGetData(page), used);
	return parse_part(rel, payload, used, header_blk, part_gen, SiftPageGetOpaque(page)->part_id, false);
}

SiftPart *
sift_part_open(Relation rel, BlockNumber header_blk, uint64 part_gen, uint32 part_id)
{
	return open_at(rel, header_blk, part_gen, part_id, -1);
}

static SiftPart *
open_remote(Relation rel, const SiftPartDesc *d)
{
	char	   *image;
	uint32		len;
	struct SiftTierRemote *remote;
	SiftPart   *p;

	sift_tier_host_open(rel, d, &image, &len, &remote);
	p = parse_part(rel, image, len, InvalidBlockNumber, d->part_gen, remote->ref.part_id, true);
	p->remote = remote;
	return p;
}

SiftPart *
sift_part_open_desc(Relation rel, const SiftPartDesc *d, uint32 part_id)
{
	if (d->ext_flags & SIFT_PART_EXT_REMOTE)
		return open_remote(rel, d);
	return open_at(rel, d->header_blk, d->part_gen, part_id, (d->flags & SIFT_PART_FLAG_PACKED_SLOT) ? (int) SIFT_PART_PACK_SLOT(d->flags) : -1);
}

static void
add_piece(SiftExtent *ext, int *next, BlockNumber start, uint32 nblocks)
{
	if (*next > 0 && ext[*next - 1].start + ext[*next - 1].nblocks == start)
		ext[*next - 1].nblocks += nblocks;
	else
		ext[(*next)++] = (SiftExtent) {start, nblocks};
}

static void
copy_stream_page(Relation rel, SiftPartBulkWriter *w, const SiftPart *part, BlockNumber from, BlockNumber to)
{
	PGAlignedBlock img;
	Buffer		buf = sift_blk_read(rel, from, BUFFER_LOCK_SHARE);

	memcpy(img.data, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect(rel, img.data, from, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id);
	memcpy(sift_bulk_page(w, to), img.data, BLCKSZ);
}

/* The extents of the stream in its order, the pieces at and above cut being those of `to` in turn; the blocks the pieces left are added to freed */
static int
copy_stream_pieces(Relation rel, SiftPartBulkWriter *w, const SiftPart *part, BlockNumber cut, const SiftExtent *to, int nto,
				   SiftExtent *ext, SiftExtent *freed, int *nfreed)
{
	int			next = 0,
				at = 0;
	uint32		used = 0;

	for (uint32 i = 0; i < part->hdr.total_extents; i++)
	{
		SiftExtent	e = part->extents[i];
		uint64		end = (uint64) e.start + e.nblocks;
		BlockNumber moved_from = Max(e.start, cut);

		if (e.start < cut)
			add_piece(ext, &next, e.start, (uint32) (Min(end, (uint64) cut) - e.start));
		if (end <= cut)
			continue;
		freed[(*nfreed)++] = (SiftExtent) {moved_from, (uint32) (end - moved_from)};
		for (BlockNumber from = moved_from; from < end;)
		{
			uint32		take;

			SIFT_INVARIANT(at < nto, "index \"%s\": the blocks reserved for the move of part %llu hold fewer pages than the stream has above block %u", RelationGetRelationName(rel),
						   (unsigned long long) part->hdr.part_gen, cut);
			take = (uint32) Min(end - from, (uint64) to[at].nblocks - used);

			for (uint32 b = 0; b < take; b++)
				copy_stream_page(rel, w, part, from + b, to[at].start + used + b);
			add_piece(ext, &next, to[at].start + used, take);
			from += take;
			used += take;
			if (used == to[at].nblocks)
			{
				at++;
				used = 0;
			}
		}
	}
	SIFT_INVARIANT(at == nto, "index \"%s\": the blocks reserved for the move of part %llu hold more pages than the stream has above block %u", RelationGetRelationName(rel),
				   (unsigned long long) part->hdr.part_gen, cut);
	return next;
}

static int
move_stream_pieces(Relation rel, const SiftPart *part, BlockNumber cut, const SiftExtent *to, int nto, SiftExtent *ext, SiftExtent *freed, int *nfreed)
{
	SiftPartBulkWriter *w = palloc(sizeof(*w));
	MemoryContext cx = CurrentMemoryContext;
	const uint32 holdoff = InterruptHoldoffCount;
	int			next;

	sift_bulk_extend(rel, to, nto);
	sift_bulk_begin(w, rel);
	PG_TRY();
	{
		next = copy_stream_pieces(rel, w, part, cut, to, nto, ext, freed, nfreed);
		if (w->n > 0)
			SIFT_POINT("sift-part-move-buffered");
		sift_bulk_end(w);
	}
	PG_CATCH();
	{
		MemoryContextSwitchTo(cx);
		sift_bulk_abort(w, holdoff);
		pfree(w);
		PG_RE_THROW();
	}
	PG_END_TRY();
	pfree(w);
	return next;
}

/* The header page of the part with the extents ext[0..next) in place of its own: the sections it keeps inline follow the extents it holds, the rest of the list goes to a chain of its own */
static void
copy_moved_header(char *img, int p, const BlockNumber *blks, int n, void *arg)
{
	memcpy(img, arg, BLCKSZ);
}

static BlockNumber
write_moved_header(Relation rel, const SiftPart *part, const SiftExtent *ext, int next, BlockNumber *extlist, uint32 *ninline_out, SiftUncommittedGuard *guard)
{
	Page		page = read_page_copy(rel, part->header_blk);
	SiftPartHeaderData *h = PHDR(page);
	SiftSecDirEntry *dir = (SiftSecDirEntry *) (SiftPageGetData(page) + h->secdir_off);
	uint32		fixed = h->extents_off,
				old_meta = h->inline_meta_off,
				ninline = Min((uint32) ((SIFT_PAGE_PAYLOAD - fixed - h->inline_meta_len) / sizeof(SiftExtent)), (uint32) next),
				meta = h->inline_meta_len > 0 ? fixed + ninline * sizeof(SiftExtent) : 0;
	BlockNumber blk;

	*extlist = InvalidBlockNumber;
	*ninline_out = ninline;
	if (h->inline_meta_len > 0)
	{
		memmove(SiftPageGetData(page) + meta, SiftPageGetData(page) + old_meta, h->inline_meta_len);
		for (int i = 0; i < h->nsec; i++)
			if (dir[i].flags & SIFT_SEC_FLAG_INLINE)
				dir[i].off = dir[i].off - old_meta + meta;
	}
	memcpy(SiftPageGetData(page) + fixed, ext, ninline * sizeof(SiftExtent));
	if ((int) ninline < next)
		*extlist = sift_extlist_write_guarded(rel, h->part_gen, h->part_id, ext + ninline, next - ninline, guard);
	h->total_extents = next;
	h->ninline_extents = ninline;
	h->extlist_blk = *extlist;
	h->inline_meta_off = meta;
	SiftPageSetUsed(page, fixed + ninline * sizeof(SiftExtent) + h->inline_meta_len);
	sift_page_seal(page);
	blk = sift_uncommitted_guard_alloc_meta(guard, rel);
	sift_f2_pages_write(rel, &blk, 1, copy_moved_header, page);
	return blk;
}

SiftPartMove
sift_part_move_tail_guarded(Relation rel, const SiftPart *part, BlockNumber cut, const SiftExtent *to, int nto, SiftUncommittedGuard *guard)
{
	int			n = part->hdr.total_extents,
				next,
				nfreed = 0,
				nnew = 0,
				nlist = 0;
	/* check-memory: allow the extents of one part, which the size of the part bounds */
	SiftExtent *ext = palloc((2 * n + nto + 1) * sizeof(SiftExtent));
	SiftExtent *freed = palloc((n + part->nextlist_pages + 2) * sizeof(SiftExtent));
	SiftPartMove mv = {0};
	uint32		ninline;
	BlockNumber extlist,
			   *list_pages = NULL;

	Assert(!part->is_packed && part->remote == NULL);
	next = move_stream_pieces(rel, part, cut, to, nto, ext, freed, &nfreed);
	mv.header_blk = write_moved_header(rel, part, ext, next, &extlist, &ninline, guard);
	freed[nfreed++] = (SiftExtent) {part->header_blk, 1};
	for (int i = 0; i < part->nextlist_pages; i++)
		freed[nfreed++] = (SiftExtent) {part->extlist_pages[i], 1};
	if (guard == NULL)
	{
		if (extlist != InvalidBlockNumber)
			pfree(sift_extlist_read(rel, extlist, part->hdr.part_gen, part->hdr.part_id, next - (int) ninline, &list_pages, &nlist));
		mv.made = palloc((1 + nlist + nto) * sizeof(SiftExtent));
		mv.made[nnew++] = (SiftExtent) {mv.header_blk, 1};
		for (int i = 0; i < nlist; i++)
			mv.made[nnew++] = (SiftExtent) {list_pages[i], 1};
		for (int i = 0; i < nto; i++)
			mv.made[nnew++] = to[i];
		mv.nmade = nnew;
	}
	mv.freed = freed;
	mv.nfreed = nfreed;
	pfree(ext);
	return mv;
}

SiftPartMove
sift_part_move_tail(Relation rel, const SiftPart *part, BlockNumber cut, const SiftExtent *to, int nto)
{
	return sift_part_move_tail_guarded(rel, part, cut, to, nto, NULL);
}
