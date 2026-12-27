/*
 * test_group_ext - the moments of stddev and variance (agg/group/ffi.h): two states combine without overflow when the product of their counts and the square of
 * the difference of their means is past the range of a double but the sum of squares they give is in it, and an overflow that is real is still one.
 */
#include "postgres.h"

#include "test/common/check.h"

#include "agg/group/ffi.h"

static inline double
sift_mom_tmp(double x, double n, double sx, bool fused)
{
	return fused ? fma(x, n, -sx) : (x * n) - sx;
}


static inline void
sift_mom_add(SiftMom *a, double x, bool fused)
{
	const double n0 = (double) a->n,
				n = n0 + 1.0,
				sx = a->sx + x;

	if (a->n > 0)
	{
		const double tmp = sift_mom_tmp(x, n, sx, fused);

		a->sxx += tmp * tmp / (n * n0);
		if (isinf(sx) || isinf(a->sxx))
		{
			if (!isinf(a->sx) && !isinf(x))
				a->flags |= SIFT_MOM_OVERFLOW;
			a->sxx = NAN;
		}
	}
	else if (isnan(x) || isinf(x))
		a->sxx = NAN;
	a->sx = sx;
	a->n++;
}

static inline void
sift_mom_merge(SiftMom *d, const SiftMom *s)
{
	const double n1 = (double) d->n,
				n2 = (double) s->n;
	double		tmp,
				scale,
				sx,
				sxx;

	if (s->n == 0)
		return;
	if (d->n == 0)
	{
		*d = *s;
		return;
	}
	sx = d->sx + s->sx;
	tmp = d->sx / n1 - s->sx / n2;
	scale = n1 / (n1 + n2) * n2;
	sxx = d->sxx + s->sxx + tmp * scale * tmp;
	if ((isinf(sx) && !isinf(d->sx) && !isinf(s->sx)) || (isinf(sxx) && !isinf(d->sxx) && !isinf(s->sxx)))
		d->flags |= SIFT_MOM_OVERFLOW;
	d->flags |= s->flags;
	d->n += s->n;
	d->sx = sx;
	d->sxx = sxx;
}

static inline bool
sift_mom_final(SiftMomFinal kind, const SiftMom *a, double *out)
{
	const bool	samp = kind == SMF_VAR_SAMP || kind == SMF_STDDEV_SAMP;
	double		v;

	if (a->n == 0 || (samp && a->n == 1))
		return false;
	v = a->sxx / (samp ? (double) a->n - 1.0 : (double) a->n);
	*out = (kind == SMF_STDDEV_POP || kind == SMF_STDDEV_SAMP) ? sqrt(v) : v;
	return true;
}


static SiftMom
moments(int64 n, double value)
{
	SiftMom		m = {0};

	for (int64 i = 0; i < n; i++)
		sift_mom_add(&m, value, false);
	return m;
}

int
main(void)
{
	const double big = 2e153;
	SiftMom		one = moments(1, 0.0),
				many = moments(1000, big),
				huge = moments(1000, 1e300);
	double		var = 0.0;

	sift_mom_merge(&one, &many);
	SIFT_CHECKF(!(one.flags & SIFT_MOM_OVERFLOW), "1 x 1000 rows, means 2e153 apart: the sum of squares is %g", one.sxx);
	SIFT_CHECKF(sift_mom_final(SMF_VAR_POP, &one, &var), "1001 rows have a variance");
	SIFT_CHECKF(fabs(var / (big * big / 1001.0 * (1000.0 / 1001.0)) - 1.0) < 1e-12, "the variance is %g", var);
	one = moments(1, 0.0);
	sift_mom_merge(&one, &huge);
	SIFT_CHECKF(one.flags & SIFT_MOM_OVERFLOW, "means 1e300 apart overflow a double");
	return sift_check_summary();
}
