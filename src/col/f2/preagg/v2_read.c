/*
 * col/f2/preagg/v2_read.c - SEC_PREAGG version 2 as the reader and the join of parts see it (col/f2/preagg/v2.h): the header and cubes of a part, the cells of one granule, the sets of
 * distinct values, and the section of parts joined end to end.
 */
#include "core/host.h"

#include "col/f2/part/format.h"
#include "col/f2/preagg/sketch.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/v2_int.h"
#include "col/f2/preagg/v2_soa.h"
#include "core/limits.h"
#include "core/par/arena.h"
#include "core/page_io.h"
#include "core/span.h"

#define PREAGG_SPAN_BYTES (2 * BLCKSZ)
#define CORRUPT(rel, part, what) SIFT_SEG_CORRUPT(rel, (part)->hdr.part_gen, "The pre-aggregate section of a part is damaged: %s.", what)

/* The cubes and the sets of distinct values the header names are inside the len bytes of the section */
static void
check_places(Relation rel, const SiftPart *part, const SiftPreaggSecHdr *hdr, SiftPreaggWireLayout layout, uint64 len)
{
	if (hdr->magic != SIFT_PREAGG_MAGIC || layout == SIFT_PAG_WIRE_INVALID)
		CORRUPT(rel, part, "its header");
	if (hdr->ncubes < 1 || hdr->ncubes > SIFT_PREAGG_MAX_CUBES || hdr->cubes_off % sizeof(uint64) != 0 || hdr->cubes_off > len ||
		(uint64) hdr->ncubes * sift_preagg_layout_cube_desc_size(layout) > len - hdr->cubes_off)
		CORRUPT(rel, part, "its cubes");
	if (hdr->dist_off > len)
		CORRUPT(rel, part, "its distinct values");
}

static void
check_cubes(Relation rel, const SiftPart *part, uint16 tag, const SiftPreaggSecHdr *hdr, SiftPreaggWireLayout layout,
			const SiftPreaggCubeDesc *cube, uint64 len, int nvirtual)
{
	const bool	narrow = layout == SIFT_PAG_WIRE_LEGACY_V2;
	const uint8 max_dims = narrow ? SIFT_PREAGG_V2_MAX_DIMS : SIFT_PREAGG_MAX_DIMS;
	const uint8 max_meas = narrow ? SIFT_PREAGG_V2_MAX_MEAS : SIFT_PREAGG_MAX_MEAS;
	const uint8 max_dist = narrow ? SIFT_PREAGG_V2_MAX_DIST : SIFT_PREAGG_MAX_DIST;
	const uint8 max_sketches = narrow ? SIFT_PREAGG_V2_MAX_SKETCHES : SIFT_PREAGG_MAX_SKETCHES;

	if (hdr->magic != SIFT_PREAGG_MAGIC || !sift_preagg_version_ok(hdr->version) || hdr->ncubes < 1 || hdr->ncubes > SIFT_PREAGG_MAX_CUBES ||
		(tag == SEC_PREAGG_ROLLUP ? hdr->ngranules < 1 : hdr->ngranules != part->hdr.ngranules))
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
		for (int m = 0; m < cd->nmeasures; m++)
			if (cd->meas_leaf[m] >= part->hdr.ncols)
				CORRUPT(rel, part, "a measure of a cube");
		for (int d = 0; d < cd->ndistinct; d++)
			if (cd->dist_leaf[d] >= part->hdr.ncols)
				CORRUPT(rel, part, "a distinct column of a cube");
		if ((cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) && (!(cd->flags & SIFT_PCUBE_ELEM_ENUM) || !cd->bin_meas))
			CORRUPT(rel, part, "non-null enum counts without a bucketed enum cube");
		if ((cd->flags & SIFT_PCUBE_ELEM_ENUM) &&
			(!(cd->flags & SIFT_PCUBE_PER_FACT) || cd->enum_leaf >= part->hdr.ncols))
			CORRUPT(rel, part, "an enum column of a cube");
	}
}

static void
check_sketches(Relation rel, const SiftPart *part, const SiftPreaggCubeDesc *cd, const SiftPreaggSketchSpec *sketches)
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
	check_places(rel, part, &pp->hdr, pp->wire_layout, len);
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
	check_cubes(rel, part, tag, &pp->hdr, pp->wire_layout, pp->cube, len, nvirtual);
	for (int k = 0; k < pp->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &pp->cube[k];
		const Size bytes = cd->nsketches * sizeof(SiftPreaggSketchSpec);
		if (bytes == 0) continue;
		preagg_read(rel, pp, cd->cells_off - bytes, bytes, pp->sketches[k]);
		check_sketches(rel, part, cd, pp->sketches[k]);
	}
	pp->read = palloc0_array(SiftPreaggRead, pp->hdr.ncubes);
	return pp;
}

SiftPreaggPart *
sift_preagg_part_open(Relation rel, const SiftPart *part)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_PREAGG);

	return sec ? sift_preagg_part_open_embedded(rel, part, SEC_PREAGG, 0, sift_part_section_length(rel, part, sec), 0) : NULL;
}

/* [base + off, + len) lies within a section of slen bytes, by comparisons that cannot wrap */
static bool
sec_within(uint64 base, uint64 off, uint64 len, uint64 slen)
{
	return base <= slen && sift_range_within(off, len, slen - base);
}

static void
check_granule_dir(Relation rel, const SiftPart *part, const SiftPreaggCubeDesc *cd, SiftPreaggWireLayout layout,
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

static void
ensure_granule_dir(Relation rel, const SiftPreaggPart *pp, const SiftPreaggCubeDesc *cd, SiftPreaggRead *r)
{
	if (r->dir != NULL)
		return;
	Size		bytes = ((Size) pp->hdr.ngranules + 1) * sizeof(uint32);
	r->dir = MemoryContextAlloc(GetMemoryChunkContext(pp->read), bytes);
	preagg_read(rel, pp, cd->gran_dir_off, bytes, r->dir);
	check_granule_dir(rel, pp->part, cd, pp->wire_layout, r->dir, pp->hdr.ngranules, pp->sec_len);
}

static void
preagg_gran_read_impl(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g,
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
	ensure_granule_dir(rel, pp, cd, r);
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
		uint8 peek[256]; uint32 need = 0; bool pruned = false, exceeded = false;
		preagg_read(rel, pp, from, Min(wlen, sizeof(peek)), peek);
		if (!sift_preagg_soa_try_skip(cd, peek, (size_t) Min(wlen, sizeof(peek)), wlen, spec, &need, &pruned, &exceeded))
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
		if (r->span == NULL || r->span->refs > 1 || r->span->cap < PREAGG_SPAN_BYTES)
		{
			sift_preagg_span_unref(r->span);
			r->span = MemoryContextAlloc(GetMemoryChunkContext(pp->read), offsetof(SiftPreaggSpan, data) + PREAGG_SPAN_BYTES);
			r->span->refs = 1; r->span->cap = PREAGG_SPAN_BYTES; r->span->owned = NULL;
		}
		for (uint32 j = g + 2; j <= pp->hdr.ngranules; j++)
		{
			uint64 next = cd->cells_off + (!byte_dir ? (uint64) r->dir[j] * wsize : (uint64) r->dir[j]);
			if (next < end || next - from > PREAGG_SPAN_BYTES || next > pp->sec_len) break;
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
	ensure_granule_dir(rel, pp, cd, r);
	sift_pag_layout_gran_wire_range(cd, pp->wire_layout, r->dir, g, &from, &to);
	return to - from;
}

uint32
sift_preagg_cube_skipped_grans(Relation rel, const SiftPreaggPart *pp, int cube)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[cube]; SiftPreaggRead *r = &pp->read[cube]; uint32 skipped = 0;
	ensure_granule_dir(rel, pp, cd, r);
	for (uint32 g = 0; g < pp->hdr.ngranules; g++) if (r->dir[g + 1] == r->dir[g]) skipped++;
	return skipped;
}

void sift_preagg_gran_read(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, SiftPreaggGran *out) { preagg_gran_read_impl(rel, pp, cube, g, false, NULL, out); }
void sift_preagg_gran_read_view(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, SiftPreaggGran *out) { preagg_gran_read_impl(rel, pp, cube, g, true, NULL, out); }
void sift_preagg_gran_read_projected(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, const SiftPreaggReadSpec *spec, SiftPreaggGran *out) { preagg_gran_read_impl(rel, pp, cube, g, true, spec, out); }

bool
sift_preagg_gran_exceeds_budget(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g,
								const SiftPreaggReadSpec *spec)
{
	const SiftPreaggCubeDesc *cd;
	SiftPreaggRead *r;
	const SiftPreaggWireLayout layout = pp->wire_layout;
	const bool	byte_dir = sift_pag_layout_is_byte_dir(layout);
	uint64		from, to, wlen;

	SIFT_INVARIANT(cube >= 0 && cube < pp->hdr.ncubes, "preagg cube %d of %d", cube, pp->hdr.ncubes);
	if (spec == NULL || spec->max_stored_work <= 0.0)
		return false;
	cd = &pp->cube[cube];
	r = &pp->read[cube];
	if (g >= pp->hdr.ngranules)
		CORRUPT(rel, pp->part, "a granule number");
	ensure_granule_dir(rel, pp, cd, r);
	sift_pag_layout_gran_wire_range(cd, layout, r->dir, g, &from, &to);
	wlen = to - from;
	if (wlen == 0)
		return false;
	if (spec->slice_wlen != NULL)
		*spec->slice_wlen = wlen;
	if (!byte_dir)
	{
		const uint32 ncells = r->dir[g + 1] - r->dir[g];
		const double work = (double) ncells * spec->cell_work;

		if (ncells >= 64 && work >= spec->max_stored_work)
		{
			if (spec->budget_work != NULL)
				*spec->budget_work = work;
			if (spec->budget_all_blocks != NULL)
				*spec->budget_all_blocks = true;
			return true;
		}
		return false;
	}
	if (layout == SIFT_PAG_WIRE_SOA)
	{
		uint8		peek[256];
		uint32		need = 0;
		bool		pruned = false,
					exceeded = false;
		const uint8 *hdr = peek;
		size_t		hdr_len;

		SIFT_INVARIANT(spec->bound_mask == 0, "budget check expects unpruned full-granule spec");
		if (r->span != NULL && from >= r->from && to <= r->to)
		{
			hdr = (const uint8 *) (r->span->data + (from - r->from));
			hdr_len = (size_t) wlen;
		}
		else
		{
			hdr_len = (size_t) Min(wlen, sizeof(peek));
			preagg_read(rel, pp, from, hdr_len, peek);
		}
		if (!sift_preagg_soa_try_skip(cd, hdr, hdr_len, wlen, spec, &need, &pruned, &exceeded))
			CORRUPT(rel, pp->part, "the cells of a granule");
		return exceeded;
	}
	return false;
}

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
	if (max_end - min_off <= PREAGG_SPAN_BYTES)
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

				if (nhi - nlo > PREAGG_SPAN_BYTES)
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

uint32
sift_preagg_distinct_unpack(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *values,
						   uint8 *mult, uint32 cap)
{
	const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;
	const uint8 *counts = NULL;
	SiftSpan span = sift_span_make(bytes, ref->len);
	SiftSpan value;
	uint32 n = 0;
	bool all_one = false;
	bool use_fixed = (mode == SIFT_PDIST_I64_FIXED);
	int64 last = 0;

	if (mode == SIFT_PDIST_INLINE_I64)
	{
		if (ref->len != 0 || ref->count == 0 || ref->count > 3)
			return UINT32_MAX;
		if (cap > 0)
		{
			if (values != NULL)
				values[0] = (int32) ref->off;
			if (mult != NULL)
				mult[0] = ref->count;
		}
		return 1;
	}
	if (mode == SIFT_PDIST_I64_LIST)
	{
		const uint32 mb = (ref->count + 3) / 4;

		if (ref->count == 0 || ref->count > SIFT_PAG_DIST_LIST_MAX ||
			(uint64) ref->count * sizeof(int64) + mb > ref->len)
			return UINT32_MAX;
		for (uint32 i = 0; i < ref->count; i++)
		{
			const uint8 c = (bytes[ref->count * sizeof(int64) + (i >> 2)] >> ((i & 3) * 2)) & 3;

			if (i < cap)
			{
				if (values != NULL)
					memcpy(&values[i], bytes + i * sizeof(int64), sizeof(int64));
				if (mult != NULL)
					mult[i] = c;
			}
		}
		return Min((uint32) ref->count, cap + 1);
	}
	if (mode == SIFT_PDIST_I64_DELTA_C)
	{
		uint8		hdr;
		uint32		nmult;

		if (!sift_span_try_read_u8(&span, &hdr))
			return UINT32_MAX;
		all_one = (hdr & SIFT_PDIST_C_ALL_ONE) != 0;
		use_fixed = (hdr & SIFT_PDIST_C_FIXED) != 0;
		n = hdr >> 2;
		if (n == 0 && !sift_span_try_read_varint32(&span, &n))
			return UINT32_MAX;
		if (n == 0 || n > SIFT_PAG_DIST_PACKED_MAX || (ref->count != 0 && n <= 255 && n != ref->count))
			return UINT32_MAX;
		nmult = all_one ? 0 : (n + 3) / 4;
		if (span.len < nmult)
			return UINT32_MAX;
		span.len -= nmult;
		counts = span.ptr + span.len;
	}
	else
	{
		uint16		n16;

		if (!sift_span_try_take(&span, sizeof(n16), &value))
			return UINT32_MAX;
		memcpy(&n16, value.ptr, sizeof(n16));
		n = n16;
		if (n <= SIFT_PAG_DIST_LIST_MAX || n > SIFT_PAG_DIST_PACKED_MAX ||
			span.len < sizeof(int64) + (n + 3) / 4)
			return UINT32_MAX;
		span.len -= (n + 3) / 4;
		counts = span.ptr + span.len;
	}
	for (uint32 i = 0; i < n; i++)
	{
		const uint8 count = all_one ? 1 : ((counts[i >> 2] >> ((i & 3) * 2)) & 3);
		int64 v;

		if (use_fixed)
		{
			if (!sift_span_try_take(&span, sizeof(v), &value))
				return UINT32_MAX;
			memcpy(&v, value.ptr, sizeof(v));
		}
		else if (i == 0 && mode == SIFT_PDIST_I64_DELTA_C)
		{
			uint64		z;

			if (!sift_span_try_read_varint(&span, &z))
				return UINT32_MAX;
			v = sift_unzigzag(z);
		}
		else if (i != 0)
		{
			uint64		delta;

			if (!sift_span_try_read_varint(&span, &delta))
				return UINT32_MAX;
			v = (int64) ((uint64) last + delta);
		}
		else
		{
			if (!sift_span_try_take(&span, sizeof(v), &value))
				return UINT32_MAX;
			memcpy(&v, value.ptr, sizeof(v));
		}
		if ((i != 0 && v <= last) || count == 0)
			return UINT32_MAX;
		last = v;
		if (i < cap)
		{
			if (values != NULL)
				values[i] = v;
			if (mult != NULL)
				mult[i] = count;
		}
	}
	return span.len != 0 ? UINT32_MAX : Min(n, cap + 1);
}

uint32
sift_preagg_dist_decode(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *out, uint32 cap)
{
	uint32		n = 0;

	switch (ref->mode & SIFT_PDIST_MODE_MASK)
	{
		case SIFT_PDIST_U32_LIST:
			for (uint32 i = 0; i < ref->len / sizeof(uint32); i++)
			{
				uint32		v;

				memcpy(&v, bytes + i * sizeof(v), sizeof(v));
				if (n == cap)
					return cap + 1;
				out[n++] = v;
			}
			break;
		case SIFT_PDIST_I64_LIST:
			{
				const uint32 count = ref->count;
				const uint32 mb = (count + 3) / 4;

				if (count > SIFT_PAG_DIST_LIST_MAX || (uint64) count * sizeof(int64) + mb > ref->len)
					return UINT32_MAX;
				for (uint32 i = 0; i < count; i++)
				{
					const uint8 m = (bytes[count * sizeof(int64) + (i >> 2)] >> ((i & 3) * 2)) & 3;

					if (m == 0)
						continue;
					if (n == cap)
						return cap + 1;
					memcpy(&out[n++], bytes + i * sizeof(int64), sizeof(int64));
				}
				break;
			}
		case SIFT_PDIST_INLINE_I64:
			if (cap == 0)
				return 1;
			out[0] = (int32) ref->off;
			return 1;
		case SIFT_PDIST_INLINE_U32:
			if (cap == 0)
				return 1;
			out[0] = (int64) ref->off;
			return 1;
		case SIFT_PDIST_I64_DELTA:
		case SIFT_PDIST_I64_FIXED:
		case SIFT_PDIST_I64_DELTA_C:
			return sift_preagg_distinct_unpack(ref, bytes, out, NULL, cap);
		case SIFT_PDIST_DICT_BM:
			for (uint32 i = 0; i < ref->len; i++)
				for (uint32 bits = bytes[i]; bits != 0; bits &= bits - 1)
				{
					if (n == cap)
						return cap + 1;
					out[n++] = (int64) i * 8 + __builtin_ctz(bits);
				}
			break;
		default:
			break;
	}
	return n;
}

uint32
sift_preagg_dist_values(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *out, uint32 cap)
{
	const uint32 n = sift_preagg_dist_decode(ref, bytes, out, cap);

	if (n == UINT32_MAX)
		SIFT_FAIL_CORRUPT("sift: a list of distinct values is longer than its bytes");
	return n;
}

bool
sift_preagg_same_cube(const SiftPreaggCubeDesc *a, const SiftPreaggCubeDesc *b)
{
	return ((a->flags ^ b->flags) & (SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM | SIFT_PCUBE_ELEM_ENUM_NN)) == 0 &&
		(!(a->flags & SIFT_PCUBE_ELEM_ENUM) || a->enum_leaf == b->enum_leaf) &&
		a->ndims == b->ndims && a->nmeasures == b->nmeasures && a->ndistinct == b->ndistinct && a->nsketches == b->nsketches && a->max_groups_per_gran == b->max_groups_per_gran &&
		memcmp(a->dim_leaf, b->dim_leaf, sizeof(a->dim_leaf)) == 0 && memcmp(a->dim_kind, b->dim_kind, sizeof(a->dim_kind)) == 0 &&
		memcmp(a->meas_kind, b->meas_kind, sizeof(a->meas_kind)) == 0 && memcmp(a->meas_leaf, b->meas_leaf, sizeof(a->meas_leaf)) == 0 &&
		memcmp(a->dist_leaf, b->dist_leaf, sizeof(a->dist_leaf)) == 0 && a->bin_meas == b->bin_meas && memcmp(a->bin_cut, b->bin_cut, sizeof(a->bin_cut)) == 0;
}

bool
sift_preagg_copy_sketches(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *group, const char *sec, uint64 len, SiftPartBuf *data)
{
	const SiftPreaggSecHdr *hdr = (const SiftPreaggSecHdr *) sec;

	for (int s = 0; s < cd->nsketches; s++)
	{
		SiftPreaggSketchRef *ref = (SiftPreaggSketchRef *) sift_pag_sketch(cd, group, s);
		const uint32 off = ref->off;

		if (ref->len == 0)
			continue;
		if (hdr->dist_off == 0 || !sec_within(hdr->dist_off, off, ref->len, len))
			return false;
		ref->off = (uint32) data->len;
		sift_part_buf_append(data, sec + hdr->dist_off + off, ref->len);
	}
	return true;
}

/* The cells of granule g of a cube with the sets of distinct values they name, appended to cells and dist: the bytes they take in the section */
static uint64
copy_cells(Relation rel, const SiftPart *part, const char *sec, uint64 slen, SiftPreaggWireLayout layout,
		   const SiftPreaggCubeDesc *cd, const uint32 *pf, uint32 g, SiftPartBuf *cells, SiftPartBuf *dist)
{
	const SiftPreaggSecHdr *hdr = (const SiftPreaggSecHdr *) sec;
	const uint32 wsize = sift_pag_layout_wire_cell_size(cd, layout);
	const uint32 size = sift_pag_cell_size(cd);
	const uint32 nd = sift_pag_cell_ndist(cd);
	const uint64 before = cells->len + dist->len;
	const uint64 cbase = cells->len;
	uint32		ncells = 0;

	if (!sift_pag_layout_gran_wire_ok(cd, layout, pf, g, slen))
		CORRUPT(rel, part, "the cells of a granule");
	if (!sift_pag_layout_is_byte_dir(layout))
	{
		ncells = pf[g + 1] - pf[g];
		sift_part_buf_reserve(cells, cbase + (uint64) ncells * size);
		sift_preagg_layout_cells_unpack(cd, layout, sec + cd->cells_off + (uint64) pf[g] * wsize,
										cells->data + cbase, ncells);
		cells->len = cbase + (uint64) ncells * size;
	}
	else if (layout == SIFT_PAG_WIRE_SOA)
	{
		if (!sift_preagg_soa_gran_unpack_into(cd, sec + cd->cells_off + pf[g], pf[g + 1] - pf[g], cells, &ncells))
			CORRUPT(rel, part, "the cells of a granule");
	}
	else if (!sift_preagg_gran_unpack_into(cd, sec + cd->cells_off + pf[g], pf[g + 1] - pf[g], cells, &ncells))
		CORRUPT(rel, part, "the cells of a granule");
	for (uint32 i = 0; i < ncells; i++)
	{
		SiftPreaggGroupHdr *group = (SiftPreaggGroupHdr *) (cells->data + cbase + (uint64) i * size);
		SiftPreaggDistRef *ref;

		if (!sift_preagg_copy_sketches(cd, group, sec, slen, dist))
			CORRUPT(rel, part, "a sketch of a preagg cell");
		ref = (SiftPreaggDistRef *) sift_pag_dist(cd, group, 0);
		for (uint32 d = 0; d < nd; d++)
		{
			const uint32 off = ref[d].off;

			if (ref[d].len == 0)
				continue;
			if (hdr->dist_off == 0 || !sec_within(hdr->dist_off, off, ref[d].len, slen))
				CORRUPT(rel, part, "a set of distinct values");
			ref[d].off = (uint32) dist->len;
			sift_part_buf_append(dist, sec + hdr->dist_off + off, ref[d].len);
		}
	}
	return cells->len + dist->len - before;
}

bool
sift_preagg_v2_copy_granule(SiftPreaggBuild *b, Relation rel, const SiftPreaggPart *src, const char *sec,
						   uint32 from, uint32 to, const SiftGranuleDesc *gd, SiftPreaggCopyKey map_key, void *arg)
{
	MemoryContext old = MemoryContextSwitchTo(b->cx);
	bool complete = true;

	SIFT_INVARIANT(src->hdr.ncubes == b->plan.ncubes, "the rebuilt preaggregate keeps its cube count");
	sift_preagg_budget_add_granule(b->budget, gd->data_len, gd->nrows, b->plan.ncols);
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &src->cube[k];
		const uint32 *dir = (const uint32 *) (sec + cd->gran_dir_off);
		const uint64 at = b->cells[k].len, dat = b->dist.len;
		const uint32 csize = sift_pag_cell_size(cd);
		const bool elements = (cd->flags & SIFT_PCUBE_ELEMENTS) != 0;
		const bool exempt = (b->plan.exempt >> k) & 1;
		uint64 bytes;
		uint64 ncells;
		bool fits;

		SIFT_INVARIANT(csize == sift_pag_cell_size(&b->plan.cube[k]), "the rebuilt preaggregate keeps its cube cell size");
		b->first[k][to] = b->ncells[k];
		bytes = copy_cells(rel, src->part, sec, src->sec_len, src->wire_layout, cd, dir, from, &b->cells[k], &b->dist);
		ncells = b->cells[k].len / csize;
		fits = sift_preagg_v2_cells_fit(b->plan.ncubes, b->plan.cube, b->ng, b->cells, &b->dist, ncells) &&
			(exempt ? sift_preagg_v2_exempt_fits(b->budget, bytes) : sift_preagg_v2_fits(b->budget, elements, bytes));
		if (fits && map_key != NULL)
			for (uint64 i = at; fits && i < b->cells[k].len; i += csize)
			{
				SiftPreaggGroupHdr *group = (SiftPreaggGroupHdr *) (b->cells[k].data + i);

				for (int d = 0; fits && d < cd->ndims; d++)
					if (!(group->dim_null_mask & (1 << d)) &&
						(cd->dim_leaf[d] >= SIFT_DERIVED_LEAF_BASE || cd->dim_kind[d] == SIFT_PDIM_DICT32))
						fits = map_key(arg, cd->dim_leaf[d], &group->keys[d]);
			}
		if (fits)
		{
			sift_preagg_budget_use(b->budget, exempt, elements, bytes);
			b->ncells[k] = ncells;
			b->cube_flags[k] |= cd->flags & SIFT_PCUBE_NULL_GROUPS;
		}
		else
		{
			b->cells[k].len = at;
			b->dist.len = dat;
		}
		b->first[k][to + 1] = b->ncells[k];
		complete &= fits;
	}
	MemoryContextSwitchTo(old);
	return complete;
}

bool
sift_preagg_v2_put_granule_cells(SiftPreaggBuild *b, int cube, uint32 to,
								 const void *cells, uint32 ncells, uint8 extra_flags,
								 const SiftGranuleDesc *gd)
{
	MemoryContext old = MemoryContextSwitchTo(b->cx);
	const SiftPreaggCubeDesc *cd = &b->plan.cube[cube];
	const uint32 csize = sift_pag_cell_size(cd);
	const uint64 bytes = (uint64) ncells * csize;
	const bool	elements = (cd->flags & SIFT_PCUBE_ELEMENTS) != 0;
	const bool	exempt = (b->plan.exempt >> cube) & 1;
	const uint64 at = b->cells[cube].len;
	bool		fits;

	if (cube == 0 && gd != NULL)
		sift_preagg_budget_add_granule(b->budget, gd->data_len, gd->nrows, b->plan.ncols);
	b->first[cube][to] = b->ncells[cube];
	if (bytes > 0)
		sift_part_buf_append(&b->cells[cube], cells, bytes);
	fits = sift_preagg_v2_cells_fit(b->plan.ncubes, b->plan.cube, b->ng, b->cells, &b->dist, b->ncells[cube] + ncells) &&
		(exempt ? sift_preagg_v2_exempt_fits(b->budget, bytes) : sift_preagg_v2_fits(b->budget, elements, bytes));
	if (fits)
	{
		sift_preagg_budget_use(b->budget, exempt, elements, bytes);
		b->ncells[cube] += ncells;
		b->cube_flags[cube] |= extra_flags & SIFT_PCUBE_NULL_GROUPS;
	}
	else
		b->cells[cube].len = at;
	b->first[cube][to + 1] = b->ncells[cube];
	MemoryContextSwitchTo(old);
	return fits;
}

/*
 * The cells of the first part are kept as they are; those of the parts after it are kept while the cubes of the joined part stay within the budget of a part (SiftPreaggBudget) over the bytes of
 * its granules so far, as if it had been written whole: a granule a cube leaves out is marked in dir (SIFT_GDESC_PREAGG_SKIP)
 */
bool
sift_preagg_v2_cells_fit(int ncubes, const SiftPreaggCubeDesc *cube, uint32 ng, const SiftPartBuf *cells, const SiftPartBuf *dist, uint64 ncells)
{
	const uint64 off_max = (uint64) sift_limit(preagg_off_max, SIFT_PREAGG_MAX_OFF);
	const uint64 dir_bytes = MAXALIGN(((uint64) ng + 1) * sizeof(uint32));
	uint64		dir_off = sizeof(SiftPreaggSecHdr) + (uint64) ncubes * sizeof(SiftPreaggCubeDesc);
	uint64		total;

	for (int j = 0; j < ncubes - 1; j++)
		dir_off += dir_bytes + cube[j].nsketches * sizeof(SiftPreaggSketchSpec) + cells[j].len;
	total = dir_off + (ncubes > 0 ? dir_bytes + cube[ncubes - 1].nsketches * sizeof(SiftPreaggSketchSpec) + cells[ncubes - 1].len : 0) + dist->len;
	return ncells <= PG_UINT32_MAX && dist->len <= off_max && dir_off <= off_max &&
		total <= PG_UINT32_MAX && total <= SIFT_PAG_AGG_CAP;
}

void *
sift_preagg_v2_join(Relation rel, SiftPart *const *src, int n, SiftGranuleDesc *dir, const SiftPreaggDecl *decl, uint64 *len)
{
	SiftPreaggSecHdr h0 = {0};
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	SiftPreaggSketchSpec sketches[SIFT_PREAGG_MAX_CUBES][SIFT_PREAGG_MAX_SKETCHES];
	SiftPartBuf cells[SIFT_PREAGG_MAX_CUBES] = {{0}},
				dist = {0};
	uint32	   *first[SIFT_PREAGG_MAX_CUBES] = {0};
	uint32		ng = 0,
				goff = 0,
				flags = 0;
	SiftPreaggBudget budget = {.slack = SIFT_PAG_BUDGET_SLACK};
	void	   *out = NULL;

	for (int i = 0; i < n; i++)
	{
		SIFT_INVARIANT(ng <= PG_UINT32_MAX - src[i]->hdr.ngranules, "joined granules fit 32 bits");
		ng += src[i]->hdr.ngranules;
	}
	for (int i = 0; i < n; i++)
	{
		uint64		slen;
		char	   *sec = sift_part_read_section(rel, src[i], SEC_PREAGG, &slen);
		const SiftPreaggSecHdr *hdr = (const SiftPreaggSecHdr *) sec;
		SiftPreaggCubeDesc cd[SIFT_PREAGG_MAX_CUBES];
		SiftPreaggWireLayout layout;
		uint32		cd_size;

		if (sec == NULL || slen < sizeof(*hdr))
			CORRUPT(rel, src[i], "its size");
		layout = sift_preagg_wire_layout_buf(sec, slen);
		check_places(rel, src[i], hdr, layout, slen);
		cd_size = sift_preagg_layout_cube_desc_size(layout);
		for (int k = 0; k < hdr->ncubes; k++)
			sift_preagg_layout_cube_desc_unpack(layout, sec + hdr->cubes_off + (uint64) k * cd_size, &cd[k]);
		check_cubes(rel, src[i], SEC_PREAGG, hdr, layout, cd, slen, 0);
		if (i == 0)
		{
			h0 = *hdr;
			memcpy(cube, cd, hdr->ncubes * sizeof(SiftPreaggCubeDesc));
			for (int k = 0; k < hdr->ncubes; k++)
				first[k] = palloc0(((Size) ng + 1) * sizeof(uint32));
		}
		else if (hdr->ncubes != h0.ncubes)
		{
			pfree(sec);
			goto done;
		}
		flags |= hdr->flags;
		for (int k = 0; k < h0.ncubes; k++)
		{
			const uint32 *pf = (const uint32 *) (sec + cd[k].gran_dir_off);

			const Size bytes = cd[k].nsketches * sizeof(SiftPreaggSketchSpec);
			const SiftPreaggSketchSpec *spec = (const SiftPreaggSketchSpec *) (sec + cd[k].cells_off - bytes);

			check_sketches(rel, src[i], &cd[k], spec);
			if (i == 0)
				memcpy(sketches[k], spec, bytes);
			if (!sift_preagg_same_cube(&cd[k], &cube[k]) || memcmp(sketches[k], spec, bytes) != 0)
			{
				pfree(sec);
				goto done;
			}
			check_granule_dir(rel, src[i], &cd[k], layout, pf, hdr->ngranules, slen);
			cube[k].flags |= cd[k].flags;
		}
		for (uint32 g = 0; g < hdr->ngranules; g++)
		{
			budget.data += dir[goff + g].data_len;
			for (int k = 0; k < h0.ncubes; k++)
			{
				const uint32 *pf = (const uint32 *) (sec + cd[k].gran_dir_off);
				const bool	elements = (cd[k].flags & SIFT_PCUBE_ELEMENTS) != 0;
				const bool	exempt = sift_preagg_cube_declared(decl, &cd[k]);
				const uint32 csize = sift_pag_cell_size(&cd[k]);
				const uint64 at = cells[k].len,
							dat = dist.len;
				uint64		bytes;

				first[k][goff + g] = (uint32) (at / csize);
				if (pf[g] == pf[g + 1])
					continue;
				bytes = copy_cells(rel, src[i], sec, slen, layout, &cd[k], pf, g, &cells[k], &dist);
				if (!sift_preagg_v2_cells_fit(h0.ncubes, cube, ng, cells, &dist, cells[k].len / csize) ||
					(i > 0 && !(exempt ? sift_preagg_v2_exempt_fits(&budget, bytes)
								: sift_preagg_v2_fits(&budget, elements, bytes))))
				{
					cells[k].len = at;
					dist.len = dat;
					dir[goff + g].flags |= SIFT_GDESC_PREAGG_SKIP;
				}
				else
					sift_preagg_budget_use(&budget, exempt, elements, bytes);
			}
		}
		goff += hdr->ngranules;
		pfree(sec);
	}
	for (int k = 0; k < h0.ncubes; k++)
		first[k][ng] = (uint32) (cells[k].len / sift_pag_cell_size(&cube[k]));
	out = sift_preagg_v2_assemble(h0.ncubes, cube, sketches, ng, flags, first, cells, &dist, len);
done:
	for (int k = 0; k < h0.ncubes; k++)
	{
		sift_part_buf_free(&cells[k]);
		if (first[k] != NULL)
			pfree(first[k]);
	}
	sift_part_buf_free(&dist);
	return out;
}
