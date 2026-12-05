/*
 * col/f2/build/stream_finish.c - atomic 8 MiB extent page emission and
 * streaming part header/tail finalization for F2 cold part builds.
 *
 * check-memory: allow-allocs bounded by one partition's granule directory and extent list
 */
#include "postgres.h"

#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "core/sift.h"
#include "utils/memutils.h"

#include "col/f2/build/stream_int.h"
#include "core/f2/fsm/fsm.h"
#include "core/page_io.h"

void
sift_stream_emit_page(SiftPartStreamWriter *w, const char *payload, uint32 used, bool finishing, uint64 remaining_pages)
{
	BlockNumber blk;
	Page		pg;

	if (w->cur_ext_blk == w->cur_ext.nblocks)
	{
		uint32		want;

		if (w->bulk_run != NULL)
		{
			sift_bulk_run_end(w->bulk_run);
			w->bulk_run = NULL;
		}
		if (finishing)
			want = (uint32) Min((uint64) SIFT_STREAM_EXTENT_BLKS, Max(remaining_pages, UINT64CONST(1)));
		else
		{
			uint64		rem_est = w->est_pages > w->pages_written ? w->est_pages - w->pages_written : 64;

			want = (uint32) Min((uint64) SIFT_STREAM_EXTENT_BLKS, Max(rem_est, UINT64CONST(64)));
		}
		if (w->nextents == w->ext_cap)
		{
			w->ext_cap = Max(16, w->ext_cap * 2);
			w->extents = w->extents ? repalloc(w->extents, (Size) w->ext_cap * sizeof(SiftExtent))
				: palloc((Size) w->ext_cap * sizeof(SiftExtent));
		}
		sift_fsm_alloc_bulk_extent(w->rel, want, &w->cur_ext, &w->bulk_run);
		w->cur_ext_blk = 0;
		w->extents[w->nextents++] = w->cur_ext;
		if (w->bulk_run == NULL)
		{
			if (!w->fallback_open)
			{
				sift_bulk_begin(&w->fallback_w, w->rel);
				w->fallback_open = true;
			}
			sift_bulk_extend(w->rel, &w->cur_ext, 1);
		}
	}
	blk = w->cur_ext.start + w->cur_ext_blk++;
	pg = w->bulk_run != NULL ? sift_bulk_run_page(w->bulk_run) : sift_bulk_page(&w->fallback_w, blk);
	sift_page_init_part(pg, SIFT_PT_DATA, w->part_gen, w->part_id);
	memcpy(SiftPageGetData(pg), payload, used);
	if (used < SIFT_PAGE_PAYLOAD)
		memset(SiftPageGetData(pg) + used, 0, SIFT_PAGE_PAYLOAD - used);
	SiftPageSetUsed(pg, used);
	if (w->bulk_run != NULL)
		sift_bulk_run_write(w->bulk_run, blk, pg);
	w->pages_written++;
}

void
sift_stream_write_bytes(SiftPartStreamWriter *w, const void *data, uint64 len, bool finishing, uint64 tail_pages)
{
	uint64		pos = 0;
	uint64		rem;

	sift_part_buf_append(&w->stream_buf, data, len);
	w->stream_off += len;
	if (!w->streaming_started && w->stream_buf.len >= SIFT_STREAM_STAGE_BYTES)
		w->streaming_started = true;
	if (!w->streaming_started)
		return;
	while (w->stream_buf.len - pos >= SIFT_PAGE_PAYLOAD)
	{
		uint64		avail = w->stream_buf.len - pos;
		uint64		rem_pages = finishing ? SIFT_PAYLOAD_PAGES(avail) + tail_pages : 64;

		sift_stream_emit_page(w, w->stream_buf.data + pos, SIFT_PAGE_PAYLOAD, finishing, rem_pages);
		pos += SIFT_PAGE_PAYLOAD;
	}
	rem = w->stream_buf.len - pos;
	if (pos > 0 && rem > 0)
		memmove(w->stream_buf.data, w->stream_buf.data + pos, rem);
	w->stream_buf.len = rem;
}

void
sift_stream_pad8(SiftPartStreamWriter *w, bool finishing, uint64 tail_pages)
{
	static const char zeros[8] = {0};
	uint32		pad = (8 - (uint32) (w->stream_off & 7)) & 7;

	if (pad > 0)
		sift_stream_write_bytes(w, zeros, pad, finishing, tail_pages);
}

/* An array of old bytes grown to new, the new bytes zeroed; past MaxAllocSize for a part of very many granules */
static void *
grow_huge(void *p, Size old, Size new)
{
	/* check-memory: allow the per-granule arrays of one streamed part */
	char	   *q = p != NULL ? repalloc_huge(p, new) : MemoryContextAllocHuge(CurrentMemoryContext, new);

	memset(q + old, 0, new - old);
	return q;
}

void
sift_stream_ensure_gran_arrays(SiftPartStreamWriter *w, uint32 g)
{
	int			nc = w->f->ncols;

	if (g < w->gcap)
		return;
	{
		uint32		old_cap = w->gcap;
		uint32		new_cap = (uint32) Min((uint64) PG_UINT32_MAX, Max((uint64) g + 1, Max((uint64) 64, (uint64) old_cap * 2)));

		w->dir = grow_huge(w->dir, (Size) old_cap * sizeof(SiftGranuleDesc), (Size) new_cap * sizeof(SiftGranuleDesc));
		w->tix = grow_huge(w->tix, (Size) old_cap * sizeof(SiftTidIndexEntry), (Size) new_cap * sizeof(SiftTidIndexEntry));
		w->tid_end = grow_huge(w->tid_end, (Size) old_cap * sizeof(uint32), (Size) new_cap * sizeof(uint32));
		w->zones = grow_huge(w->zones, sift_part_zones_bytes(nc, old_cap), sift_part_zones_bytes(nc, new_cap));
		w->tstride_off = grow_huge(w->tstride_off, old_cap == 0 ? 0 : ((Size) old_cap + 1) * sizeof(uint32), ((Size) new_cap + 1) * sizeof(uint32));
		w->gcap = new_cap;
	}
}

/* The zones of the part in the (column, granule) order of SEC_ZONES; w->zones stays in the (granule, column) order it is written in */
static SiftZone *
zones_by_column(const SiftPartStreamWriter *w, int nc)
{
	/* check-memory: allow the zones of one streamed part */
	SiftZone   *out = MemoryContextAllocHuge(CurrentMemoryContext, sift_part_zones_bytes(nc, w->ngranules));

	for (uint32 g = 0; g < w->ngranules; g++)
		for (int c = 0; c < nc; c++)
			out[(Size) c * w->ngranules + g] = w->zones[(Size) g * nc + c];
	return out;
}

static int
secin_cmp(const void *a, const void *b)
{
	return (int) ((const SiftSecInput *) a)->tag - (int) ((const SiftSecInput *) b)->tag;
}

static int
sec_len_cmp(const void *a, const void *b)
{
	uint64		x = (*(const SiftSecInput *const *) a)->len,
				y = (*(const SiftSecInput *const *) b)->len;

	return x < y ? -1 : x > y;
}

static bool
stream_inlinable(uint16 tag)
{
	return tag == SEC_SCHEMA || tag == SEC_GRANULE_DIR || tag == SEC_DICTS || tag == SEC_TID_INDEX || tag == SEC_TID_OFFSETS ||
		tag == SEC_GRANULE_TSTRIDE || tag == SEC_VARIANT_EXC || tag == SEC_PREAGG || tag == SEC_POINT ||
		tag == SEC_SKIP_INDEX || tag == SEC_KLL || tag == SEC_KEY_MARKS || tag == SEC_COL_STATS ||
		tag == SEC_SCHEMA_DEFAULTS || tag == SEC_ZONES || tag == SEC_RANGE_ZONES;
}

SiftPartDesc
sift_part_stream_finish(SiftPartStreamWriter *w, const SiftPendDelRec **ended_out, int *nended_out)
{
	MemoryContext old = MemoryContextSwitchTo(w->cx);
	SiftSecInput secs[22];
	SiftSecDirEntry dir[21] = {{0}};
	int			nsec = 0;
	const SiftPartSpec *spec = &w->f->spec;
	int			nc = w->f->ncols;
	int			npromo = w->shared != NULL ? w->shared->npromo : 0;
	StringInfoData schema,
				pointsec;
	SiftPartBuf skipsec = {0};
	void	   *marks = NULL,
			   *statsec = NULL,
			   *pa_sec = NULL;
	uint64		marks_len = 0,
				stats_len = 0,
				pa_len = 0,
				dict_len = (w->shared != NULL && w->shared->has_dictsec) ? w->shared->dictsec.len : 0;
	bool		stats_in;
	SiftAuxBudget aux;
	SiftPartDesc d = {0};
	uint32		part_flags;

	sift_stream_flush_granule(w);
	if (ended_out != NULL)
		*ended_out = w->ended;
	if (nended_out != NULL)
		*nended_out = w->nended;

	/* Build schema section */
	initStringInfo(&schema);
	{
		bool		has_defaults = spec->defaults_len > 0;
		uint16		hdr[2] = {(uint16) nc, (uint16) (spec->nsort | (npromo > 0 ? SIFT_SCHEMA_EXT_PROMO : 0) |
														 (spec->ncol_ids > 0 ? SIFT_SCHEMA_EXT_ATTNUM : 0) |
														 (has_defaults ? SIFT_SCHEMA_EXT_DEFAULTS : 0))};

		appendBinaryStringInfo(&schema, (const char *) hdr, 4);
		for (int c = 0; c < nc; c++)
			appendStringInfoChar(&schema, (char) w->f->kinds[c]);
		while (schema.len % 2 != 0)
			appendStringInfoChar(&schema, '\0');
		appendBinaryStringInfo(&schema, (const char *) spec->sort_cols, spec->nsort * (int) sizeof(uint16));
		for (int k = 0; k < spec->nsort; k++)
			appendStringInfoChar(&schema, (char) spec->sort_flags[k]);
		if (npromo > 0)
		{
			uint16		cnt = (uint16) npromo;

			while (schema.len % 8 != 0)
				appendStringInfoChar(&schema, '\0');
			appendBinaryStringInfo(&schema, (const char *) &cnt, 2);
			while (schema.len % 8 != 0)
				appendStringInfoChar(&schema, '\0');
			for (int c = 0; c < nc; c++)
				if (w->shared->promos[c].kind != SIFT_PROMO_NONE)
					appendBinaryStringInfo(&schema, (const char *) &w->shared->promos[c], sizeof(SiftColPromo));
		}
		if (spec->ncol_ids > 0)
		{
			while (schema.len % 8 != 0)
				appendStringInfoChar(&schema, '\0');
			appendBinaryStringInfo(&schema, (const char *) spec->col_ids, spec->ncol_ids * (int) sizeof(SiftPartColIdentity));
		}
		if (has_defaults)
		{
			uint64		stamp = spec->defaults_stamp;

			while (schema.len % 8 != 0)
				appendStringInfoChar(&schema, '\0');
			appendBinaryStringInfo(&schema, (const char *) &stamp, sizeof(stamp));
		}
	}
	sift_part_add_section(secs, &nsec, SEC_SCHEMA, SIFT_SEC_FLAG_REQUIRED, schema.data, (uint64) schema.len, false);
	if (spec->defaults_len > 0)
		sift_part_add_section(secs, &nsec, SEC_SCHEMA_DEFAULTS, 0, spec->defaults, spec->defaults_len, false);
	sift_part_add_section(secs, &nsec, SEC_GRANULE_DIR, SIFT_SEC_FLAG_REQUIRED, w->dir, (uint64) w->ngranules * sizeof(SiftGranuleDesc), false);
	sift_part_add_section(secs, &nsec, SEC_GRANULES, SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_NO_CRC,
						  w->streaming_started ? NULL : w->stream_buf.data, w->gdata_bytes, false);
	if (dict_len > 0)
		sift_part_add_section(secs, &nsec, SEC_DICTS, SIFT_SEC_FLAG_REQUIRED, w->shared->dictsec.data, dict_len, false);
	if (w->vers.len > 0)
		sift_part_add_section(secs, &nsec, SEC_VERS, SIFT_SEC_FLAG_REQUIRED, w->vers.data, w->vers.len, false);
	sift_part_add_section(secs, &nsec, SEC_TID_INDEX, 0, w->tix, (uint64) w->ngranules * sizeof(SiftTidIndexEntry), false);
	sift_part_add_section(secs, &nsec, SEC_TID_OFFSETS, 0, w->tid_end, (uint64) w->ngranules * sizeof(uint32), false);
	if (w->pa != NULL)
	{
		pa_sec = sift_preagg_v2_finish_ng(w->pa, w->ngranules, &pa_len);
		sift_part_add_section(secs, &nsec, SEC_PREAGG, 0, pa_sec, pa_len, false);
	}
	sift_part_add_section(secs, &nsec, SEC_ZONES, 0, zones_by_column(w, nc), (uint64) nc * w->ngranules * sizeof(SiftZone), false);
	if (w->range_zones.len > 0)
		sift_part_add_section(secs, &nsec, SEC_RANGE_ZONES, 0, w->range_zones.data, w->range_zones.len, false);
	if (spec->time_col > 0)
	{
		SiftPartBuf ts = {0};
		SiftTStrideHeader th = {.ngranules = w->ngranules,.total_strides = (uint32) (w->tstride.len / sizeof(SiftTimeStride))};

		w->tstride_off[w->ngranules] = th.total_strides;
		sift_part_buf_append(&ts, &th, sizeof(th));
		sift_part_buf_append(&ts, w->tstride_off, ((uint64) w->ngranules + 1) * sizeof(uint32));
		sift_part_buf_pad8(&ts);
		sift_part_buf_append(&ts, w->tstride.data, w->tstride.len);
		sift_part_add_section(secs, &nsec, SEC_GRANULE_TSTRIDE, 0, ts.data, ts.len, false);
	}
	if (w->excs.len > 0)
		sift_part_add_section(secs, &nsec, SEC_VARIANT_EXC, 0, w->excs.data, w->excs.len, false);

	{
		uint64		inline_b = 0;

		for (int i = 0; i < nsec; i++)
			inline_b += (secs[i].tag == SEC_GRANULES || secs[i].tag == SEC_DICTS) ? 0 : secs[i].len;
		sift_aux_begin(&aux, w->gdata_bytes + dict_len, w->gdata_comp_bytes + dict_len, inline_b,
					   (uint32) Min(w->total_rows, PG_UINT32_MAX), w->ngranules, w->level);
	}
	if (w->km_builder != NULL)
	{
		if (!w->km_broken && w->ngranules >= 2)
		{
			marks = sift_key_marks_finish(w->km_builder, &marks_len);
			marks = sift_key_marks_sound(marks, marks_len, &w->km_spec, w->ngranules);
			if (marks != NULL && !sift_aux_marks(&aux, marks_len))
			{
				pfree(marks);
				marks = NULL;
			}
		}
		else
			pfree(sift_key_marks_finish(w->km_builder, &marks_len));
		w->km_builder = NULL;
	}
	for (int c = 0; c < nc; c++)
		if (w->dict_seen[c] != NULL)
			sift_f2_col_stats_codes(w->col_stats, c, w->shared->dicts[c], w->dict_seen[c]);
	statsec = sift_f2_col_stats_finish(w->col_stats, nc, NULL, w->ngranules, &stats_len);
	w->col_stats = NULL;
	stats_in = sift_aux_col_stats(&aux, stats_len);
	if (sift_stream_skip_finish(w, &aux, &skipsec))
	{
		sift_aux_charge(&aux, skipsec.len);
		sift_part_add_section(secs, &nsec, SEC_SKIP_INDEX, 0, skipsec.data, skipsec.len, false);
	}
	initStringInfo(&pointsec);
	if (sift_stream_point_finish(w, w->gdata_bytes, &pointsec))
		sift_part_add_section(secs, &nsec, SEC_POINT, 0, pointsec.data, (uint64) pointsec.len, false);
	sift_stream_point_free(w);
	if (w->has_kll && sift_aux_kll_k(&aux, UINT16_MAX) > 0)
	{
		int			nsec_before = nsec;

		sift_f2_kll_add_section(w->kll, secs, &nsec);
		if (nsec > nsec_before && !sift_aux_charge(&aux, secs[nsec - 1].len))
			nsec = nsec_before;
	}
	if (marks != NULL)
		sift_part_add_section(secs, &nsec, SEC_KEY_MARKS, 0, marks, marks_len, false);
	if (stats_in)
		sift_part_add_section(secs, &nsec, SEC_COL_STATS, 0, statsec, stats_len, false);

	w->time_flags = sift_part_zones_time_bounds(w->zones, w->ngranules, 1, nc, w->f->spec.time_cols, w->tmin, w->tmax);
	part_flags = (w->unfrozen ? SIFT_PART_FLAG_UNFROZEN : SIFT_PART_FLAG_ALL_VISIBLE) |
		(spec->nsort == 0 ? SIFT_PART_FLAG_UNKEYED : 0) | SIFT_PART_FLAG_BUILT | w->time_flags | w->extra_part_flags;

	if (!w->streaming_started)
	{
		SiftPartIn	in = {
			.part_id = w->part_id,.part_gen = w->part_gen,.level = w->level,.ncols = (uint16) nc,
			.flags = part_flags,.nrows = w->total_rows,.ngranules = w->ngranules,
			.granule_rows = (uint32) sift_f2_granule_rows(),
			.min_xid = w->pmin,.max_xid = w->pmax,.sections = secs,.nsections = nsec,
			.inline_extent_cap = -1,.bulk_tail = true
		};

		d = sift_part_write(w->rel, &in);
	}
	else
	{
		uint32		inline_bytes = 0,
					ninline,
					fixed = sizeof(SiftPartHeaderData) + (uint32) nsec * sizeof(SiftSecDirEntry);
		uint64		room;
		const SiftSecInput **cand = palloc((Size) nsec * sizeof(*cand));
		int			ncand = 0;
		uint64		tail_bytes = 0,
					tail_pages;
		BlockNumber extlist = InvalidBlockNumber,
					hdr_blk;
		PGAlignedBlock img;
		Page		page = img.data;
		SiftPartHeaderData *h;
		SiftXlog	x;

		qsort(secs, nsec, sizeof(SiftSecInput), secin_cmp);
		room = SIFT_PAGE_PAYLOAD - fixed - SIFT_INLINE_EXTENT_RESERVE;
		for (int i = 0; i < nsec; i++)
			if (secs[i].tag != SEC_GRANULES && stream_inlinable(secs[i].tag))
				cand[ncand++] = &secs[i];
		qsort(cand, ncand, sizeof(*cand), sec_len_cmp);
		for (int i = 0; i < ncand && MAXALIGN(cand[i]->len) <= room; i++)
		{
			room -= MAXALIGN(cand[i]->len);
			((SiftSecInput *) cand[i])->inline_in_header = true;
		}
		pfree(cand);

		for (int i = 0; i < nsec; i++)
			if (!secs[i].inline_in_header && secs[i].tag != SEC_GRANULES)
				tail_bytes = MAXALIGN(tail_bytes) + secs[i].len;
		tail_pages = SIFT_PAYLOAD_PAGES(w->stream_buf.len + tail_bytes + 8);

		sift_stream_pad8(w, true, tail_pages);
		for (int i = 0; i < nsec; i++)
		{
			dir[i].tag = secs[i].tag;
			dir[i].flags = secs[i].flags | (secs[i].inline_in_header ? SIFT_SEC_FLAG_INLINE : 0);
			dir[i].len = secs[i].len;
			if (secs[i].tag == SEC_GRANULES)
			{
				dir[i].off = 0;
				dir[i].crc32c = 0;
			}
			else if (secs[i].inline_in_header)
			{
				dir[i].crc32c = (secs[i].flags & SIFT_SEC_FLAG_NO_CRC) ? 0 : sift_crc32c(secs[i].data, secs[i].len);
				dir[i].off = inline_bytes;
				inline_bytes += MAXALIGN(secs[i].len);
			}
			else
			{
				sift_stream_pad8(w, true, tail_pages);
				dir[i].off = w->stream_off;
				dir[i].crc32c = (secs[i].flags & SIFT_SEC_FLAG_NO_CRC) ? 0 : sift_crc32c(secs[i].data, secs[i].len);
				sift_stream_write_bytes(w, secs[i].data, secs[i].len, true, tail_pages);
			}
		}
		if (w->stream_buf.len > 0)
			sift_stream_emit_page(w, w->stream_buf.data, (uint32) w->stream_buf.len, true, 1);
		if (w->bulk_run != NULL)
		{
			sift_bulk_run_end(w->bulk_run);
			w->bulk_run = NULL;
		}
		if (w->fallback_open)
		{
			sift_bulk_end(&w->fallback_w);
			w->fallback_open = false;
		}
		if (w->nextents > 0 && w->cur_ext_blk < w->cur_ext.nblocks)
		{
			SiftExtent	unused = {w->cur_ext.start + w->cur_ext_blk, w->cur_ext.nblocks - w->cur_ext_blk};

			if (w->cur_ext_blk == 0)
				w->nextents--;
			else
				w->extents[w->nextents - 1].nblocks = w->cur_ext_blk;
			sift_fsm_release(w->rel, &unused, 1, InvalidFullTransactionId);
		}
		ninline = (SIFT_PAGE_PAYLOAD - fixed - inline_bytes) / sizeof(SiftExtent);
		ninline = Min(ninline, (uint32) w->nextents);
		if ((int) ninline < w->nextents)
		{
			extlist = sift_extlist_write(w->rel, w->part_gen, w->part_id, w->extents + ninline, w->nextents - (int) ninline);
			w->extlist_blk = extlist;
			w->extlist_n = w->nextents - (int) ninline;
		}
		hdr_blk = sift_fsm_alloc_meta_page(w->rel);
		w->hdr_blk = hdr_blk;
		sift_page_init_part(page, SIFT_PT_PARTHDR, w->part_gen, w->part_id);
		h = STREAM_PHDR(page);
		*h = (SiftPartHeaderData) {
			.magic = SIFT_PARTHDR_MAGIC,.version = SIFT_PARTHDR_VERSION,.nsec = (uint16) nsec,
			.flags = part_flags,.part_gen = w->part_gen,.part_id = w->part_id,.level = w->level,
			.ncols = (uint16) nc,.nrows = w->total_rows,.stream_bytes = w->stream_off,
			.ngranules = w->ngranules,.granule_rows = (uint32) sift_f2_granule_rows(),
			.min_xid = w->pmin,.max_xid = w->pmax,.total_extents = (uint32) w->nextents,
			.ninline_extents = ninline,.extlist_blk = extlist,.secdir_off = sizeof(SiftPartHeaderData),
			.extents_off = fixed,.inline_meta_off = inline_bytes > 0 ? fixed + ninline * sizeof(SiftExtent) : 0,
			.inline_meta_len = inline_bytes
		};
		for (int i = 0; i < nsec; i++)
			if (secs[i].inline_in_header)
				dir[i].off += h->inline_meta_off;
		memcpy(SiftPageGetData(page) + h->secdir_off, dir, (Size) nsec * sizeof(SiftSecDirEntry));
		memcpy(SiftPageGetData(page) + h->extents_off, w->extents, (Size) ninline * sizeof(SiftExtent));
		for (int i = 0; i < nsec; i++)
			if (secs[i].inline_in_header)
				memcpy(SiftPageGetData(page) + dir[i].off, secs[i].data, secs[i].len);
		SiftPageSetUsed(page, fixed + ninline * sizeof(SiftExtent) + inline_bytes);
		sift_page_seal(page);
		x = sift_xlog_start(w->rel);
		memcpy(sift_xlog_register(&x, sift_blk_new(w->rel, hdr_blk), GENERIC_XLOG_FULL_IMAGE), page, BLCKSZ);
		sift_xlog_done(&x);
		w->nextents = 0;
		w->extlist_blk = InvalidBlockNumber;
		w->extlist_n = 0;
		w->hdr_blk = InvalidBlockNumber;

		d = (SiftPartDesc) {
			.part_gen = w->part_gen,.level = (uint8) w->level,.flags = (uint16) part_flags,
			.header_blk = hdr_blk,.dv_blk = InvalidBlockNumber,.col_delta_blk = InvalidBlockNumber,
			.tid_min = w->tid_min,.tid_max = w->tid_max,.min_xid = w->pmin,.max_xid = w->pmax,
			.dv_max_xid = InvalidFullTransactionId,.nrows = w->total_rows,.nbytes = w->stream_off,
			.ngranules = w->ngranules,.section_flags = SIFT_PART_DESC_KNOWN_SECTIONS | (w->excs.len > 0 ? SIFT_PART_DESC_VARIANT_EXC : 0)
		};
	}

	d.ext_flags = (marks != NULL ? SIFT_PART_EXT_KEY_MARKS : 0) | (stats_in ? SIFT_PART_EXT_COL_STATS : 0) |
		(pa_sec != NULL ? SIFT_PART_EXT_PREAGG : 0);
	memcpy(d.key_lo, w->kmin, SIFT_BOUND_BYTES);
	memcpy(d.key_hi, w->kmax, SIFT_BOUND_BYTES);
	memcpy(d.time_min, w->tmin, sizeof(w->tmin));
	memcpy(d.time_max, w->tmax, sizeof(w->tmax));
	sift_f2_build_note_tiny(w->bs, d.nbytes <= SIFT_PACKED_SLOT_MAX_BYTES);
	MemoryContextSwitchTo(old);
	return d;
}

void
sift_part_stream_abort(SiftPartStreamWriter *w)
{
	if (w == NULL)
		return;
	if (w->bulk_run != NULL)
	{
		sift_bulk_run_abort(w->bulk_run);
		w->bulk_run = NULL;
	}
	if (w->fallback_open)
	{
		/* errfinish() zeroes InterruptHoldoffCount on the error path; restore enough holdoff for the locked fallback buffers. */
		if (w->fallback_w.n > 0 && InterruptHoldoffCount < (uint32) w->fallback_w.n)
			InterruptHoldoffCount = (uint32) w->fallback_w.n;
		for (int i = 0; i < w->fallback_w.n; i++)
			UnlockReleaseBuffer(w->fallback_w.buf[i]);
		w->fallback_w.n = 0;
		if (w->fallback_w.page != NULL)
		{
			pfree(w->fallback_w.page);
			w->fallback_w.page = NULL;
		}
		w->fallback_open = false;
	}
	if (w->nextents > 0 || w->extlist_blk != InvalidBlockNumber || w->hdr_blk != InvalidBlockNumber)
	{
		MemoryContext old = CurrentMemoryContext;

		SIFT_PG_TRY_QUIET();
		{
			BlockNumber *pages = NULL;
			int			npages = 0;
			int			total;
			SiftExtent *back;
			int			n = 0;

			MemoryContextSwitchTo(w->cx);
			if (w->extlist_blk != InvalidBlockNumber)
				(void) sift_extlist_read(w->rel, w->extlist_blk, w->part_gen, w->part_id, w->extlist_n, &pages, &npages);
			total = w->nextents + npages + (w->hdr_blk != InvalidBlockNumber ? 1 : 0);
			back = palloc((Size) total * sizeof(SiftExtent));
			if (w->nextents > 0)
			{
				memcpy(back, w->extents, (Size) w->nextents * sizeof(SiftExtent));
				n += w->nextents;
			}
			for (int i = 0; i < npages; i++)
				back[n++] = (SiftExtent) {pages[i], 1};
			if (w->hdr_blk != InvalidBlockNumber)
				back[n++] = (SiftExtent) {w->hdr_blk, 1};
			if (n > 0)
				sift_fsm_release(w->rel, back, n, InvalidFullTransactionId);
			pfree(back);
			MemoryContextSwitchTo(old);
		}
		SIFT_PG_CATCH_QUIET();
		{
			FlushErrorState();
		}
		SIFT_PG_END_TRY_QUIET();
		w->nextents = 0;
		w->extlist_blk = InvalidBlockNumber;
		w->extlist_n = 0;
		w->hdr_blk = InvalidBlockNumber;
	}
}

/* The blocks of parts written and never committed go back to the free space map; one that cannot be read is left an orphan */
void
sift_part_stream_release_parts(Relation rel, uint64 part_id, const SiftPartDesc *descs, int nparts)
{
	for (int i = 0; i < nparts; i++)
	{
		if (descs[i].header_blk == InvalidBlockNumber)
			continue;
		SIFT_PG_TRY_QUIET();
		{
			int			nb = 0;
			SiftPart   *part = sift_part_open(rel, descs[i].header_blk, descs[i].part_gen, (uint32) part_id);
			SiftExtent *blocks = sift_part_blocks(part, &nb);

			if (nb > 0)
				sift_fsm_release(rel, blocks, nb, InvalidFullTransactionId);
			pfree(blocks);
		}
		SIFT_PG_CATCH_QUIET();
		{
			FlushErrorState();
		}
		SIFT_PG_END_TRY_QUIET();
	}
}
