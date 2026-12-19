/*
 * col/f2/preagg/v2_join.c - copying and joining SEC_PREAGG version 2 sections end to end (col/f2/preagg/v2.h).
 */
#include "core/host.h"

#include "col/f2/part/format.h"
#include "col/f2/preagg/sketch.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/v2_int.h"
#include "col/f2/preagg/v2_soa.h"
#include "core/bounds.h"
#include "core/limits.h"
#include "core/par/arena.h"
#include "core/page_io.h"
#include "core/span.h"

#define CORRUPT(rel, part, what) SIFT_SEG_CORRUPT(rel, (part)->hdr.part_gen, "The pre-aggregate section of a part is damaged: %s.", what)

static inline bool
join_sec_within(uint64 base, uint64 off, uint64 len, uint64 slen)
{
	return base <= slen && sift_range_within(off, len, slen - base);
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
		if (hdr->dist_off == 0 || !join_sec_within(hdr->dist_off, off, ref->len, len))
			return false;
		ref->off = (uint32) data->len;
		sift_part_buf_append(data, sec + hdr->dist_off + off, ref->len);
	}
	return true;
}

/* The cells of granule g of a cube with the sets of distinct values they name, appended to cells and dist: the bytes they take in the section */
static uint64
copy_cells(Relation rel, const SiftPart *part, const char *sec, uint64 slen, SiftPreaggWireLayout layout,
		   const SiftPreaggCubeDesc *cubes, int k, uint32 g, SiftPartBuf *cells, SiftPartBuf *dist)
{
	const SiftPreaggSecHdr *hdr = (const SiftPreaggSecHdr *) sec;
	const SiftPreaggCubeDesc *cd = &cubes[k];
	const uint32 size = sift_pag_cell_size(cd);
	const uint32 nd = sift_pag_cell_ndist(cd);
	const uint64 before = cells->len + dist->len;
	const uint64 cbase = cells->len;
	uint32		ncells = 0;

	if (!sift_preagg_sec_gran_cells(sec, slen, layout, cubes, k, g, cells, &ncells))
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
			if (hdr->dist_off == 0 || !join_sec_within(hdr->dist_off, off, ref[d].len, slen))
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
	MemoryContext old;
	bool complete = true;

	sift_preagg_build_seal(b, to);
	old = MemoryContextSwitchTo(b->cx);
	SIFT_INVARIANT(src->hdr.ncubes == b->plan.ncubes, "the rebuilt preaggregate keeps its cube count");
	sift_preagg_budget_add_granule(b->budget, gd->data_len, gd->nrows, b->plan.ncols);
	for (int k = 0; k < b->plan.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &src->cube[k];
		const uint64 at = b->cells[k].len, dat = b->dist.len;
		const uint32 csize = sift_pag_cell_size(cd);
		const bool elements = (cd->flags & SIFT_PCUBE_ELEMENTS) != 0;
		const bool exempt = (b->plan.exempt >> k) & 1;
		uint64 bytes;
		uint64 ncells;
		bool fits;

		SIFT_INVARIANT(csize == sift_pag_cell_size(&b->plan.cube[k]), "the rebuilt preaggregate keeps its cube cell size");
		b->first[k][to] = b->ncells[k];
		bytes = copy_cells(rel, src->part, sec, src->sec_len, src->wire_layout, src->cube, k, from, &b->cells[k], &b->dist);
		ncells = b->ncells[k] + (b->cells[k].len - at) / csize;
		fits = sift_preagg_build_fits(b, b->ng, &b->dist, k, b->cells[k].len - at, ncells) &&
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
	MemoryContext old;
	const SiftPreaggCubeDesc *cd = &b->plan.cube[cube];
	const uint32 csize = sift_pag_cell_size(cd);
	const uint64 bytes = (uint64) ncells * csize;
	const bool	elements = (cd->flags & SIFT_PCUBE_ELEMENTS) != 0;
	const bool	exempt = (b->plan.exempt >> cube) & 1;
	uint64		at;
	bool		fits;

	sift_preagg_build_seal(b, to);
	old = MemoryContextSwitchTo(b->cx);
	at = b->cells[cube].len;
	if (cube == 0 && gd != NULL)
		sift_preagg_budget_add_granule(b->budget, gd->data_len, gd->nrows, b->plan.ncols);
	b->first[cube][to] = b->ncells[cube];
	if (bytes > 0)
		sift_part_buf_append(&b->cells[cube], cells, bytes);
	fits = sift_preagg_build_fits(b, b->ng, &b->dist, cube, bytes, b->ncells[cube] + ncells) &&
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
sift_preagg_v2_bytes_fit(int ncubes, const SiftPreaggCubeDesc *cube, uint32 ng, const uint64 *cell_bytes, uint64 dist_len, uint64 ncells)
{
	const uint64 off_max = (uint64) sift_limit(preagg_off_max, SIFT_PREAGG_MAX_OFF);
	const uint64 dir_bytes = MAXALIGN(((uint64) ng + 1) * sizeof(uint32));
	uint64		dir_off = sizeof(SiftPreaggSecHdr) + (uint64) ncubes * sizeof(SiftPreaggCubeDesc);
	uint64		total;

	for (int j = 0; j < ncubes - 1; j++)
		dir_off += dir_bytes + cube[j].nsketches * sizeof(SiftPreaggSketchSpec) + cell_bytes[j];
	total = dir_off + (ncubes > 0 ? dir_bytes + cube[ncubes - 1].nsketches * sizeof(SiftPreaggSketchSpec) + cell_bytes[ncubes - 1] : 0) + dist_len;
	return ncells <= PG_UINT32_MAX && dist_len <= off_max && dir_off <= off_max &&
		total <= PG_UINT32_MAX && total <= SIFT_PAG_AGG_CAP;
}

bool
sift_preagg_v2_cells_fit(int ncubes, const SiftPreaggCubeDesc *cube, uint32 ng, const SiftPartBuf *cells, const SiftPartBuf *dist, uint64 ncells)
{
	uint64		bytes[SIFT_PREAGG_MAX_CUBES];

	for (int j = 0; j < ncubes; j++)
		bytes[j] = cells[j].len;
	return sift_preagg_v2_bytes_fit(ncubes, cube, ng, bytes, dist->len, ncells);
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
		sift_preagg_check_places(rel, src[i], hdr, layout, slen);
		cd_size = sift_preagg_layout_cube_desc_size(layout);
		for (int k = 0; k < hdr->ncubes; k++)
			sift_preagg_layout_cube_desc_unpack(layout, sec + hdr->cubes_off + (uint64) k * cd_size, &cd[k]);
		sift_preagg_check_cubes(rel, src[i], SEC_PREAGG, hdr, layout, cd, slen, 0);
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

			sift_preagg_check_sketches(rel, src[i], &cd[k], spec);
			if (i == 0)
				memcpy(sketches[k], spec, bytes);
			if (!sift_preagg_same_cube(&cd[k], &cube[k]) || memcmp(sketches[k], spec, bytes) != 0)
			{
				pfree(sec);
				goto done;
			}
			sift_preagg_check_granule_dir(rel, src[i], &cd[k], layout, pf, hdr->ngranules, slen);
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
				bytes = copy_cells(rel, src[i], sec, slen, layout, cd, k, g, &cells[k], &dist);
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
