/*
 * col/f2/scan/chunk_filter.c - the predicates a scan runs on the chunks of a granule as they are stored, in the order the scan learned (col/f2/lazy.h): which chunks are read, which
 * predicate runs on them compressed, and the rows that pass.
 */
#include "postgres.h"

#include "portability/instr_time.h"

#include "agg/kern/kern.h"
#include "col/f2/scan/int.h"
#include "col/f2/view.h"
#include "core/page.h"

/* What the lazy filter driver (col/f2/lazy.h) reads and tests in one granule of a scan */
typedef struct GranuleFilter
{
	Relation	rel;
	F2Scan	   *s;
	SiftLazyGranule *lg;
	const SiftGranuleView *v;
	const PartPreds *pp;
	const bool *exceptions;
	bool	   *decided;
	instr_time	t0;
} GranuleFilter;

static uint64
gf_load_cols(void *ctx, uint32 g, const int *cols, int ncols)
{
	GranuleFilter *gf = ctx;
	int			chunk,
			   *chunks = ncols == 1 ? &chunk : palloc(Max(ncols, 1) * sizeof(int));
	uint64		bytes;

	for (int i = 0; i < ncols; i++)
		chunks[i] = cols[i] + 1;
	bytes = sift_lazy_granule_load(gf->rel, gf->lg, chunks, ncols);
	if (gf->s->grans != NULL)
		gf->s->grans->bytes_compressed += bytes;
	if (chunks != &chunk)
		pfree(chunks);
	return bytes;
}

static bool
gf_load_whole(void *ctx, uint32 g, bool dense, uint64 *bytes)
{
	GranuleFilter *gf = ctx;
	const SiftLazyGranule *lg = gf->lg;
	const SiftGranuleHeader *h = (const SiftGranuleHeader *) lg->rec;
	uint64		first = UINT64_MAX,
				last = 0;
	int		   *want = palloc(Max(gf->s->lf.af.n, 1) * sizeof(int));
	int			nw = 0;

	for (int k = 0; k < gf->s->lf.af.n; k++)
	{
		int			c = gf->s->preds[k].col + 1;
		const SiftChunkRef *ref = &h->chunks[c];
		uint64		end = (uint64) ref->off + ref->len;
		uint32		from = Max(ref->off, lg->prefix_len);

		if (gf->decided[k] || lg->loaded[c])
			continue;
		want[nw++] = c;
		if (from < end)
		{
			first = Min(first, SIFT_PAYLOAD_PAGE(lg->base + from));
			last = Max(last, SIFT_PAYLOAD_PAGE(lg->base + end - 1));
		}
	}
	if (nw == 0 || (!dense && first != UINT64_MAX && last - first > 1))
	{
		pfree(want);
		return false;
	}
	*bytes = sift_lazy_granule_load(gf->rel, gf->lg, want, nw);
	if (gf->s->grans != NULL)
		gf->s->grans->bytes_compressed += *bytes;
	pfree(want);
	return true;
}

static bool
gf_runnable(void *ctx, uint32 g, int slot)
{
	GranuleFilter *gf = ctx;

	return !gf->decided[slot] && !gf->exceptions[slot] && gf->s->cf_ok[slot];
}

bool
sift_f2_cfilt_apply_res(SiftCfiltResult res, uint64 *mask, const uint64 *recheck, bool has_recheck,
						uint32 nrows, uint64 *active, uint32 *nactive, bool *decided)
{
	if (res == SIFT_CFILT_UNSUPPORTED)
		return false;
	if (res == SIFT_CFILT_ALL_FALSE)
	{
		memset(active, 0, sizeof(uint64) * SIFT_CFILT_WORDS);
		*nactive = 0;
		*decided = true;
	}
	else if (res == SIFT_CFILT_BITS)
	{
		if (has_recheck)
		{
			uint64		any_rc = 0;
			uint32		nw = (nrows + 63) / 64;

			for (uint32 w = 0; w < nw; w++)
				mask[w] |= recheck[w];
			*nactive = sift_aggk->mask_and_gran(active, active, mask, (uint16) nrows);
			for (uint32 w = 0; w < nw; w++)
				any_rc |= active[w] & recheck[w];
			*decided = (*nactive == 0 || any_rc == 0);
		}
		else
		{
			*nactive = sift_aggk->mask_and_gran(active, active, mask, (uint16) nrows);
			*decided = true;
		}
	}
	else
		*decided = true;
	return true;
}

static bool
gf_eval(void *ctx, uint32 g, int slot, uint32 nrows, uint64 *active, uint32 *nactive)
{
	GranuleFilter *gf = ctx;
	uint64		mask[SIFT_CFILT_WORDS + 2];
	uint64		recheck[SIFT_CFILT_WORDS + 2];
	bool		has_recheck = false;
	SiftCfiltResult res = sift_granule_filter_compressed_live_ex(gf->v, &gf->pp->cf[slot], active, mask, recheck, &has_recheck);

	if (!sift_f2_cfilt_apply_res(res, mask, recheck, has_recheck, nrows, active, nactive, &gf->decided[slot]))
		return false;
	F2_STAT(compressed);
	return true;
}

static double
gf_now_ns(void *ctx)
{
	GranuleFilter *gf = ctx;
	instr_time	t;

	INSTR_TIME_SET_CURRENT(t);
	INSTR_TIME_SUBTRACT(t, gf->t0);
	return (double) INSTR_TIME_GET_NANOSEC(t);
}

static uint32
gf_chunk_len(void *ctx, uint32 g, int col)
{
	return ((const SiftGranuleHeader *) ((GranuleFilter *) ctx)->lg->rec)->chunks[col + 1].len;
}

const SiftLfOps sift_f2_granule_filter_ops = {gf_load_cols, gf_load_whole, gf_eval, gf_now_ns, gf_chunk_len, gf_runnable};

uint64
sift_f2_colview_decoded_bytes(const ColView *cv, int n, const uint16 *rows, int nrows)
{
	const uint64 cnt = (uint64) (rows != NULL ? nrows : n);
	uint64		bytes = cnt;	/* validity/null flags */

	if (cv->kind == SIFT_CELL_INT)
		bytes += cnt * sizeof(int64);
	else if (cv->kind == SIFT_CELL_F8)
		bytes += cnt * sizeof(double);
	else if (cv->dcode != NULL)
		bytes += cnt * sizeof(uint32);
	else if (cv->slen != NULL)
	{
		bytes += cnt * sizeof(uint32);
		if (rows != NULL)
			for (int j = 0; j < nrows; j++)
				bytes += cv->slen[rows[j]];
		else
			for (int r = 0; r < n; r++)
				bytes += cv->slen[r];
	}
	return bytes;
}

void
sift_f2_scan_decode_pred_views(const F2Scan *s, const SiftColSchema *schema, const SiftGranuleView *v, const bool *decided, int n, const uint16 *rows, int nrows, ColView *views)
{
	for (int k = 0; k < s->npreds; k++)
	{
		if (decided[k])
			continue;
		if (s->preds[k].op == SIFT_COLOP_KEY_EXISTS)
		{
			if (views[s->preds[k].col].keyp == NULL)
			{
				views[s->preds[k].col].keyp = sift_f2_decode_keyp(v, s->preds[k].col, n);
				if (s->grans != NULL)
					s->grans->bytes_decoded += (uint64) n;
			}
			continue;
		}
		for (int c = s->preds[k].col; c < s->preds[k].col + sift_f2_pred_nleaves(schema->cols, &s->preds[k]); c++)
			if (views[c].isnull == NULL)
			{
				views[c] = sift_f2_decode_view(&schema->cols[c], v, c, n, false, rows, nrows);
				if (s->grans != NULL)
					s->grans->bytes_decoded += sift_f2_colview_decoded_bytes(&views[c], n, rows, nrows);
			}
	}
}

void
sift_f2_scan_decode_payload_views(const F2Scan *s, const SiftColSchema *schema, const SiftGranuleView *v, int n, const uint16 *rows, int nrows, ColView *views)
{
	for (int j = 0; s->sink == NULL && j < s->nret; j++)
		if (views[s->ret_leaf[j]].isnull == NULL)
		{
			views[s->ret_leaf[j]] = sift_f2_decode_view(&schema->cols[s->ret_leaf[j]], v, s->ret_leaf[j], n, false, rows, nrows);
			if (s->grans != NULL)
				s->grans->bytes_decoded += sift_f2_colview_decoded_bytes(&views[s->ret_leaf[j]], n, rows, nrows);
		}
	for (int j = 0; j < s->nsink_leaves; j++)
	{
		const int	leaf = s->sink_leaves[j];

		if (views[leaf].isnull == NULL)
		{
			views[leaf] = sift_f2_decode_view(&schema->cols[leaf], v, leaf, n, s->sink_dict != NULL && s->sink_dict[j], rows, nrows);
			if (s->grans != NULL)
				s->grans->bytes_decoded += sift_f2_colview_decoded_bytes(&views[leaf], n, rows, nrows);
		}
		if (schema->cols[leaf].path[0] != '\0' && views[leaf].xpay == NULL)
			sift_f2_decode_payloads(v, leaf, &views[leaf]);
	}
}

/* The rows of the granule that pass every predicate the chunks could tell, and the predicates they decided */
uint32
sift_f2_filter_chunks(Relation rel, F2Scan *s, uint32 g, SiftLazyGranule *lg, const SiftGranuleView *v, const PartPreds *pp, const bool *exceptions, bool *decided, uint64 *active)
{
	GranuleFilter gf = {.rel = rel,.s = s,.lg = lg,.v = v,.pp = pp,.exceptions = exceptions,.decided = decided};

	INSTR_TIME_SET_CURRENT(gf.t0);
	s->lf.ctx = &gf;
	return sift_lf_granule(&s->lf, g, lg->gd.nrows, active).n_active;
}
