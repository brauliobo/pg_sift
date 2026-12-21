/*
 * col/f2/agg/map_preagg_dim_cell.c - populate output vectors for one map_preagg dim cell.
 */
#include "postgres.h"

#include "agg/star/int.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_int.h"
#include "col/f2/agg/map_preagg_int.h"

static void
gather_pay(const SiftStarDim *dim, uint32 dr, uint32 used, const SiftVec *vec, uint64 *const *valid, uint32 n)
{
	for (uint32 mask = used; mask != 0; mask &= mask - 1)
	{
		const int	p = pg_rightmost_one_pos32(mask);
		uint64		nn[SIFT_VEC_WORDS] = {0};

		if (vec[p].type == SVEC_STRVIEW)
		{
			SiftStrView sv = {0};

			sift_star_gather_str(dim, p, &dr, 1, &sv, nn);
			((SiftStrView *) vec[p].data)[n] = sv;
		}
		else
		{
			uint64		val = 0;

			if (vec[p].type == SVEC_DATUM && dim->shape.pcls[p] == SSC_STR)
				sift_star_gather_datum(dim, p, &dr, 1, &val, nn);
			else
				sift_star_gather_bits(dim, p, &dr, 1, &val, nn);
			((uint64 *) vec[p].data)[n] = val;
		}
		if (nn[0] & 1)
			valid[p][n >> 6] |= UINT64CONST(1) << (n & 63);
	}
}

void
sift_agg_map_dim_cell(SiftAggMapPreagg *m, const SiftPreaggGroupHdr *grp, uint32 n)
{
	const MapDimCtx *dc = &m->dim_ctx;
	const MapBind *pb = &m->pb;
	const SiftUnEmit *em = &m->u->em;

	for (int i = 0; i < dc->nattr; i++)
	{
		const MapAttrKey *ak = &dc->attr[i];
		const int	d = pb->db.req[ak->req_idx].dim;
		const int	slot = ak->slot;

		if (d >= 0)
		{
			const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
			int64		val;

			if ((grp->dim_null_mask >> d) & 1)
				continue;
			if (pb->db.req[ak->req_idx].is_month)
				sift_agg_preagg_dict_str_vec(em->out[slot], NULL,
											 sift_pag_month_first_day(sift_agg_preagg_cell_month(cd, grp, d)), n);
			else
			{
				val = cd->dim_kind[d] == SIFT_PDIM_DATE_DAY ? (int64) sift_agg_preagg_cell_day(cd, grp, d) : grp->keys[d];
				sift_agg_preagg_dict_str_vec(em->out[slot], &pb->dict[d], val, n);
			}
			em->out_valid[slot][n >> 6] |= UINT64CONST(1) << (n & 63);
		}
		else if (!m->req_const_null[ak->req_idx])
		{
			((int64 *) em->out_data[slot])[n] = m->req_const_val[ak->req_idx];
			em->out_valid[slot][n >> 6] |= UINT64CONST(1) << (n & 63);
		}
	}
	if (dc->month_shifted)
	{
		int32		d0;
		bool		mok = true;

		if (sift_agg_map_month_start_of_cell(m, &pb->pp->cube[pb->cube], grp, &d0, &mok))
		{
			if (dc->month_in_jexpr)
			{
				Interval	iv;
				bool		iv_null = false;

				if (dc->month_iv_pay >= 0)
					iv_null = !sift_agg_rdim_shift_interval(m->u->pipe->dim[m->range_dim], dc->month_iv_pay,
															m->period_row, &iv);
				else
					iv = dc->month_const_iv;
				if (!iv_null)
				{
					int32		shifted;

					if (!sift_agg_shift_date(d0, &iv, &shifted))
						SIFT_INVARIANT(false, "sift: map preagg shifted date overflowed verified range");
					dc->shift_data[n] = shifted;
					dc->shift_valid[n >> 6] |= UINT64CONST(1) << (n & 63);
				}
			}
			else
			{
				const int	slot = dc->month_date_slot;

				((int64 *) em->out_data[slot])[n] = (int64) d0;
				em->out_valid[slot][n >> 6] |= UINT64CONST(1) << (n & 63);
			}
		}
	}
	if (dc->ldim >= 0 && dc->ldim_pay_used != 0)
		gather_pay(m->u->pipe->dim[dc->ldim], dc->ldim_row, dc->ldim_pay_used, dc->lvec, dc->lvalid, n);
	if (dc->kdim >= 0 && dc->kdim_pay_used != 0 && dc->kdim_row != 0)
		gather_pay(m->u->pipe->dim[dc->kdim], dc->kdim_row, dc->kdim_pay_used, dc->kvec, dc->kvalid, n);
}
