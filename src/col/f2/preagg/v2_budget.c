/*
 * col/f2/preagg/v2_budget.c - pre-read stored-work budget checks for SEC_PREAGG granules.
 */
#include "core/host.h"
#include "core/page_io.h"

#include "col/f2/part/format.h"
#include "col/f2/preagg/v2_int.h"
#include "col/f2/preagg/v2_soa.h"

#define CORRUPT(rel, part, what) SIFT_SEG_CORRUPT(rel, (part)->hdr.part_gen, "The pre-aggregate section of a part is damaged: %s.", what)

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
	sift_preagg_ensure_granule_dir(rel, pp, cd, r);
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
			sift_part_read_section_bytes(rel, pp->part, sift_part_section(pp->part, pp->sec_tag),
										 pp->sec_base + from, hdr_len, peek);
		}
		if (!sift_preagg_soa_try_skip(cd, hdr, hdr_len, wlen, spec, &need, &pruned, &exceeded))
			CORRUPT(rel, pp->part, "the cells of a granule");
		return exceeded;
	}
	return false;
}
