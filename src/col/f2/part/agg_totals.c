/*
 * col/f2/part/agg_totals.c - persistent per-granule and per-part aggregate totals (SEC_AGG_TOTALS, 0x0216).
 */
#include "core/host.h"
#include "core/bounds.h"

#include "col/f2/part/agg_totals.h"
#include "core/hash.h"

typedef struct TotalsBuildCol
{
	uint16		leaf;
	uint8		kind;
	uint8		flags;
	int32		scale;
	uint64		nn;
	uint64		sum_lo;
	int64		sum_hi;
	int64		min;
	int64		max;
	SiftGranSum *sums;
} TotalsBuildCol;

struct SiftAggTotalsBuilder
{
	int			ncols;
	uint32		gcap;
	TotalsBuildCol *cols;
};

static bool
col_eligible(const SiftColIn *c)
{
	return c->kind == SIFT_CELL_INT && c->group1 == 0 && !c->astext &&
		(c->hint == SIFT_CHINT_AUTO || c->hint == SIFT_CHINT_NUM64);
}

static void
builder_grow(SiftAggTotalsBuilder *b, uint32 need)
{
	uint32		new_cap;

	sift_phase_visit(sift_resource_id(col_agg_totals, builder_grow_visits, count));
	if (need <= b->gcap)
		return;
	new_cap = b->gcap == 0 ? Max(need, (uint32) 16) : (uint32) Min((uint64) PG_UINT32_MAX, Max((uint64) need, (uint64) b->gcap * 2));
	for (int k = 0; k < b->ncols; k++)
	{
		const Size	old_sz = (Size) b->gcap * sizeof(SiftGranSum);
		const Size	new_sz = (Size) new_cap * sizeof(SiftGranSum);
		/* check-memory: allow one 16-byte sum per granule per eligible column of one part */
		SiftGranSum *p = b->cols[k].sums == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, new_sz) : repalloc_huge(b->cols[k].sums, new_sz);

		memset((char *) p + old_sz, 0, new_sz - old_sz);
		b->cols[k].sums = p;
	}
	b->gcap = new_cap;
}

SiftAggTotalsBuilder *
sift_part_agg_totals_begin(int nc, const SiftColIn *cols, uint32 ng_hint)
{
	int			n = 0;
	SiftAggTotalsBuilder *b;

	sift_phase_visit(sift_resource_id(col_agg_totals, part_begin_visits, count));
	for (int c = 0; c < nc; c++)
		n += col_eligible(&cols[c]);
	if (n == 0)
		return NULL;
	b = palloc0(sizeof(*b));
	b->ncols = n;
	b->cols = palloc0(n * sizeof(TotalsBuildCol));
	n = 0;
	for (int c = 0; c < nc; c++)
	{
		if (!col_eligible(&cols[c]))
			continue;
		b->cols[n++] = (TotalsBuildCol) {
			.leaf = (uint16) c,
			.kind = cols[c].hint == SIFT_CHINT_NUM64 ? SIFT_AGGTOT_NUM64 : SIFT_AGGTOT_INT,
			.scale = cols[c].hint == SIFT_CHINT_NUM64 ? (int32) cols[c].scale : 0,
			.min = PG_INT64_MAX,
			.max = PG_INT64_MIN
		};
	}
	if (ng_hint > 0)
		builder_grow(b, ng_hint);
	return b;
}

static bool
gran_has_exc(const SiftColIn *col, int cnt)
{
	sift_phase_visit(sift_resource_id(col_agg_totals, gran_has_exc_visits, count));
	if (col->tag == NULL)
		return false;
	for (int r = 0; r < cnt; r++)
		if (col->tag[r] != 0)
			return true;
	return false;
}

static SiftGranSum
gran_sum_i64(const SiftColIn *col, int cnt, uint64 *nn_out, int64 *min_out, int64 *max_out)
{
	const int64 *x = col->i;
	const bool *isnull = col->isnull;
	int64		hi = 0;
	uint64		lo = 0;
	uint64		nn = 0;
	int64		mn = PG_INT64_MAX;
	int64		mx = PG_INT64_MIN;
	uint64		glo;
	int64		ghi;

	sift_phase_visit(sift_resource_id(col_agg_totals, gran_sum_i64_visits, count));
	for (int r = 0; r < cnt; r++)
	{
		uint64		u;
		int64		v;

		if (isnull != NULL && isnull[r])
			continue;
		v = x[r];
		u = (uint64) v;
		hi += (int64) (int32) (u >> 32);
		lo += u & UINT64CONST(0xFFFFFFFF);
		nn++;
		if (v < mn)
			mn = v;
		if (v > mx)
			mx = v;
	}
	glo = (uint64) hi << 32;
	ghi = hi >= 0 ? (int64) ((uint64) hi >> 32) : (int64) (~((~(uint64) hi) >> 32));
	if (glo + lo < glo)
		ghi++;
	glo += lo;
	*nn_out = nn;
	*min_out = mn;
	*max_out = mx;
	return (SiftGranSum) {.lo = glo,.hi = ghi};
}

void
sift_part_agg_totals_add_granule(SiftAggTotalsBuilder *b, uint32 g, int cnt, int nc, const SiftColIn *gcols)
{
	sift_phase_visit(sift_resource_id(col_agg_totals, add_granule_visits, count));
	if (b == NULL)
		return;
	builder_grow(b, g + 1);
	for (int k = 0; k < b->ncols; k++)
	{
		TotalsBuildCol *tc = &b->cols[k];
		const SiftColIn *col;
		uint64		gnn = 0;
		int64		gmin = PG_INT64_MAX;
		int64		gmax = PG_INT64_MIN;
		SiftGranSum gs;

		if (tc->leaf >= (uint16) nc)
			continue;
		col = &gcols[tc->leaf];
		if (gran_has_exc(col, cnt))
		{
			tc->flags |= SIFT_AGGTOT_F_HAS_EXC;
			tc->sums[g] = (SiftGranSum) {0, 0};
			continue;
		}
		gs = gran_sum_i64(col, cnt, &gnn, &gmin, &gmax);
		tc->sums[g] = gs;
		tc->nn += gnn;
		if (!sift_agg_totals_i128_add(&tc->sum_lo, &tc->sum_hi, gs.lo, gs.hi))
			tc->flags |= SIFT_AGGTOT_F_OVERFLOW;
		if (gnn > 0)
		{
			if (!(tc->flags & SIFT_AGGTOT_F_HAS_MINMAX))
			{
				tc->min = gmin;
				tc->max = gmax;
				tc->flags |= SIFT_AGGTOT_F_HAS_MINMAX;
			}
			else
			{
				if (gmin < tc->min)
					tc->min = gmin;
				if (gmax > tc->max)
					tc->max = gmax;
			}
		}
	}
}

void *
sift_part_agg_totals_finish(SiftAggTotalsBuilder *b, uint32 ngranules, uint64 *len_out)
{
	const uint64 col_bytes = (uint64) ngranules * sizeof(SiftGranSum);
	uint64		hdr_bytes;
	uint64		total_bytes;
	char	   *buf;
	SiftAggTotalsHdr *hdr;
	SiftAggTotalsCol *cols;

	sift_phase_visit(sift_resource_id(col_agg_totals, part_finish_visits, count));
	*len_out = 0;
	if (b == NULL || b->ncols == 0 || ngranules == 0)
		return NULL;
	hdr_bytes = sizeof(SiftAggTotalsHdr) + (uint64) b->ncols * sizeof(SiftAggTotalsCol);
	total_bytes = hdr_bytes + (uint64) b->ncols * col_bytes;
	/* check-memory: allow one SEC_AGG_TOTALS section for one part */
	buf = MemoryContextAllocHuge(CurrentMemoryContext, (Size) total_bytes);
	hdr = (SiftAggTotalsHdr *) buf;
	*hdr = (SiftAggTotalsHdr) {
		.magic = SIFT_AGG_TOTALS_MAGIC,
		.version = SIFT_AGG_TOTALS_VERSION,
		.ncols = (uint16) b->ncols,
		.ngranules = ngranules,
		.flags = 0
	};
	cols = (SiftAggTotalsCol *) (buf + sizeof(SiftAggTotalsHdr));
	for (int k = 0; k < b->ncols; k++)
	{
		const TotalsBuildCol *tc = &b->cols[k];
		const uint64 off = hdr_bytes + (uint64) k * col_bytes;

		memcpy(buf + off, tc->sums, (Size) col_bytes);
		cols[k] = (SiftAggTotalsCol) {
			.leaf = tc->leaf,
			.kind = tc->kind,
			.flags = tc->flags,
			.scale = tc->scale,
			.sums_off = off,
			.nn = tc->nn,
			.sum_lo = tc->sum_lo,
			.sum_hi = tc->sum_hi,
			.min = (tc->flags & SIFT_AGGTOT_F_HAS_MINMAX) ? tc->min : 0,
			.max = (tc->flags & SIFT_AGGTOT_F_HAS_MINMAX) ? tc->max : 0,
			.sums_crc = sift_crc32c(buf + off, (Size) col_bytes),
			.reserved = 0
		};
	}
	*len_out = total_bytes;
	return buf;
}

bool
sift_agg_totals_validate(const void *sec, uint64 len, uint32 ngranules,
						 const SiftAggTotalsHdr **hdr_out, const SiftAggTotalsCol **cols_out)
{
	const SiftAggTotalsHdr *hdr;
	const SiftAggTotalsCol *cols;
	uint64		hdr_bytes;
	uint64		col_bytes;

	sift_phase_visit(sift_resource_id(col_agg_totals, totals_validate_visits, count));
	if (sec == NULL || len < sizeof(SiftAggTotalsHdr))
		return false;
	hdr = (const SiftAggTotalsHdr *) sec;
	if (hdr->magic != SIFT_AGG_TOTALS_MAGIC || hdr->version != SIFT_AGG_TOTALS_VERSION ||
		hdr->ngranules != ngranules || hdr->flags != 0)
		return false;
	hdr_bytes = sizeof(SiftAggTotalsHdr) + (uint64) hdr->ncols * sizeof(SiftAggTotalsCol);
	if (hdr_bytes > len)
		return false;
	col_bytes = (uint64) ngranules * sizeof(SiftGranSum);
	cols = (const SiftAggTotalsCol *) ((const char *) sec + sizeof(SiftAggTotalsHdr));
	for (uint16 k = 0; k < hdr->ncols; k++)
	{
		if (k > 0 && cols[k].leaf <= cols[k - 1].leaf)
			return false;
		if (cols[k].kind != SIFT_AGGTOT_INT && cols[k].kind != SIFT_AGGTOT_NUM64)
			return false;
		if (cols[k].sums_off < hdr_bytes || cols[k].sums_off > len || len - cols[k].sums_off < col_bytes ||
			(cols[k].sums_off & 7) != 0)
			return false;
	}
	if (hdr_out != NULL)
		*hdr_out = hdr;
	if (cols_out != NULL)
		*cols_out = cols;
	return true;
}

const char *
sift_agg_totals_check(const void *sec, uint64 len, uint32 ngranules, uint16 part_ncols)
{
	const SiftAggTotalsHdr *hdr;
	const SiftAggTotalsCol *cols;

	sift_phase_visit(sift_resource_id(col_agg_totals, totals_check_visits, count));
	if (!sift_agg_totals_validate(sec, len, ngranules, &hdr, &cols))
		return "SEC_AGG_TOTALS header or column directory is invalid";
	for (uint16 k = 0; k < hdr->ncols; k++)
	{
		const SiftGranSum *sums;
		uint64		lo = 0;
		int64		hi = 0;
		bool		over = false;

		if (cols[k].leaf >= part_ncols)
			return "SEC_AGG_TOTALS column leaf out of range";
		sums = sift_agg_totals_col_sums(sec, len, hdr, &cols[k]);
		if (sums == NULL)
			return "SEC_AGG_TOTALS column sums CRC mismatch";
		if ((cols[k].flags & (SIFT_AGGTOT_F_HAS_EXC | SIFT_AGGTOT_F_OVERFLOW)) != 0)
			continue;
		for (uint32 g = 0; g < ngranules; g++)
			if (!sift_agg_totals_i128_add(&lo, &hi, sums[g].lo, sums[g].hi))
				over = true;
		if (over || lo != cols[k].sum_lo || hi != cols[k].sum_hi)
			return "SEC_AGG_TOTALS part sum does not match granule sums";
	}
	return NULL;
}

const SiftAggTotalsCol *
sift_agg_totals_find(const SiftAggTotalsHdr *hdr, const SiftAggTotalsCol *cols, uint16 leaf)
{
	uint16		lo = 0;
	uint16		hi = hdr->ncols;

	sift_phase_visit(sift_resource_id(col_agg_totals, totals_find_visits, count));
	while (lo < hi)
	{
		const uint16 mid = lo + (hi - lo) / 2;

		if (cols[mid].leaf == leaf)
			return &cols[mid];
		if (cols[mid].leaf < leaf)
			lo = mid + 1;
		else
			hi = mid;
	}
	return NULL;
}

const SiftGranSum *
sift_agg_totals_col_sums(const void *sec, uint64 len, const SiftAggTotalsHdr *hdr, const SiftAggTotalsCol *col)
{
	const uint64 col_bytes = (uint64) hdr->ngranules * sizeof(SiftGranSum);
	const char *p;

	if (col->sums_off > len || len - col->sums_off < col_bytes)
		return NULL;
	p = (const char *) sec + col->sums_off;
	if (sift_crc32c(p, (Size) col_bytes) != col->sums_crc)
		return NULL;
	return (const SiftGranSum *) p;
}

void *
sift_part_agg_totals_join(Relation rel, SiftPart *const *src, int n, uint32 total_ng, uint64 *len_out)
{
	const void **secs;
	uint64	   *lens;
	const SiftAggTotalsHdr **hdrs;
	const SiftAggTotalsCol **cols;
	uint16		ncols;
	uint64		hdr_bytes;
	uint64		col_bytes;
	uint64		total_bytes;
	char	   *out;
	SiftAggTotalsHdr *ohdr;
	SiftAggTotalsCol *ocols;

	sift_phase_visit(sift_resource_id(col_agg_totals, part_join_visits, count));
	*len_out = 0;
	if (n <= 0 || total_ng == 0)
		return NULL;
	secs = palloc0(n * sizeof(void *));
	lens = palloc0(n * sizeof(uint64));
	hdrs = palloc0(n * sizeof(SiftAggTotalsHdr *));
	cols = palloc0(n * sizeof(SiftAggTotalsCol *));
	for (int i = 0; i < n; i++)
	{
		secs[i] = sift_part_read_section(rel, src[i], SEC_AGG_TOTALS, &lens[i]);
		if (secs[i] == NULL || !sift_agg_totals_validate(secs[i], lens[i], src[i]->hdr.ngranules, &hdrs[i], &cols[i]))
			return NULL;
		if (i > 0)
		{
			if (hdrs[i]->ncols != hdrs[0]->ncols)
				return NULL;
			for (uint16 k = 0; k < hdrs[0]->ncols; k++)
				if (cols[i][k].leaf != cols[0][k].leaf || cols[i][k].kind != cols[0][k].kind ||
					cols[i][k].scale != cols[0][k].scale)
					return NULL;
		}
	}
	ncols = hdrs[0]->ncols;
	if (ncols == 0)
		return NULL;
	hdr_bytes = sizeof(SiftAggTotalsHdr) + (uint64) ncols * sizeof(SiftAggTotalsCol);
	col_bytes = (uint64) total_ng * sizeof(SiftGranSum);
	total_bytes = hdr_bytes + (uint64) ncols * col_bytes;
	/* check-memory: allow one joined SEC_AGG_TOTALS section */
	out = MemoryContextAllocHuge(CurrentMemoryContext, (Size) total_bytes);
	ohdr = (SiftAggTotalsHdr *) out;
	*ohdr = (SiftAggTotalsHdr) {
		.magic = SIFT_AGG_TOTALS_MAGIC,
		.version = SIFT_AGG_TOTALS_VERSION,
		.ncols = ncols,
		.ngranules = total_ng,
		.flags = 0
	};
	ocols = (SiftAggTotalsCol *) (out + sizeof(SiftAggTotalsHdr));
	for (uint16 k = 0; k < ncols; k++)
	{
		const uint64 off = hdr_bytes + (uint64) k * col_bytes;
		SiftGranSum *dst = (SiftGranSum *) (out + off);
		SiftAggTotalsCol acc = {
			.leaf = cols[0][k].leaf,
			.kind = cols[0][k].kind,
			.scale = cols[0][k].scale,
			.sums_off = off,
			.min = PG_INT64_MAX,
			.max = PG_INT64_MIN
		};
		uint32		goff = 0;

		for (int i = 0; i < n; i++)
		{
			const SiftAggTotalsCol *sc = &cols[i][k];
			const SiftGranSum *ss = sift_agg_totals_col_sums(secs[i], lens[i], hdrs[i], sc);

			if (ss == NULL)
				return NULL;
			memcpy(dst + goff, ss, (Size) hdrs[i]->ngranules * sizeof(SiftGranSum));
			goff += hdrs[i]->ngranules;
			acc.flags |= sc->flags & (SIFT_AGGTOT_F_HAS_EXC | SIFT_AGGTOT_F_OVERFLOW);
			acc.nn += sc->nn;
			if (!sift_agg_totals_i128_add(&acc.sum_lo, &acc.sum_hi, sc->sum_lo, sc->sum_hi))
				acc.flags |= SIFT_AGGTOT_F_OVERFLOW;
			if (sc->flags & SIFT_AGGTOT_F_HAS_MINMAX)
			{
				if (!(acc.flags & SIFT_AGGTOT_F_HAS_MINMAX))
				{
					acc.min = sc->min;
					acc.max = sc->max;
					acc.flags |= SIFT_AGGTOT_F_HAS_MINMAX;
				}
				else
				{
					if (sc->min < acc.min)
						acc.min = sc->min;
					if (sc->max > acc.max)
						acc.max = sc->max;
				}
			}
		}
		if (!(acc.flags & SIFT_AGGTOT_F_HAS_MINMAX))
			acc.min = acc.max = 0;
		acc.sums_crc = sift_crc32c(dst, (Size) col_bytes);
		ocols[k] = acc;
	}
	*len_out = total_bytes;
	return out;
}
