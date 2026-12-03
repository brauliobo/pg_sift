/*
 * agg/par/derive.c - the computed keys and arguments for the compute threads (agg/par/derive.h). Nothing here calls the server.
 */
#include "postgres.h"

#include "agg/par/run_int.h"
#include "agg/expr/str.h"

static inline __attribute__((always_inline)) bool
extract_words(const ColView *cv, const ParLoad *ld, int64 unit_us, uint64 flip, uint64 *out)
{
	bool		all_ok = true;

	PAR_EACH_ROW(ld, r, i)
	{
		int64		x = 0;

		all_ok &= sift_vx_extract_one(cv->i[r], unit_us, &x);
		out[i] = (uint64) x ^ flip;
	}
	return all_ok;
}

/* Minute and hour are constants so that the divisions are multiplications: 12 cycles a row, 21 with the unit in a register */
static bool
extract_of(const SiftAggDerive *d, const ColView *cv, const ParLoad *ld, uint64 flip, uint64 *out)
{
	if (d->aux == 60000000)
		return extract_words(cv, ld, 60000000, flip, out);
	if (d->aux == INT64CONST(3600000000))
		return extract_words(cv, ld, INT64CONST(3600000000), flip, out);
	return extract_words(cv, ld, d->aux, flip, out);
}

bool
par_src_ints(const ParSrc *s, const ParLoad *ld, uint64 flip, uint64 *out)
{
	const ColView *cv = &ld->cv[s->at];

	if (s->d == NULL)
	{
		PAR_EACH_ROW(ld, r, i)
			out[i] = (uint64) cv->i[r] ^ flip;
	}
	else if (s->d->kind == SVD_STRLEN)
	{
		PAR_EACH_ROW(ld, r, i)
		{
			const SiftStrRef v = par_str_at(ld, cv, r);

			out[i] = (uint64) sift_vx_strlen(s->d, v.p, v.len) ^ flip;
		}
	}
	else
		return extract_of(s->d, cv, ld, flip, out);
	return true;
}

static bool
case_holds(const ParSrc *s, const ParLoad *ld, uint32 r)
{
	for (int i = 0; i < s->d->ncond; i++)
		if (ld->cv[s->cond[i]].i[r] != s->d->cval[i])
			return false;
	return true;
}

void
par_src_strs(const ParSrc *s, const ParLoad *ld, SiftStrRef *out)
{
	const ColView *cv = &ld->cv[s->at];

	if (s->d == NULL)
	{
		PAR_EACH_ROW(ld, r, i)
			out[i] = par_str_at(ld, cv, r);
	}
	else if (s->d->kind == SVD_URL_HOST)
	{
		PAR_EACH_ROW(ld, r, i)
		{
			const SiftStrRef v = par_str_at(ld, cv, r);

			sift_vx_url_host(v.p, v.len, &out[i].p, &out[i].len);
		}
	}
	else
	{
		const SiftStrRef other = {s->d->else_bytes, s->d->else_len};

		PAR_EACH_ROW(ld, r, i)
			out[i] = case_holds(s, ld, r) ? par_str_at(ld, cv, r) : other;
	}
}

static bool
par_case_cond_holds(const ParSrc *s, const ParLoad *ld, uint32 r)
{
	for (int i = 0; i < s->d->ncond; i++)
	{
		const ColView *ccv = &ld->cv[s->cond[i]];

		if (ccv->isnull[r] || ccv->i[r] != s->d->cval[i])
			return false;
	}
	return true;
}

void
par_fill_str_src(const ParSrc *s, const ParLoad *ld, SiftStrRef *out)
{
	const ColView *cv = &ld->cv[s->at];
	const SiftStrRef nullref = {NULL, SIFT_STR_NULL};

	if (s->d == NULL)
	{
		PAR_EACH_ROW(ld, r, i)
			out[i] = cv->isnull[r] ? nullref : par_str_at(ld, cv, r);
	}
	else if (s->d->kind == SVD_URL_HOST)
	{
		PAR_EACH_ROW(ld, r, i)
		{
			if (cv->isnull[r])
				out[i] = nullref;
			else
			{
				const SiftStrRef v = par_str_at(ld, cv, r);

				sift_vx_url_host(v.p, v.len, &out[i].p, &out[i].len);
			}
		}
	}
	else
	{
		const SiftStrRef other = {s->d->else_bytes, s->d->else_len};

		PAR_EACH_ROW(ld, r, i)
			out[i] = par_case_cond_holds(s, ld, r) ? (cv->isnull[r] ? nullref : par_str_at(ld, cv, r)) : other;
	}
}

bool
par_fill_int_src(const ParSrc *s, const ParLoad *ld, uint64 flip, uint64 *out, uint64 *knulls, int kbit, uint64 *nonnull_cnt, bool *saw_null)
{
	const ColView *cv = &ld->cv[s->at];
	bool		all_ok = true;

	PAR_EACH_ROW(ld, r, i)
	{
		if (cv->isnull[r])
		{
			if (saw_null != NULL)
				*saw_null = true;
			if (knulls != NULL)
			{
				out[i] = UINT64_MAX;
				knulls[i] |= UINT64CONST(1) << kbit;
			}
			else
				out[i] = 0;
			if (nonnull_cnt != NULL)
				nonnull_cnt[i] = 0;
			continue;
		}
		if (s->d == NULL)
			out[i] = (uint64) cv->i[r] ^ flip;
		else if (s->d->kind == SVD_STRLEN)
		{
			const SiftStrRef v = par_str_at(ld, cv, r);

			out[i] = (uint64) sift_vx_strlen(s->d, v.p, v.len) ^ flip;
		}
		else
		{
			int64		x = 0;

			all_ok &= sift_vx_extract_one(cv->i[r], s->d->aux, &x);
			out[i] = (uint64) x ^ flip;
		}
		if (nonnull_cnt != NULL)
			nonnull_cnt[i] = 1;
	}
	return all_ok;
}
