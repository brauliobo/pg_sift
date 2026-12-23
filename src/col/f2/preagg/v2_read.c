/*
 * col/f2/preagg/v2_read.c - SEC_PREAGG version 2 as the reader and the join of parts see it (col/f2/preagg/v2.h): the header and cubes of a part, the cells of one granule, the bytes
 * of its sets of distinct values (col/f2/preagg/distinct_read.c decodes them), and the section of parts joined end to end.
 */
#include "core/host.h"

#include "col/f2/part/format.h"
#include "col/f2/preagg/sketch.h"
#include "col/f2/preagg/v2_int.h"
#include "col/f2/preagg/v2_soa.h"
#include "core/bounds.h"
#include "core/limits.h"
#include "core/par/arena.h"
#include "core/page_io.h"
#include "core/span.h"

#define PREAGG_SPAN_BYTES (2 * BLCKSZ)
#define CORRUPT(rel, part, what) SIFT_SEG_CORRUPT(rel, (part)->hdr.part_gen, "The pre-aggregate section of a part is damaged: %s.", what)

/* The cubes and the sets of distinct values the header names are inside the len bytes of the section */
void
sift_preagg_check_places(Relation rel, const SiftPart *part, const SiftPreaggSecHdr *hdr, SiftPreaggWireLayout layout, uint64 len)
{
	if (hdr->magic != SIFT_PREAGG_MAGIC || layout == SIFT_PAG_WIRE_INVALID)
		CORRUPT(rel, part, "its header");
	if (hdr->ncubes < 1 || hdr->ncubes > SIFT_PREAGG_MAX_CUBES || hdr->cubes_off % sizeof(uint64) != 0 || hdr->cubes_off > len ||
		(uint64) hdr->ncubes * sift_preagg_layout_cube_desc_size(layout) > len - hdr->cubes_off)
		CORRUPT(rel, part, "its cubes");
	if (hdr->dist_off > len)
		CORRUPT(rel, part, "its distinct values");
}

void
sift_preagg_check_cubes(Relation rel, const SiftPart *part, uint16 tag, const SiftPreaggSecHdr *hdr, SiftPreaggWireLayout layout,
			const SiftPreaggCubeDesc *cube, uint64 len, int nvirtual)
{
	const bool	narrow = layout == SIFT_PAG_WIRE_LEGACY_V2;
	const uint8 max_dims = narrow ? SIFT_PREAGG_V2_MAX_DIMS : SIFT_PREAGG_MAX_DIMS;
	const uint8 max_meas = narrow ? SIFT_PREAGG_V2_MAX_MEAS : SIFT_PREAGG_MAX_MEAS;
	const uint8 max_dist = narrow ? SIFT_PREAGG_V2_MAX_DIST : SIFT_PREAGG_MAX_DIST;
	const uint8 max_sketches = narrow ? SIFT_PREAGG_V2_MAX_SKETCHES : SIFT_PREAGG_MAX_SKETCHES;

	const bool	has_rollup = tag == SEC_PREAGG && sift_part_section(part, SEC_PREAGG_ROLLUP) != NULL;

	if (hdr->magic != SIFT_PREAGG_MAGIC || !sift_preagg_version_ok(hdr->version) || hdr->ncubes < 1 || hdr->ncubes > SIFT_PREAGG_MAX_CUBES ||
		(tag == SEC_PREAGG_ROLLUP ? (hdr->ngranules < 1 || (part->hdr.ngranules > 1 && hdr->ngranules != part->hdr.ngranules)) :
		 (has_rollup ? hdr->ngranules != 1 : (hdr->ngranules != part->hdr.ngranules && hdr->ngranules != 1))))
		CORRUPT(rel, part, "its header");
	for (int k = 0; k < hdr->ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &cube[k];

		if (cd->ndims > max_dims || cd->nmeasures > max_meas || cd->ndistinct > max_dist ||
			cd->bin_meas > cd->nmeasures || cd->nsketches > max_sketches ||
			(cd->nsketches != 0 && (!sift_preagg_version_has_sketches(hdr->version) ||
									 cd->cells_off != sift_pag_sketches_offset(cd, hdr->ngranules) +
									 cd->nsketches * sizeof(SiftPreaggSketchSpec))) ||
			(cd->bin_meas != 0 && (!isfinite(cd->bin_cut[0]) || !isfinite(cd->bin_cut[1]) || !(cd->bin_cut[0] < cd->bin_cut[1]))) ||
			cd->gran_dir_off % sizeof(uint32) != 0 || (uint64) cd->gran_dir_off + ((uint64) hdr->ngranules + 1) * sizeof(uint32) > len || cd->cells_off > len)
			CORRUPT(rel, part, "a cube");
		for (int d = 0; d < cd->ndims; d++)
			if (cd->dim_kind[d] < SIFT_PDIM_INT64 || cd->dim_kind[d] > SIFT_PDIM_IMAGE32 ||
				(cd->dim_leaf[d] >= part->hdr.ncols && (cd->dim_leaf[d] < SIFT_DERIVED_LEAF_BASE ||
				 cd->dim_leaf[d] >= SIFT_DERIVED_LEAF(nvirtual) || cd->dim_kind[d] != SIFT_PDIM_DICT32)))
				CORRUPT(rel, part, "a dimension of a cube");
		for (int m = 0; m < cd->nmeasures; m++) if (cd->meas_leaf[m] >= part->hdr.ncols) CORRUPT(rel, part, "a measure of a cube");
		for (int d = 0; d < cd->ndistinct; d++) if (cd->dist_leaf[d] >= part->hdr.ncols) CORRUPT(rel, part, "a distinct column of a cube");
		if ((cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) && (!(cd->flags & SIFT_PCUBE_ELEM_ENUM) || !cd->bin_meas))
			CORRUPT(rel, part, "non-null enum counts without a bucketed enum cube");
		if ((cd->flags & SIFT_PCUBE_ELEM_ENUM) && (!(cd->flags & SIFT_PCUBE_PER_FACT) || cd->enum_leaf >= part->hdr.ncols))
			CORRUPT(rel, part, "an enum column of a cube");
	}
}

void
sift_preagg_check_sketches(Relation rel, const SiftPart *part, const SiftPreaggCubeDesc *cd, const SiftPreaggSketchSpec *sketches)
{
	for (int i = 0; i < cd->nsketches; i++)
		if (!sift_preagg_sketch_spec_ok(&sketches[i], part->hdr.ncols))
			CORRUPT(rel, part, "a sketch column of a cube");
}

static void
preagg_read(Relation rel, const SiftPreaggPart *pp, uint64 off, uint64 len, void *out)
{
	sift_part_read_section_bytes(rel, pp->part, sift_part_section(pp->part, pp->sec_tag), pp->sec_base + off, len, out);
}

SiftPreaggPart *
sift_preagg_part_open_embedded(Relation rel, const SiftPart *part, uint16 tag, uint64 off, uint64 len, int nvirtual)
{
	const SiftSecDirEntry *sec = sift_part_section(part, tag);
	SiftPreaggPart *pp = palloc0(sizeof(SiftPreaggPart));

	pp->part = part; pp->sec_tag = tag; pp->sec_base = off; pp->sec_len = len;
	if (len < sizeof(pp->hdr) || !sift_range_within(off, len, sift_part_section_length(rel, part, sec)))
		CORRUPT(rel, part, "its size");
	preagg_read(rel, pp, 0, sizeof(pp->hdr), &pp->hdr);
	if (pp->hdr.magic != SIFT_PREAGG_MAGIC || !sift_preagg_version_ok(pp->hdr.version) ||
		pp->hdr.ncubes < 1 || pp->hdr.ncubes > SIFT_PREAGG_MAX_CUBES ||
		pp->hdr.cubes_off % sizeof(uint64) != 0 || pp->hdr.cubes_off > len)
		CORRUPT(rel, part, "its header");
	if (sift_preagg_version_is_legacy(pp->hdr.version))
	{
		uint32		first_gdir = 0;
		if (len - pp->hdr.cubes_off < 8) CORRUPT(rel, part, "its cubes");
		preagg_read(rel, pp, pp->hdr.cubes_off + 4, sizeof(first_gdir), &first_gdir);
		pp->wire_layout = sift_preagg_wire_layout(&pp->hdr, first_gdir);
	}
	else
		pp->wire_layout = sift_preagg_version_is_soa(pp->hdr.version) ? SIFT_PAG_WIRE_SOA : SIFT_PAG_WIRE_COMPACT;
	sift_preagg_check_places(rel, part, &pp->hdr, pp->wire_layout, len);
	if (pp->wire_layout == SIFT_PAG_WIRE_LEGACY_V2)
	{
		SiftPreaggCubeDescV2 raw[SIFT_PREAGG_MAX_CUBES];
		preagg_read(rel, pp, pp->hdr.cubes_off, pp->hdr.ncubes * sizeof(SiftPreaggCubeDescV2), raw);
		for (int k = 0; k < pp->hdr.ncubes; k++)
			sift_preagg_layout_cube_desc_unpack(pp->wire_layout, &raw[k], &pp->cube[k]);
	}
	else
	{
		preagg_read(rel, pp, pp->hdr.cubes_off, pp->hdr.ncubes * sizeof(SiftPreaggCubeDesc), pp->cube);
		if (pp->wire_layout == SIFT_PAG_WIRE_COMPACT)
		{
			for (int k = 0; k < pp->hdr.ncubes; k++)
			{
				const SiftPreaggCubeDesc *cd = &pp->cube[k];
				uint32 last_dir = 0;
				uint64 next_off;
				if (!sift_range_within(cd->gran_dir_off, ((uint64) pp->hdr.ngranules + 1) * sizeof(uint32), len)) break;
				preagg_read(rel, pp, cd->gran_dir_off + (uint64) pp->hdr.ngranules * sizeof(uint32), sizeof(last_dir), &last_dir);
				if (last_dir == 0) continue;
				next_off = (k + 1 < pp->hdr.ncubes) ? pp->cube[k + 1].gran_dir_off : (pp->hdr.dist_off != 0 ? pp->hdr.dist_off : len);
				if (cd->cells_off <= next_off && next_off <= len)
					pp->wire_layout = sift_preagg_v5_layout_from_span(cd, last_dir, next_off - cd->cells_off);
				break;
			}
		}
	}
	sift_preagg_check_cubes(rel, part, tag, &pp->hdr, pp->wire_layout, pp->cube, len, nvirtual);
	if ((pp->hdr.flags & SIFT_PAG_HAS_DIM_NULLS) &&
		(pp->wire_layout == SIFT_PAG_WIRE_LEGACY_V2 ||
		 !sift_range_within(pp->hdr.cubes_off + (uint64) pp->hdr.ncubes * sizeof(SiftPreaggCubeDesc),
							(uint64) pp->hdr.ncubes * pp->hdr.ngranules * sizeof(SiftPreaggGranNulls), len)))
		CORRUPT(rel, part, "the NULL dimensions of its cubes");
	for (int k = 0; k < pp->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &pp->cube[k];
		const Size bytes = cd->nsketches * sizeof(SiftPreaggSketchSpec);
		if (bytes == 0) continue;
		preagg_read(rel, pp, cd->cells_off - bytes, bytes, pp->sketches[k]);
		sift_preagg_check_sketches(rel, part, cd, pp->sketches[k]);
	}
	pp->read = palloc0_array(SiftPreaggRead, pp->hdr.ncubes);
	return pp;
}

bool
sift_preagg_gran_nulls_read(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, SiftPreaggGranNulls *out)
{
	uint64		off;

	if ((pp->hdr.flags & SIFT_PAG_HAS_DIM_NULLS) == 0 ||
		cube < 0 || cube >= pp->hdr.ncubes || g >= pp->hdr.ngranules)
		return false;
	off = pp->hdr.cubes_off + (uint64) pp->hdr.ncubes * sizeof(SiftPreaggCubeDesc) +
		((uint64) cube * pp->hdr.ngranules + g) * sizeof(SiftPreaggGranNulls);
	preagg_read(rel, pp, off, sizeof(SiftPreaggGranNulls), out);
	return true;
}

SiftPreaggPart *
sift_preagg_part_open_section(Relation rel, const SiftPart *part, uint16 tag)
{
	const SiftSecDirEntry *sec = sift_part_section(part, tag);

	return sec ? sift_preagg_part_open_embedded(rel, part, tag, 0, sift_part_section_length(rel, part, sec), 0) : NULL;
}

SiftPreaggPart *sift_preagg_part_open(Relation rel, const SiftPart *part) { return sift_preagg_part_open_section(rel, part, SEC_PREAGG); }

/* [base + off, + len) lies within a section of slen bytes, by comparisons that cannot wrap */
static bool
sec_within(uint64 base, uint64 off, uint64 len, uint64 slen)
{
	return base <= slen && sift_range_within(off, len, slen - base);
}

void
sift_preagg_check_granule_dir(Relation rel, const SiftPart *part, const SiftPreaggCubeDesc *cd, SiftPreaggWireLayout layout,
				  const uint32 *dir, uint32 ng, uint64 len)
{
	if (dir[0] != 0)
		CORRUPT(rel, part, "the start of a cube's cell directory");
	for (uint32 g = 0; g < ng; g++)
		if (!sift_pag_layout_gran_wire_ok(cd, layout, dir, g, len))
			CORRUPT(rel, part, "the cells of a granule");
}

#ifdef SIFT_TESTING
SiftPreaggReadStats sift_preagg_read_stats;
#endif

static bool
unpack_byte_gran(const SiftPreaggCubeDesc *cd, SiftPreaggWireLayout layout,
				 const void *raw, uint64 wlen, const SiftPreaggReadSpec *spec,
				 SiftPreaggGran *out)
{
	if (layout == SIFT_PAG_WIRE_SOA)
	{
		SiftPreaggSoaGran *soa = (spec != NULL && spec->soa_only) ? palloc0_object(SiftPreaggSoaGran) : NULL;

		if (!sift_preagg_soa_gran_unpack_projected(cd, raw, wlen, spec, &out->cells, soa,
												   &out->ncells, &out->pruned_all))
			return false;
		if (soa != NULL && out->ncells > 0 && out->cells == NULL)
			out->soa = soa;
		else if (soa != NULL)
			pfree(soa);
		return true;
	}
	return sift_preagg_gran_unpack(cd, raw, wlen, &out->cells, &out->ncells);
}

static char *
borrow_cell_span(SiftPreaggRead *r, MemoryContext read_cx, Size mlen, SiftPreaggSpan **span_out)
{
	const Size	aligned = MAXALIGN(mlen);
	char	   *dst;

	if (r->cell_span != NULL && r->cell_span->refs == 1)
		r->cell_used = 0;
	if (r->cell_span == NULL || r->cell_used + aligned > r->cell_span->cap)
	{
		const Size	cap = Max((Size) PREAGG_SPAN_BYTES, aligned);

		sift_preagg_span_unref(r->cell_span);
		r->cell_span = MemoryContextAlloc(read_cx, offsetof(SiftPreaggSpan, data) + cap);
		r->cell_span->refs = 1; r->cell_span->cap = cap; r->cell_span->owned = NULL; r->cell_used = 0;
	}
	dst = r->cell_span->data + r->cell_used;
	r->cell_used += aligned; *span_out = r->cell_span;
	return dst;
}

static bool
unpack_cells_into(const SiftPreaggPart *pp, const SiftPreaggCubeDesc *cd, SiftPreaggRead *r,
				  SiftPreaggWireLayout layout, bool byte_dir, bool borrow, const void *raw,
				  uint64 wlen, uint32 csize, uint64 mlen, const SiftPreaggReadSpec *spec, SiftPreaggGran *out)
{
	if (!byte_dir)
	{
		out->cells = borrow ? borrow_cell_span(r, GetMemoryChunkContext(pp->read), mlen, &out->span) : palloc(mlen);
		out->borrowed = borrow;
		if (borrow) SIFT_PREAGG_RSTAT(cell_borrows); else SIFT_PREAGG_RSTAT(cell_allocs);
		sift_preagg_layout_cells_unpack(cd, layout, raw, out->cells, out->ncells);
		return true;
	}
	if (!unpack_byte_gran(cd, layout, raw, wlen, spec, out))
		return false;
	if (borrow && out->cells != NULL && out->ncells > 0)
	{
		const Size	bytes = (Size) out->ncells * csize;
		char	   *dst = borrow_cell_span(r, GetMemoryChunkContext(pp->read), bytes, &out->span);

		memcpy(dst, out->cells, bytes); pfree(out->cells);
		out->cells = dst; out->borrowed = true;
		SIFT_PREAGG_RSTAT(cell_borrows);
	}
	else if (borrow && out->cells == NULL && out->soa == NULL)
		out->borrowed = true;
	else if (!borrow)
		SIFT_PREAGG_RSTAT(cell_allocs);
	return true;
}

void
sift_preagg_ensure_granule_dir(Relation rel, const SiftPreaggPart *pp, const SiftPreaggCubeDesc *cd, SiftPreaggRead *r)
{
	if (r->dir != NULL)
		return;
	Size		bytes = ((Size) pp->hdr.ngranules + 1) * sizeof(uint32);
	r->dir = MemoryContextAlloc(GetMemoryChunkContext(pp->read), bytes);
	preagg_read(rel, pp, cd->gran_dir_off, bytes, r->dir);
	sift_preagg_check_granule_dir(rel, pp->part, cd, pp->wire_layout, r->dir, pp->hdr.ngranules, pp->sec_len);
}

static void
gran_read_stored(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g,
				 bool borrow, const SiftPreaggReadSpec *spec, SiftPreaggGran *out)
{
	const SiftPreaggCubeDesc *cd;
	SiftPreaggRead *r;
	const SiftPreaggWireLayout layout = pp->wire_layout;
	const bool	byte_dir = sift_pag_layout_is_byte_dir(layout);
	uint32		wsize, csize;
	uint64		from, to, wlen, mlen;

	SIFT_INVARIANT(cube >= 0 && cube < pp->hdr.ncubes, "preagg cube %d of %d", cube, pp->hdr.ncubes);
	cd = &pp->cube[cube]; r = &pp->read[cube];
	wsize = sift_pag_layout_wire_cell_size(cd, layout); csize = sift_pag_cell_size(cd);
	if (g >= pp->hdr.ngranules)
		CORRUPT(rel, pp->part, "a granule number");
	*out = (SiftPreaggGran) {.granule = g,.rel = rel,.pp = pp,.cx = CurrentMemoryContext};
	sift_preagg_ensure_granule_dir(rel, pp, cd, r);
	sift_pag_layout_gran_wire_range(cd, layout, r->dir, g, &from, &to);
	wlen = to - from;
	out->ncells = !byte_dir ? r->dir[g + 1] - r->dir[g] : 0;
	mlen = (uint64) out->ncells * csize;
	if (!AllocSizeIsValid(wlen) || (!byte_dir && !AllocSizeIsValid(mlen)))
		CORRUPT(rel, pp->part, "the cells of a granule");
	SIFT_PREAGG_RSTAT(gran_reads);
	if (wlen == 0) { if (borrow) out->borrowed = true; else out->cells = palloc(1); return; }
	if (spec != NULL && spec->slice_wlen != NULL) *spec->slice_wlen = wlen;
	if (layout == SIFT_PAG_WIRE_SOA && spec != NULL && (spec->max_stored_work > 0.0 || spec->bound_mask != 0) &&
		(r->span == NULL || from < r->from || to > r->to))
	{
		uint8 peek[2048]; uint32 need = 0; bool pruned = false, exceeded = false;
		const size_t plen = (size_t) Min(wlen, sizeof(peek));
		preagg_read(rel, pp, from, plen, peek);
		if (!sift_preagg_soa_try_skip(cd, peek, plen, wlen, spec, &need, &pruned, &exceeded))
			CORRUPT(rel, pp->part, "the cells of a granule");
		if (need > 0)
		{
			uint8 *dbuf = palloc(need);
			preagg_read(rel, pp, from, need, dbuf);
			if (!sift_preagg_soa_try_skip(cd, dbuf, need, wlen, spec, &need, &pruned, &exceeded))
				CORRUPT(rel, pp->part, "the cells of a granule");
			pfree(dbuf);
		}
		if (pruned || exceeded)
		{
			out->pruned_all = pruned; out->borrowed = borrow;
			if (exceeded && spec->budget_exceeded != NULL) *spec->budget_exceeded = true;
			return;
		}
		if (plen == wlen)
		{
			if (!unpack_cells_into(pp, cd, r, layout, byte_dir, borrow, peek, wlen, csize, mlen, spec, out))
				CORRUPT(rel, pp->part, "the cells of a granule");
			return;
		}
	}
	if (wlen > PREAGG_SPAN_BYTES)
	{
		char *raw = palloc(wlen);
		preagg_read(rel, pp, from, wlen, raw);
		if (!unpack_cells_into(pp, cd, r, layout, byte_dir, borrow, raw, wlen, csize, mlen, spec, out))
			CORRUPT(rel, pp->part, "the cells of a granule");
		pfree(raw); return;
	}
	if (from < r->from || to > r->to || r->span == NULL)
	{
		uint64 end = to;
		const SiftSecDirEntry *sec = sift_part_section(pp->part, pp->sec_tag);
		uint64 span_cap = pp->sec_base + from + PREAGG_SPAN_BYTES;
		if (sec != NULL && (sec->flags & SIFT_SEC_FLAG_BLOCKED) != 0 && end > from)
		{
			uint64 blk_end = ((pp->sec_base + end - 1) / SIFT_SEC_BLOCK_SIZE + 1) * SIFT_SEC_BLOCK_SIZE;
			if (blk_end < span_cap)
				span_cap = blk_end;
		}
		if (r->span == NULL || r->span->refs > 1 || r->span->cap < PREAGG_SPAN_BYTES)
		{
			sift_preagg_span_unref(r->span);
			r->span = MemoryContextAlloc(GetMemoryChunkContext(pp->read), offsetof(SiftPreaggSpan, data) + PREAGG_SPAN_BYTES);
			r->span->refs = 1; r->span->cap = PREAGG_SPAN_BYTES; r->span->owned = NULL;
		}
		for (uint32 j = g + 2; j <= pp->hdr.ngranules; j++)
		{
			uint64 next = cd->cells_off + (!byte_dir ? (uint64) r->dir[j] * wsize : (uint64) r->dir[j]);
			if (next < end || pp->sec_base + next > span_cap || next > pp->sec_len) break;
			end = next;
		}
		preagg_read(rel, pp, from, end - from, r->span->data);
		r->from = from; r->to = end;
	}
	if (!unpack_cells_into(pp, cd, r, layout, byte_dir, borrow, r->span->data + from - r->from, wlen, csize, mlen, spec, out))
		CORRUPT(rel, pp->part, "the cells of a granule");
}

uint64
sift_preagg_gran_wire_len(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[cube]; SiftPreaggRead *r = &pp->read[cube]; uint64 from, to;
	if (g >= pp->hdr.ngranules) return 0;
	sift_preagg_ensure_granule_dir(rel, pp, cd, r);
	sift_pag_layout_gran_wire_range(cd, pp->wire_layout, r->dir, g, &from, &to);
	return to - from;
}

uint32
sift_preagg_cube_skipped_grans(Relation rel, const SiftPreaggPart *pp, int cube)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[cube]; SiftPreaggRead *r = &pp->read[cube]; uint32 skipped = 0;
	sift_preagg_ensure_granule_dir(rel, pp, cd, r);
	for (uint32 g = 0; g < pp->hdr.ngranules; g++) if (r->dir[g + 1] == r->dir[g]) skipped++;
	return skipped;
}

/* A granule of an elided rollup: its stored cells with those of cube 0 it leaves out, whole whatever the read spec asks */
static void
gran_read_filled(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, bool borrow, const SiftPreaggReadSpec *spec,
				 SiftPreaggGran *out)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[cube];
	const uint32 csize = sift_pag_cell_size(cd);
	SiftPreaggGran full;
	SiftPreaggGran stored;
	char	   *cells;

	sift_phase_visit(sift_resource_id(col_preagg_rollup_elide, read_filled_visits, count));
	gran_read_stored(rel, pp, cube, g, false, NULL, &stored);
	*out = stored;
	if (stored.ncells == 0)
		return;
	gran_read_stored(rel, pp, 0, g, false, NULL, &full);
	if (spec != NULL && spec->slice_wlen != NULL)
		*spec->slice_wlen = sift_preagg_gran_wire_len(rel, pp, cube, g) + sift_preagg_gran_wire_len(rel, pp, 0, g);
	if (full.ncells == 0)
	{
		pfree(full.cells);
		return;
	}
	cells = borrow ? borrow_cell_span(&pp->read[cube], GetMemoryChunkContext(pp->read), (Size) (full.ncells + stored.ncells) * csize, &out->span)
		: palloc((Size) (full.ncells + stored.ncells) * csize);
	out->ncells = sift_preagg_rollup_fill(cd, full.cells, full.ncells, stored.cells, stored.ncells, cells);
	if (out->ncells == UINT32_MAX)
		CORRUPT(rel, pp->part, "the cells of a granule of a rollup");
	out->cells = cells;
	out->borrowed = borrow;
	pfree(full.cells);
	pfree(stored.cells);
}

static void
preagg_gran_read_impl(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g,
					  bool borrow, const SiftPreaggReadSpec *spec, SiftPreaggGran *out)
{
	if (cube > 0 && (pp->cube[cube].flags & SIFT_PCUBE_ROLLUP_ELIDED))
		gran_read_filled(rel, pp, cube, g, borrow, spec, out);
	else
		gran_read_stored(rel, pp, cube, g, borrow, spec, out);
}

void sift_preagg_gran_read(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, SiftPreaggGran *out) { preagg_gran_read_impl(rel, pp, cube, g, false, NULL, out); }
void sift_preagg_gran_read_view(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, SiftPreaggGran *out) { preagg_gran_read_impl(rel, pp, cube, g, true, NULL, out); }
void sift_preagg_gran_read_projected(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, const SiftPreaggReadSpec *spec, SiftPreaggGran *out) { preagg_gran_read_impl(rel, pp, cube, g, true, spec, out); }
void sift_preagg_gran_read_projected_owned(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, const SiftPreaggReadSpec *spec, SiftPreaggGran *out) { preagg_gran_read_impl(rel, pp, cube, g, false, spec, out); }

uint8 *
sift_preagg_dist_span_read(Relation rel, const SiftPreaggPart *pp, uint64 off, uint64 len)
{
	uint8	   *out;

	if (len == 0)
		return NULL;
	if (pp->hdr.dist_off == 0 || !sec_within(pp->hdr.dist_off, off, len, pp->sec_len) || !AllocSizeIsValid(len))
		CORRUPT(rel, pp->part, "a set of distinct values");
	out = palloc(len);
	preagg_read(rel, pp, pp->hdr.dist_off + off, len, out);
	return out;
}

uint8 *sift_preagg_dist_read(Relation rel, const SiftPreaggPart *pp, const SiftPreaggDistRef *ref)
{ return sift_preagg_dist_span_read(rel, pp, ref->off, ref->len); }

uint8 *
sift_preagg_gran_dist_read(Relation rel, const SiftPreaggGran *gran, const SiftPreaggDistRef *ref)
{
	if ((ref->mode & SIFT_PDIST_PATCHED) != 0)
	{
		SIFT_INVARIANT(sift_range_within(ref->off, ref->len, gran->dist.len), "patched preagg set within its buffer");
		return ref->len > 0 ? (uint8 *) (gran->dist.data + ref->off) : NULL;
	}
	return sift_preagg_dist_read(rel, gran->pp, ref);
}

void
sift_preagg_gran_dist_batch_read(Relation rel, const SiftPreaggGran *gran,
								 const SiftPreaggDistRef *const *refs, int n, const uint8 **out)
{
	uint64		min_off = PG_UINT64_MAX;
	uint64		max_end = 0;
	int			n_disk = 0;

	for (int i = 0; i < n; i++)
	{
		const SiftPreaggDistRef *ref = refs[i];

		if (ref == NULL || ref->len == 0)
		{
			out[i] = NULL;
			continue;
		}
		if ((ref->mode & SIFT_PDIST_PATCHED) != 0)
		{
			SIFT_INVARIANT(sift_range_within(ref->off, ref->len, gran->dist.len), "patched preagg set within its buffer");
			out[i] = (const uint8 *) (gran->dist.data + ref->off);
			continue;
		}
		out[i] = NULL;
		if ((uint64) ref->off < min_off)
			min_off = ref->off;
		if ((uint64) ref->off + ref->len > max_end)
			max_end = (uint64) ref->off + ref->len;
		n_disk++;
	}
	if (n_disk == 0)
		return;
	{
		const SiftSecDirEntry *sec = sift_part_section(gran->pp->part, gran->pp->sec_tag);
		const uint64 max_span = (sec != NULL && (sec->flags & SIFT_SEC_FLAG_BLOCKED) != 0) ?
			SIFT_SEC_BLOCK_SIZE : PREAGG_SPAN_BYTES;

		if (max_end - min_off <= max_span)
		{
			const uint8 *span = sift_preagg_dist_span_read(rel, gran->pp, min_off, max_end - min_off);

			for (int i = 0; i < n; i++)
			{
				const SiftPreaggDistRef *ref = refs[i];

				if (ref != NULL && ref->len > 0 && (ref->mode & SIFT_PDIST_PATCHED) == 0)
					out[i] = span + (ref->off - min_off);
			}
			return;
		}
		/* Coalesce consecutive on-disk refs into bounded spans */
		for (int i = 0; i < n; )
		{
			const SiftPreaggDistRef *r0 = refs[i];
			uint64		lo,
						hi;
			int			end = i + 1;
			const uint8 *span;

			if (r0 == NULL || r0->len == 0 || (r0->mode & SIFT_PDIST_PATCHED) != 0)
			{
				i++;
				continue;
			}
			lo = r0->off;
			hi = (uint64) r0->off + r0->len;
			while (end < n)
			{
				const SiftPreaggDistRef *rk = refs[end];

				if (rk != NULL && rk->len > 0 && (rk->mode & SIFT_PDIST_PATCHED) == 0)
				{
					const uint64 nlo = Min(lo, (uint64) rk->off);
					const uint64 nhi = Max(hi, (uint64) rk->off + rk->len);

					if (nhi - nlo > max_span)
						break;
					lo = nlo;
					hi = nhi;
				}
				end++;
			}
			span = sift_preagg_dist_span_read(rel, gran->pp, lo, hi - lo);
			for (int k = i; k < end; k++)
			{
				const SiftPreaggDistRef *rk = refs[k];

				if (rk != NULL && rk->len > 0 && (rk->mode & SIFT_PDIST_PATCHED) == 0)
					out[k] = span + (rk->off - lo);
			}
			i = end;
		}
	}
}
