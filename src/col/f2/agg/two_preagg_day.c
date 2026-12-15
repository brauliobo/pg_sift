/*
 * col/f2/agg/two_preagg_day.c - shifted-day cell extraction, bounds check, and output key emission for two_preagg.
 */
#include "postgres.h"

#include "utils/date.h"
#include "utils/fmgrprotos.h"
#include "utils/timestamp.h"

#include "agg/win/datebin.h"
#include "col/f2/agg/two_preagg_int.h"

bool
two_preagg_shifted_day_safe(int32 d0, const Interval *iv)
{
	int64		lo,
				hi;

	if (d0 < SIFT_DATEBIN_MONTH_DAY_MIN || d0 > SIFT_DATEBIN_MONTH_DAY_MAX ||
		INTERVAL_NOT_FINITE(iv) || iv->time != 0 ||
		iv->month < -1000000 || iv->month > 1000000 ||
		iv->day < -400000 || iv->day > 400000)
		return false;
	lo = (iv->month >= 0 ? (int64) iv->month * 28 : (int64) iv->month * 31) + iv->day;
	hi = (iv->month >= 0 ? (int64) iv->month * 31 : (int64) iv->month * 28) + iv->day;
	return (int64) d0 + lo >= SIFT_DATEBIN_MONTH_DAY_MIN && (int64) d0 + hi <= SIFT_DATEBIN_MONTH_DAY_MAX;
}

int32
two_preagg_shift_day(int32 d0, const Interval *iv)
{
	Datum		ts = DirectFunctionCall2(date_pl_interval, DateADTGetDatum((DateADT) d0),
										 IntervalPGetDatum(unconstify(Interval *, iv)));

	return (int32) DatumGetDateADT(DirectFunctionCall1(timestamp_date, ts));
}

bool
two_preagg_cell_day(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int dim, int32 *out)
{
	if (cd->dim_kind[dim] == SIFT_PDIM_DATE_DAY && !sift_ts_finite(grp->keys[dim]))
		return false;
	*out = sift_agg_preagg_cell_day(cd, grp, dim);
	return *out >= SIFT_DATEBIN_MONTH_DAY_MIN && *out <= SIFT_DATEBIN_MONTH_DAY_MAX;
}

const Interval *
two_preagg_shift_interval(const TwoPreaggCtx *ctx)
{
	if (ctx->ext->month_iv_pay < 0)
		return &ctx->ext->month_const_iv;
	{
		bool		isnull;
		const Interval *iv = two_preagg_rdim_interval_at(ctx->u->pipe->dim[ctx->range_dim],
														 ctx->ext->month_iv_pay, ctx->period_row, &isnull);

		return isnull ? NULL : iv;
	}
}

void
two_preagg_put_day_key(const TwoPreaggCtx *ctx, const SiftPreaggGroupHdr *grp, SiftVec *v, uint32 n)
{
	int32		d0;

	if (ctx->has_const_month)
		d0 = (int32) ctx->const_month;
	else if (((grp->dim_null_mask >> ctx->pb.eb.month_key_dim) & 1) ||
			 !two_preagg_cell_day(&ctx->pb.pp->cube[ctx->pb.cube], grp, ctx->pb.eb.month_key_dim, &d0))
		return;
	if (ctx->ext != NULL && ctx->ext->month_shifted)
	{
		const Interval *iv = two_preagg_shift_interval(ctx);

		if (iv == NULL)
			return;
		d0 = two_preagg_shift_day(d0, iv);
	}
	((int32 *) v->data)[n] = d0;
	v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
}
