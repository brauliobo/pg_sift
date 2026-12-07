/*
 * col/f2/scope/over_days.c - where the rows of the overlay of a summary go: all into one cube, or each into the cube of its day, so a read of many days walks
 * the overlay once instead of once a day.
 */
/* check-memory: allow-allocs a cube per day of the read that the overlay has a row of, bounded by the days of one read */
#include "postgres.h"

#include "col/f2/scope/int.h"
#include "col/f2/cube/span.h"

SiftF2sSink
sift_f2s_sink_one(SiftScopeCubeAcc *out, const SiftF2ScopeCfg *sc)
{
	sift_scube_init(out, sc->shape);
	return (SiftF2sSink) {.shape = sc->shape,.bin_cut = sc->bin_cut,.one = out};
}

SiftF2sSink
sift_f2s_sink_days(const SiftF2ScopeCfg *sc, int32 d_lo, uint32 nd)
{
	return (SiftF2sSink) {.shape = sc->shape,.bin_cut = sc->bin_cut,.day = palloc0(nd * sizeof(SiftScopeCubeAcc *)),.d_lo = d_lo,.nd = nd};
}

/* Row i of r, of time t (in the span the sink was made for) */
void
sift_f2s_sink_add(SiftF2sSink *k, const SiftScopeRows *r, uint32 i, int64 t)
{
	SiftScopeCubeAcc *c = k->one;

	if (c == NULL)
	{
		const int64 at = (int64) sift_scope_day_of(t) - k->d_lo;

		SIFT_INVARIANT(at >= 0 && at < k->nd, "scope overlay: a row of day %lld of %u", (long long) at, k->nd);
		if (k->day[at] == NULL)
			sift_scube_init(k->day[at] = palloc(sizeof(SiftScopeCubeAcc)), k->shape);
		c = k->day[at];
	}
	sift_scube_add_row(c, r, i, NULL, k->bin_cut);
}

/* The cube of day d of a day sink, the caller's now (NULL when it has no row) */
SiftScopeCubeAcc *
sift_f2s_sink_take(SiftF2sSink *k, int32 d)
{
	SiftScopeCubeAcc *c;

	if (d < k->d_lo || (int64) d - k->d_lo >= k->nd)
		return NULL;
	c = k->day[d - k->d_lo];
	k->day[d - k->d_lo] = NULL;
	return c;
}

/* The sink with no row */
void
sift_f2s_sink_reset(SiftF2sSink *k)
{
	if (k->one != NULL)
	{
		sift_scube_free(k->one);
		sift_scube_init(k->one, k->shape);
		return;
	}
	for (uint32 i = 0; i < k->nd; i++)
		if (k->day[i] != NULL)
		{
			sift_scube_free(k->day[i]);
			pfree(k->day[i]);
			k->day[i] = NULL;
		}
}

void
sift_f2s_sink_free(SiftF2sSink *k)
{
	sift_f2s_sink_reset(k);
	if (k->one != NULL)
		sift_scube_free(k->one);
	else
		pfree(k->day);
}

void
sift_f2s_rowset_run_sink(const struct SiftF2ScopeRowSet *a, uint32 run, SiftScopeSpan span, SiftF2sSink *k)
{
	for (uint32 i = a->run_first[run]; i < a->run_first[run + 1]; i++)
		if (span.all || (a->time != NULL && sift_scope_span_has(&span, a->time[i], a->time_null[i])))
			sift_f2s_sink_add(k, &a->rows, i, a->time != NULL ? a->time[i] : 0);
}

/* The rows of a the key owns in span, into k */
void
sift_f2s_rowset_sink(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a, int64 scope_key, SiftScopeSpan span, SiftF2sSink *k)
{
	uint32		nruns;
	uint32	   *runs = sift_f2s_key_runs(p, a, scope_key, &nruns);

	for (uint32 r = 0; r < nruns; r++)
	{
		CHECK_FOR_INTERRUPTS();
		sift_f2s_rowset_run_sink(a, runs[r], span, k);
	}
	pfree(runs);
}
