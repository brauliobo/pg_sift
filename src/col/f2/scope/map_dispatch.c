#include "postgres.h"

#include "miscadmin.h"
#include "port/pg_bitutils.h"

#include "col/f2/f2.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/map_dispatch.h"

const MapDispatch *
sift_f2s_map_strings(SiftF2ScopeParts *p)
{
	if (p->map_strings == NULL)
	{
		const SiftScopeMapMeasures *maps = p->sc->map_meas;

		p->map_strings = MemoryContextAllocZero(GetMemoryChunkContext(p), sizeof(MapDispatch));
		for (int i = 0; i < maps->n; i++)
		{
			const SiftScopeMapMeasure *m = &maps->entry[i];

			sift_mm_set(&p->map_strings->bucket[string_bucket(m->key, strlen(m->key))], m->slot);
		}
	}
	return p->map_strings;
}

int32
sift_f2s_map_part_code(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasure *m, int key_leaf)
{
	if (!sift_mm_test(s->map_code_known, m->slot))
	{
		const SiftPartDict *d = sift_part_dict_load(p->rel, sift_f2s_slot_part(p, s), key_leaf, SIFT_DICT_KIND_STR);

		s->map_code[m->slot] = d == NULL ? -1 : sift_scope_dict_code(d->n, d->off, d->bytes, m->key);
		if (s->map_codes == NULL)
			s->map_codes = MemoryContextAllocZero(GetMemoryChunkContext(p), sizeof(MapDispatch));
		if (s->map_code[m->slot] >= 0)
			sift_mm_set(&s->map_codes->bucket[map_bucket(s->map_code[m->slot])], m->slot);
		sift_mm_set(&s->map_code_known, m->slot);
	}
	return s->map_code[m->slot];
}

void
sift_f2s_map_local_codes(MapDispatch *local, const SiftGranuleDict *d, SiftMapProjection *proj, SiftMeasMask slots)
{
	int			j;

	while ((j = sift_mm_next(&slots)) >= 0)
	{
		proj[j].code = sift_scope_dict_code(d->n, d->off, d->bytes, proj[j].m->key);
		if (proj[j].code >= 0)
			sift_mm_set(&local->bucket[map_bucket(proj[j].code)], (uint32) j);
	}
}

bool
sift_f2s_map_accum_cells(Relation rel, const SiftPreaggPart *pp, int cube, uint32 dict_n, uint64 *counts, bool *inexact)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[cube];
	bool		covered = false;

	for (uint32 g = 0; g < pp->hdr.ngranules; g++)
	{
		SiftPreaggGran gran;

		CHECK_FOR_INTERRUPTS();
		sift_preagg_gran_read(rel, pp, cube, g, &gran);
		covered |= gran.ncells != 0;
		for (uint32 i = 0; i < gran.ncells; i++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran.cells, i);

			if (grp->row_count > 0 && grp->dim_null_mask == 0 && grp->keys[0] >= 0 && (uint32) grp->keys[0] < dict_n)
				counts[grp->keys[0]] += grp->row_count;
			else if (grp->row_count > 0)
				*inexact = true;
		}
		pfree(gran.cells);
	}
	return covered;
}
