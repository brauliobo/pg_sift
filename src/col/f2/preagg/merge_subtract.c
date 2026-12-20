#include "col/f2/preagg/merge.h"

#include "col/f2/derived/derived.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/engine.h"
#include "col/f2/preagg/stats_test.h"
#include "col/granule/int.h"
#include "core/memtrack.h"

static bool
cube_keeps_fact_lists(const SiftPreaggCubeDesc *cd)
{
	return (cd->flags & (SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM | SIFT_PCUBE_ELEM_ENUM_NN)) != 0;
}

bool
sift_preagg_plan_keeps_fact_lists(const SiftPreaggPlan *plan)
{
	for (int k = 0; k < plan->ncubes; k++)
		if (cube_keeps_fact_lists(&plan->cube[k]))
			return true;
	return false;
}

bool
sift_preagg_dv_subtract_section(Relation index, Relation base_rel, const SiftPreaggIndexSpec *spec,
								const SiftDerivedRecord *target, const SiftPreaggDvPart *deltas, int ndeltas,
								SiftSecInput sec[2], int *nsections)
{
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext work_cx = sift_mem_allocset_create(outer, "sift preagg dv subtract");
	MemoryContext gran_cx = sift_mem_allocset_create(work_cx, "sift preagg dv granule");
	SiftPart   *target_part;
	SiftPreaggPart *pp;
	SiftPreaggCubeDesc *cd;
	const SiftPartDict **cell_dicts;
	SiftPreaggGran *grans;
	SiftPreaggReads *reads;
	SiftPartBuf *cells_buf, dist_buf = {0};
	uint32	   *first_data, **first_ptrs, max_live = 0;
	int			ncubes;
	bool		result = false;

	MemoryContextSwitchTo(work_cx);
	target_part = sift_part_open_desc(index, &target->part, SIFT_DERIVED_PART_ID);
	pp = sift_preagg_part_open(index, target_part);
	if (pp == NULL || pp->hdr.ncubes < 1 || pp->hdr.ncubes > SIFT_PREAGG_MAX_CUBES || pp->hdr.ngranules != 1)
		goto cleanup;
	ncubes = pp->hdr.ncubes;
	cd = palloc_array(SiftPreaggCubeDesc, ncubes);
	cell_dicts = palloc0_array(const SiftPartDict *, (Size) ncubes * SIFT_PREAGG_MAX_DIMS);
	grans = palloc0_array(SiftPreaggGran, ncubes);
	reads = palloc0_array(SiftPreaggReads, ncubes);
	cells_buf = palloc0_array(SiftPartBuf, ncubes);
	first_data = palloc0_array(uint32, (Size) ncubes * 2);
	first_ptrs = palloc_array(uint32 *, ncubes);
	for (int k = 0; k < ncubes; k++)
	{
		const SiftPartDict **dicts = cell_dicts + (Size) k * SIFT_PREAGG_MAX_DIMS;

		cd[k] = pp->cube[k];
		first_ptrs[k] = first_data + (Size) k * 2;
		if (cd[k].nsketches != 0 || cube_keeps_fact_lists(&cd[k]))
			goto cleanup;
		for (int d = 0; d < cd[k].ndims; d++)
		{
			if (cd[k].dim_kind[d] == SIFT_PDIM_IMAGE32)
				goto cleanup;
			if (cd[k].dim_kind[d] == SIFT_PDIM_DICT32 &&
				(dicts[d] = sift_part_dict_load(index, target_part, cd[k].dim_leaf[d], SIFT_DICT_KIND_STR)) == NULL)
				goto cleanup;
		}
		sift_preagg_gran_read(index, pp, k, 0, &grans[k]);
		if (grans[k].ncells == 0)
			goto cleanup;
		reads[k] = (SiftPreaggReads) {
			.meas = cd[k].nmeasures >= 32 ? ~UINT32_C(0) : (UINT32_C(1) << cd[k].nmeasures) - 1,
			.minmax = cd[k].nmeasures >= 32 ? ~UINT32_C(0) : (UINT32_C(1) << cd[k].nmeasures) - 1,
			.dist = cd[k].ndistinct >= 32 ? ~UINT32_C(0) : (UINT32_C(1) << cd[k].ndistinct) - 1,
			.cell_dict = dicts
		};
		for (int m = 0; m < cd[k].nmeasures; m++)
			if (cd[k].meas_kind[m] >= SIFT_PMEAS_F4)
				reads[k].float_sum |= UINT32_C(1) << m;
	}
	for (int i = 0; i < ndeltas; i++)
	{
		SiftPart   *bpart = sift_part_open_desc(base_rel, &deltas[i].desc, deltas[i].part_id);
		const SiftGranuleDesc *bdir = sift_part_granule_dir(base_rel, bpart);
		bool	   *want = palloc0_array(bool, bpart->hdr.ncols);

		for (int k = 0; k < ncubes; k++)
		{
			sift_preagg_v2_subtract_cols(&cd[k], &reads[k], want);
			if ((cd[k].flags & SIFT_PCUBE_ELEMENTS) && spec->group_leaf >= 0 && spec->group_leaf < bpart->hdr.ncols)
				want[spec->group_leaf] = true;
		}
		for (int gi = 0; gi < deltas[i].ngrans; gi++)
		{
			const uint32 g = deltas[i].grans[gi].granule;
			const uint16 nrows = deltas[i].grans[gi].nrows;
			char	   *bytes;
			SiftGranuleView v;
			bool		ok = true;

			if (nrows == 0)
				continue;
			MemoryContextSwitchTo(gran_cx);
			/* check-memory: allow bounded to one base granule */
			bytes = MemoryContextAllocHuge(CurrentMemoryContext, bdir[g].data_len);
			sift_part_read_granule_into(base_rel, bpart, g, want, &bdir[g], bytes);
			SIFT_PREAGG_STAT_ADD(base_granules_decoded, 1);
			v = sift_granule_open_part(base_rel, bpart, bytes, bdir[g].data_len, &bdir[g]);
			for (int k = 0; ok && k < ncubes; k++)
				ok = sift_preagg_v2_subtract(&cd[k], &grans[k], &v, deltas[i].grans[gi].rows, nrows, &reads[k]);
			MemoryContextSwitchTo(work_cx);
			MemoryContextReset(gran_cx);
			if (!ok)
				goto cleanup;
		}
	}
	for (int k = 0; k < ncubes; k++)
	{
		const uint32 csize = sift_pag_cell_size(&cd[k]);
		const uint32 nd = sift_pag_cell_ndist(&cd[k]);
		uint32		nlive = 0;

		cd[k].flags &= ~SIFT_PCUBE_NULL_GROUPS;
		for (uint32 c = 0; c < grans[k].ncells; c++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(&cd[k], grans[k].cells, c);
			SiftPreaggGroupHdr *dst_grp;

			if (grp->row_count == 0)
				continue;
			if (grp->dim_null_mask != 0)
				cd[k].flags |= SIFT_PCUBE_NULL_GROUPS;
			sift_part_buf_append(&cells_buf[k], grp, csize);
			dst_grp = (SiftPreaggGroupHdr *) (cells_buf[k].data + cells_buf[k].len - csize);
			dst_grp->flags &= ~SIFT_PGRP_DIST_OVERFLOW;
			for (uint32 d = 0; d < nd; d++)
			{
				SiftPreaggDistRef *ref = (SiftPreaggDistRef *) sift_pag_dist(&cd[k], dst_grp, (int) d);
				const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

				if ((ref->mode & SIFT_PDIST_SAT_TOUCHED) != 0)
					goto cleanup;
				if (sift_pag_dist_inline(mode))
					ref->mode = mode;
				else if (mode == SIFT_PDIST_EMPTY || mode == SIFT_PDIST_OVERFLOW || ref->len == 0)
				{
					ref->off = (uint32) dist_buf.len;
					ref->len = 0;
					ref->mode = mode;
					if (mode == SIFT_PDIST_OVERFLOW)
						dst_grp->flags |= SIFT_PGRP_DIST_OVERFLOW;
				}
				else
				{
					uint8	   *dbytes = sift_preagg_gran_dist_read(index, &grans[k], ref);
					const uint32 off = (uint32) dist_buf.len;

					sift_part_buf_append(&dist_buf, dbytes, ref->len);
					if ((ref->mode & SIFT_PDIST_PATCHED) == 0)
						pfree(dbytes);
					ref->off = off;
					ref->mode = mode;
				}
			}
			nlive++;
		}
		first_data[(Size) k * 2 + 1] = nlive;
		cd[k].max_groups_per_gran = nlive;
		if (nlive > max_live)
			max_live = nlive;
	}
	if (!sift_preagg_v2_cells_fit(ncubes, cd, 1, cells_buf, &dist_buf, max_live))
		goto cleanup;
	MemoryContextSwitchTo(outer);
	sec[0] = (SiftSecInput) {.tag = SEC_PREAGG};
	sec[0].data = sift_preagg_v2_assemble(ncubes, cd, NULL, 1, pp->hdr.flags, first_ptrs, cells_buf, &dist_buf, &sec[0].len);
	*nsections = 1;
	if (sift_part_section(target_part, SEC_DICTS) != NULL)
	{
		uint64		dlen = 0;
		void	   *ddata = sift_part_read_section(index, target_part, SEC_DICTS, &dlen);

		if (ddata != NULL && dlen > 0)
		{
			sec[1] = (SiftSecInput) {.tag = SEC_DICTS, .data = ddata, .len = dlen};
			*nsections = 2;
		}
	}
	result = true;
cleanup:
	MemoryContextSwitchTo(outer);
	MemoryContextDelete(work_cx);
	return result;
}
