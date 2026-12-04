/*
 * core/civil.h - the proleptic Gregorian calendar PostgreSQL's dates follow, as days since 1970-01-01 (H. Hinnant's algorithms, with the era as a floored quotient). The day counts
 * are those of dates: a caller hands in at most the range of an int32 day, so no step of the arithmetic wraps. Header only, the C library and nothing else (src/portable.list).
 */
#ifndef SIFT_CIVIL_H
#define SIFT_CIVIL_H

#include <stdint.h>

#define SIFT_CIVIL_DAYS_TO_1970	719468

static inline int64_t
sift_floor_div(int64_t a, int64_t b)
{
	int64_t		q = a / b;

	return a % b != 0 && (a < 0) != (b < 0) ? q - 1 : q;
}

static inline int64_t
sift_days_from_civil(int64_t y, int m, int d)
{
	int64_t		era,
				yoe,
				doy;

	y -= m <= 2;
	era = sift_floor_div(y, 400);
	yoe = y - era * 400;
	doy = (153 * (m > 2 ? m - 3 : m + 9) + 2) / 5 + d - 1;
	return era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - SIFT_CIVIL_DAYS_TO_1970;
}

static inline void
sift_civil_from_days(int64_t z, int64_t *y, int *m, int *d)
{
	int64_t		era,
				doe,
				yoe,
				doy,
				mp;

	z += SIFT_CIVIL_DAYS_TO_1970;
	era = sift_floor_div(z, 146097);
	doe = z - era * 146097;
	yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
	doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
	mp = (5 * doy + 2) / 153;
	*d = (int) (doy - (153 * mp + 2) / 5 + 1);
	*m = (int) (mp < 10 ? mp + 3 : mp - 9);
	*y = yoe + era * 400 + (*m <= 2);
}

#endif							/* SIFT_CIVIL_H */
