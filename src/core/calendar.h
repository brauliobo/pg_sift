#ifndef SIFT_CORE_CALENDAR_H
#define SIFT_CORE_CALENDAR_H

#include "core/host.h"

#define SIFT_TS_MIN_VALID INT64CONST(-211813488000000000)
#define SIFT_TS_END_VALID INT64CONST(9223371331200000000)
#define SIFT_DATEBIN_MINUTE INT64CONST(60000000)
#define SIFT_DATEBIN_HOUR INT64CONST(3600000000)
#define SIFT_DATEBIN_DAY INT64CONST(86400000000)
#define SIFT_DATEBIN_MONTH (-1)
#define SIFT_DATEBIN_WEEK (-2)
#define SIFT_DATEBIN_QUARTER (-3)
#define SIFT_DATEBIN_YEAR (-4)

static inline int64
sift_pag_floor_div(int64 a, int64 b)
{
	int64		q = a / b;

	return (a % b != 0 && ((a < 0) != (b < 0))) ? q - 1 : q;
}

static inline int32
sift_pag_date_month(int32 day)
{
	int64		z = (int64) day + 10957 + 719468;
	int64		era = sift_pag_floor_div(z, 146097);
	int64		doe = z - era * 146097;
	int64		yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
	int64		doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
	int64		mp = (5 * doy + 2) / 153;
	int			m = (int) (mp < 10 ? mp + 3 : mp - 9);
	int64		y = yoe + era * 400 + (m <= 2);

	return (int32) ((y - 2000) * 12 + (m - 1));
}

static inline int32
sift_pag_month_first_day(int32 month_id)
{
	int64		fm = sift_pag_floor_div(month_id, 12);
	int64		y = 2000 + fm;
	int			m = (int) (month_id - fm * 12) + 1;
	int64		era,
				yoe,
				doy,
				doe;

	y -= m <= 2;
	era = sift_pag_floor_div(y, 400);
	yoe = y - era * 400;
	doy = (153 * (m > 2 ? m - 3 : m + 9) + 2) / 5;
	doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
	return (int32) (era * 146097 + doe - 719468 - 10957);
}

static inline bool
sift_ts_finite(int64 t)
{
	return t != INT64_MIN && t != INT64_MAX;
}

static inline bool
sift_calendar_date_timestamp(int64 day, int64 *ts)
{
	if (day == INT32_MIN || day == INT32_MAX)
		*ts = day == INT32_MIN ? INT64_MIN : INT64_MAX;
	else if (day < SIFT_TS_MIN_VALID / SIFT_DATEBIN_DAY || day >= SIFT_TS_END_VALID / SIFT_DATEBIN_DAY)
		return false;
	else
		*ts = day * SIFT_DATEBIN_DAY;
	return true;
}

static inline bool
sift_calendar_trunc(int64 ts, int64 stride, int64 *out)
{
	if (!sift_ts_finite(ts))
		*out = ts;
	else if (stride > 0)
		*out = sift_pag_floor_div(ts, stride) * stride;
	else
	{
		const int64 day = sift_pag_floor_div(ts, SIFT_DATEBIN_DAY);
		int64 first;

		if (stride == SIFT_DATEBIN_WEEK)
			first = sift_pag_floor_div(day + 5, 7) * 7 - 5;
		else
		{
			const int months = stride == SIFT_DATEBIN_YEAR ? 12 : stride == SIFT_DATEBIN_QUARTER ? 3 : 1;
			const int month = sift_pag_floor_div(sift_pag_date_month((int32) day), months) * months;

			first = sift_pag_month_first_day(month);
		}
		*out = first * SIFT_DATEBIN_DAY;
	}
	return !sift_ts_finite(*out) || (*out >= SIFT_TS_MIN_VALID && *out < SIFT_TS_END_VALID);
}

static inline bool
sift_calendar_stride_ok(int64 stride)
{
	return stride == SIFT_DATEBIN_DAY || stride == SIFT_DATEBIN_WEEK ||
		stride == SIFT_DATEBIN_MONTH || stride == SIFT_DATEBIN_QUARTER ||
		stride == SIFT_DATEBIN_YEAR;
}

static inline const char *
sift_calendar_unit_name(int64 stride)
{
	switch (stride)
	{
		case SIFT_DATEBIN_DAY:		return "day";
		case SIFT_DATEBIN_WEEK:		return "week";
		case SIFT_DATEBIN_QUARTER:	return "quarter";
		case SIFT_DATEBIN_YEAR:		return "year";
		default:					return "month";
	}
}

#endif
