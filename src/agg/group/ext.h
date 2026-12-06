/*
 * agg/group/ext.h - the states of the aggregates Sift Aggregate added to count, sum, avg, min and max over numbers: stddev and variance of a float column, bool_or and bool_and, min and max of
 * a text column. Each state is the 32 bytes of a AggAcc (agg/group/int.h): n, v0, v1 and pad; the functions here are portable and know nothing of the group around them.
 *
 * The moments are the transition state of PostgreSQL's float8_accum (N, Sx, Sxx, the update of Youngs and Cramer) and its float8_combine, computed the way they compute it, so that a
 * variance over the rows in the order PostgreSQL reads them is the one it gives; a combine scales the difference of the means by N1 / N * N2 before it squares it, so that a product of the
 * counts past the range of a double does not overflow a variance within it. The final functions are float8_var_pop, float8_var_samp and their square roots.
 *
 * A text state keeps its winner in the byte arena of the group: the offset in v0 and the length in v1, or the bytes themselves in v0 when there are at most 8 of them (pad bit 0); the rest of pad
 * is the room the winner has, so a later winner that fits takes its place without a new copy. The offsets stay valid while the group lives, in whatever table or spill the state is moved to.
 */
#ifndef SIFT_AGG_GROUP_EXT_H
#define SIFT_AGG_GROUP_EXT_H

#include "core/host.h"

#include <math.h>
#include <string.h>

/* ---- moments ---- */

typedef struct SiftMom
{
	int64		n;
	double		sx;
	double		sxx;
	int64		flags;
} SiftMom;

_Static_assert(sizeof(SiftMom) == 32, "a state of moments is the 32 bytes of an accumulator");

#define SIFT_MOM_OVERFLOW	1

typedef enum SiftMomFinal
{
	SMF_VAR_POP,
	SMF_VAR_SAMP,
	SMF_STDDEV_POP,
	SMF_STDDEV_SAMP
} SiftMomFinal;

/* `x * N - Sx` of float8_accum, rounded once (fused: the server's build contracts it, agg/osa/round.h) or twice */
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

/* whether the state overflowed, or merges with others may: states whose Sx is below 2^400 and Sxx below 2^800 merge below DBL_MAX for any count of rows an int64 holds */
static inline bool
sift_mom_may_overflow(const SiftMom *a)
{
	return (a->flags & SIFT_MOM_OVERFLOW) || !(fabs(a->sx) < 0x1p400 && a->sxx < 0x1p800);
}

/* false: the aggregate is NULL (no row, or one row of a sample statistic) */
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

/* ---- booleans ---- */

typedef struct SiftBoolAcc
{
	int64		n;
	uint64		v;
	int64		unused[2];
} SiftBoolAcc;

static inline void
sift_bool_offer(SiftBoolAcc *a, bool is_or, bool x)
{
	a->v = a->n == 0 ? (uint64) x : (is_or ? a->v | (uint64) x : a->v & (uint64) x);
	a->n++;
}

static inline void
sift_bool_merge(SiftBoolAcc *d, const SiftBoolAcc *s, bool is_or)
{
	if (s->n == 0)
		return;
	d->v = d->n == 0 ? s->v : (is_or ? d->v | s->v : d->v & s->v);
	d->n += s->n;
}

/* ---- text ---- */

typedef struct SiftTextSlot
{
	int64		n;				/* the non-NULL values folded */
	uint64		v0;				/* the offset in the arena, or the bytes themselves when inline */
	int64		v1;				/* the length */
	int64		pad;			/* bit 0: inline; from bit 8: the allocated bytes of the value */
} SiftTextSlot;

_Static_assert(sizeof(SiftTextSlot) == 32, "a text state is the 32 bytes of an accumulator");

#define SIFT_TSLOT_INLINE	1
#define SIFT_TSLOT_INLINE_MAX	8

/* MEM[MEM-AGG-04]: SiftTextArena owns the chunks of text and percentile states; its live bytes count toward the spill budget. */
typedef struct SiftTextArena
{
	MemoryContext cx;
	MemoryContext chunks;
	uint64		cap;
} SiftTextArena;

extern void *sift_tarena_resize(SiftTextArena *ar, void *p, Size room, Size need);
extern void sift_tarena_reset(SiftTextArena *ar);

/* the order of two values under the collation (NULL: bytewise, which is C's, and the order of memcmp that PostgreSQL's text compare gives for a deterministic collation only where it is the same) */
typedef int (*SiftTextCmpFn) (void *arg, const char *a, uint32 alen, const char *b, uint32 blen);

static inline const char *
sift_tslot_bytes(const SiftTextSlot *s, uint32 *len)
{
	*len = (uint32) s->v1;
	return (s->pad & SIFT_TSLOT_INLINE) ? (const char *) &s->v0 : (const char *) (uintptr_t) s->v0;
}

static inline int
sift_tslot_cmp(SiftTextCmpFn fn, void *arg, const char *a, uint32 alen, const char *b, uint32 blen)
{
	int			c;

	if (fn != NULL)
		return fn(arg, a, alen, b, blen);
	c = memcmp(a, b, Min(alen, blen));
	return c != 0 ? c : (alen < blen ? -1 : alen > blen);
}

static inline void
sift_tslot_set(SiftTextArena *ar, SiftTextSlot *s, const char *p, uint32 len)
{
	const Size	room = (Size) s->pad >> 8;
	char	   *dst;

	if (len <= SIFT_TSLOT_INLINE_MAX)
	{
		if (room > 0)
			sift_tarena_resize(ar, (void *) (uintptr_t) s->v0, room, 0);
		s->v0 = 0;
		dst = (char *) &s->v0;
		s->pad = SIFT_TSLOT_INLINE;
	}
	else
	{
		dst = room >= len ? (char *) (uintptr_t) s->v0 :
			sift_tarena_resize(ar, room != 0 ? (void *) (uintptr_t) s->v0 : NULL, room, len);
		s->v0 = (uintptr_t) dst;
		s->pad = (int64) Max(room, len) << 8;
	}
	memcpy(dst, p, len);
	s->v1 = len;
}

/* is the value one that replaces the winner of the state: the least for a minimum, the greatest for a maximum */
static inline void
sift_tslot_offer(SiftTextArena *ar, SiftTextSlot *s, bool is_min, const char *p, uint32 len, SiftTextCmpFn fn, void *arg)
{
	if (s->n > 0)
	{
		uint32		wlen;
		const char *w = sift_tslot_bytes(s, &wlen);
		const int	c = sift_tslot_cmp(fn, arg, p, len, w, wlen);

		if (is_min ? c >= 0 : c <= 0)
		{
			s->n++;
			return;
		}
	}
	sift_tslot_set(ar, s, p, len);
	s->n++;
}

#endif							/* SIFT_AGG_GROUP_EXT_H */
