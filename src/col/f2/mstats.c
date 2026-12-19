/*
 * col/f2/mstats.c - writer, reader, and merge operations for SEC_MERGEABLE_STATS (col/f2/mstats.h).
 * Portable (core/host.h only).
 */
#include "core/host.h"

#include <math.h>

#include "col/f2/mstats.h"
#include "col/hist.h"
#include "col/kll.h"

#define SS_CAP			64		/* Space-Saving slots during build */

static inline uint64
mix64(uint64 x)
{
	x += UINT64CONST(0x9E3779B97F4A7C15);
	x = (x ^ (x >> 30)) * UINT64CONST(0xBF58476D1CE4E5B9);
	x = (x ^ (x >> 27)) * UINT64CONST(0x94D049BB133111EB);
	return x ^ (x >> 31);
}

uint64
sift_mstats_hash_i64(int64 v)
{
	return mix64((uint64) v);
}

uint64
sift_mstats_hash_bytes(const void *p, uint32 len)
{
	const uint8 *b = (const uint8 *) p;
	uint64		h = UINT64CONST(0xCBF29CE484222325);

	for (uint32 i = 0; i < len; i++)
		h = (h ^ b[i]) * UINT64CONST(0x100000001B3);
	return mix64(h ^ len);
}

void
sift_mstats_ndv_add_hash(SiftMStatsNdv *s, uint64 h)
{
	uint32		idx = (uint32) (h >> 56);
	uint8		rank = (uint8) (__builtin_clzll((h << 8) | (UINT64CONST(1) << 7)) + 1);

	if (rank > s->reg[idx])
		s->reg[idx] = rank;
}

void
sift_mstats_ndv_merge(SiftMStatsNdv *dst, const SiftMStatsNdv *src)
{
	for (int i = 0; i < SIFT_MSTATS_NDV_REGS; i++)
		if (src->reg[i] > dst->reg[i])
			dst->reg[i] = src->reg[i];
}

uint64
sift_mstats_ndv_estimate(const SiftMStatsNdv *s)
{
	const double m = (double) SIFT_MSTATS_NDV_REGS;
	double		sum = 0.0,
				e;
	int			zeros = 0;

	for (int i = 0; i < SIFT_MSTATS_NDV_REGS; i++)
	{
		sum += ldexp(1.0, -s->reg[i]);
		zeros += s->reg[i] == 0;
	}
	if (zeros == SIFT_MSTATS_NDV_REGS)
		return 0;
	e = (0.7213 / (1.0 + 1.079 / m)) * m * m / sum;
	if (e <= 2.5 * m && zeros > 0)
		e = m * log(m / (double) zeros);
	return (uint64) (e + 0.5);
}

/* ---- reader ---- */

static bool
range_ok(uint64 off, uint64 sz, uint64 total)
{
	return off <= total && sz <= total - off;
}

const char *
sift_mstats_open(const void *blob, uint64 len, uint16 ncols, uint32 ngranules, SiftMStats *ms)
{
	SiftMStatsHdr hdr;
	uint64		dir_end;

	if (blob == NULL || len < sizeof(hdr))
		return "the mergeable statistics are shorter than their header";
	memcpy(&hdr, blob, sizeof(hdr));
	if (hdr.magic != SIFT_MSTATS_MAGIC || hdr.version != SIFT_MSTATS_VERSION)
		return "the mergeable statistics have another magic or version";
	if (hdr.flags != 0)
		return "the mergeable statistics have flags this build does not know";
	if (hdr.ncols != ncols || (ngranules != 0 && hdr.ngranules != ngranules))
		return "the mergeable statistics are of another schema or part than the one read";
	if (hdr.njoints > SIFT_MSTATS_JOINT_MAX)
		return "the mergeable statistics have more joint pairs than allowed";
	dir_end = sizeof(hdr) + (uint64) hdr.ncols * sizeof(SiftMStatsCol) +
		(uint64) hdr.njoints * sizeof(SiftMStatsJoint);
	if (dir_end > len)
		return "the mergeable statistics directory extends past the section";

	ms->base = (const uint8 *) blob;
	ms->len = len;
	ms->hdr = hdr;
	ms->cols = ms->base + sizeof(hdr);
	ms->joints = ms->cols + (uint64) hdr.ncols * sizeof(SiftMStatsCol);

	for (uint16 c = 0; c < hdr.ncols; c++)
	{
		SiftMStatsCol mc = sift_mstats_col_get(ms, c);

		if (mc.n_mcv > SIFT_MSTATS_MCV_MAX || (mc.n_hist != 0 && mc.n_hist != SIFT_MSTATS_HIST_BINS))
			return "the mergeable statistics have invalid MCV or histogram counts";
		if ((mc.flags & SIFT_MCOL_HAS_NDV) && (mc.ndv_off < dir_end || !range_ok(mc.ndv_off, SIFT_MSTATS_NDV_REGS, len)))
			return "the mergeable statistics NDV sketch lies outside the section";
		if ((mc.flags & SIFT_MCOL_HAS_MCV) && mc.n_mcv > 0 &&
			(mc.mcv_off < dir_end || !range_ok(mc.mcv_off, (uint64) mc.n_mcv * sizeof(SiftMStatsMcv), len)))
			return "the mergeable statistics MCV list lies outside the section";
		if ((mc.flags & SIFT_MCOL_HAS_HIST) && mc.n_hist > 0 &&
			(mc.hist_off < dir_end || !range_ok(mc.hist_off, (uint64) (mc.n_hist + 1) * sizeof(int64), len)))
			return "the mergeable statistics histogram lies outside the section";
	}
	for (uint16 j = 0; j < hdr.njoints; j++)
	{
		SiftMStatsJoint mj = sift_mstats_joint_get(ms, j);

		if (mj.col_a >= hdr.ncols || mj.col_b >= hdr.ncols || mj.col_a == mj.col_b)
			return "the mergeable statistics joint pair names an invalid column";
		if (mj.ndv_off < dir_end || !range_ok(mj.ndv_off, SIFT_MSTATS_NDV_REGS, len))
			return "the mergeable statistics joint NDV sketch lies outside the section";
	}
	return NULL;
}

SiftMStatsCol
sift_mstats_col_get(const SiftMStats *ms, int c)
{
	SiftMStatsCol mc;

	memcpy(&mc, ms->cols + (size_t) c * sizeof(mc), sizeof(mc));
	return mc;
}

bool
sift_mstats_col_ndv(const SiftMStats *ms, int c, SiftMStatsNdv *out)
{
	SiftMStatsCol mc = sift_mstats_col_get(ms, c);

	if (!(mc.flags & SIFT_MCOL_HAS_NDV) || mc.ndv_off == 0)
		return false;
	memcpy(out->reg, ms->base + mc.ndv_off, SIFT_MSTATS_NDV_REGS);
	return true;
}

int
sift_mstats_col_mcvs(const SiftMStats *ms, int c, SiftMStatsMcv *out, int max_out)
{
	SiftMStatsCol mc = sift_mstats_col_get(ms, c);
	int			n;

	if (!(mc.flags & SIFT_MCOL_HAS_MCV) || mc.n_mcv == 0)
		return 0;
	n = Min((int) mc.n_mcv, max_out);
	for (int i = 0; i < n; i++)
		memcpy(&out[i], ms->base + mc.mcv_off + (size_t) i * sizeof(SiftMStatsMcv), sizeof(SiftMStatsMcv));
	return n;
}

int
sift_mstats_col_hist(const SiftMStats *ms, int c, int64 *fences_out)
{
	SiftMStatsCol mc = sift_mstats_col_get(ms, c);

	if (!(mc.flags & SIFT_MCOL_HAS_HIST) || mc.n_hist == 0)
		return 0;
	memcpy(fences_out, ms->base + mc.hist_off, (size_t) (mc.n_hist + 1) * sizeof(int64));
	return (int) mc.n_hist;
}

SiftMStatsJoint
sift_mstats_joint_get(const SiftMStats *ms, int j)
{
	SiftMStatsJoint mj;

	memcpy(&mj, ms->joints + (size_t) j * sizeof(mj), sizeof(mj));
	return mj;
}

bool
sift_mstats_joint_ndv(const SiftMStats *ms, int j, SiftMStatsNdv *out)
{
	SiftMStatsJoint mj = sift_mstats_joint_get(ms, j);

	if (mj.ndv_off == 0)
		return false;
	memcpy(out->reg, ms->base + mj.ndv_off, SIFT_MSTATS_NDV_REGS);
	return true;
}

/* ---- weighted histogram merge ---- */

SiftMStatsHistSrc
sift_mstats_hist_src(const SiftMStatsCol *mc, const int64 *fences, int nb, const SiftMStatsMcv *mcvs, int n_mcv, double weight)
{
	const bool	rest = (mc->flags & SIFT_MCOL_HIST_REST) != 0;
	double		rows = (double) mc->nonnull_rows;

	for (int i = 0; rest && i < n_mcv; i++)
		rows -= (double) mcvs[i].count;
	return (SiftMStatsHistSrc) {.fences = fences, .nb = (uint8) nb, .rest = rest, .rows = Max(rows, 0.0), .weight = weight, .mcvs = mcvs, .n_mcv = n_mcv};
}

static bool
kept_has(const uint64 *kept, int n, uint64 v)
{
	for (int i = 0; i < n; i++)
		if (kept[i] == v)
			return true;
	return false;
}

/* a common value of a rest source that the merged histogram counts: all of them when the merge is of every row, else those the merged list drops */
static bool
hist_point(const SiftMStatsHistSrc *s, int i, bool rest, const uint64 *kept, int n_kept)
{
	return s->rest && !(rest && kept_has(kept, n_kept, s->mcvs[i].val_or_hash));
}

/* the rows at most x the merged histogram describes */
static double
merged_rows_le(const SiftMStatsHistSrc *src, int n, bool rest, const uint64 *kept, int n_kept, int64 x)
{
	double		r = 0;

	for (int k = 0; k < n; k++)
	{
		r += src[k].weight * src[k].rows * sift_hist_range(src[k].fences, src[k].nb, INT64_MIN, x);
		for (int i = 0; i < src[k].n_mcv; i++)
			if ((int64) src[k].mcvs[i].val_or_hash <= x && hist_point(&src[k], i, rest, kept, n_kept))
				r += src[k].weight * (double) src[k].mcvs[i].count;
	}
	return r;
}

bool
sift_mstats_merge_hists(const SiftMStatsHistSrc *src, int n, const uint64 *kept, int n_kept, int64 *out_fences, bool *rest)
{
	int64		lo = INT64_MAX,
				hi = INT64_MIN;
	double		total = 0;

	*rest = n > 0;
	for (int k = 0; k < n; k++)
		*rest &= src[k].rest;
	for (int k = 0; k < n; k++)
	{
		lo = Min(lo, src[k].fences[0]);
		hi = Max(hi, src[k].fences[src[k].nb]);
		total += src[k].weight * src[k].rows;
		for (int i = 0; i < src[k].n_mcv; i++)
			if (hist_point(&src[k], i, *rest, kept, n_kept))
			{
				lo = Min(lo, (int64) src[k].mcvs[i].val_or_hash);
				hi = Max(hi, (int64) src[k].mcvs[i].val_or_hash);
				total += src[k].weight * (double) src[k].mcvs[i].count;
			}
	}
	if (total <= 0 || lo > hi)
		return false;
	out_fences[0] = lo;
	out_fences[SIFT_MSTATS_HIST_BINS] = hi;
	for (int b = 1; b < SIFT_MSTATS_HIST_BINS; b++)
	{
		const double target = total * b / SIFT_MSTATS_HIST_BINS;
		int64		a = lo,
					c = hi;

		while (a < c)
		{
			int64		mid = a + (int64) (((uint64) c - (uint64) a) / 2);

			if (merged_rows_le(src, n, *rest, kept, n_kept, mid) < target)
				a = mid + 1;
			else
				c = mid;
		}
		out_fences[b] = Max(out_fences[b - 1], a);
	}
	return true;
}

/* ---- writer ---- */

typedef struct SsSlot
{
	uint64		val;
	uint64		count;
	uint64		err;
} SsSlot;

typedef struct MColAcc
{
	SiftMStatsNdv ndv;
	SsSlot		ss[SS_CAP];
	int			n_ss;
	SiftKll		hist;			/* the quantiles of an integer column, for the fences of its histogram */
	int64		min_i64;
	int64		max_i64;
	uint64		nonnull;
	uint32		exact_ndv;
	bool		is_int;
	bool		is_str;
	bool		exact;
} MColAcc;

typedef struct MJointAcc
{
	uint16		col_a;
	uint16		col_b;
	bool		active;
	SiftMStatsNdv ndv;
} MJointAcc;

struct SiftMStatsBuilder
{
	uint16		ncols;
	uint16		njoints;
	MColAcc	   *col;
	MJointAcc	joints[SIFT_MSTATS_JOINT_MAX];
};

SiftMStatsBuilder *
sift_mstats_begin(uint16 ncols)
{
	SiftMStatsBuilder *b = palloc0(sizeof(SiftMStatsBuilder));

	b->ncols = ncols;
	b->col = palloc0(sizeof(MColAcc) * Max(ncols, 1));
	for (uint16 c = 0; c < ncols; c++)
	{
		b->col[c].min_i64 = INT64_MAX;
		b->col[c].max_i64 = INT64_MIN;
		sift_kll_init_seeded(&b->col[c].hist, SIFT_KLL_K_DEFAULT, c, CurrentMemoryContext);
	}
	return b;
}

void
sift_mstats_free(SiftMStatsBuilder *b)
{
	if (b == NULL)
		return;
	for (uint16 c = 0; c < b->ncols; c++)
		sift_kll_free(&b->col[c].hist);
	pfree(b->col);
	pfree(b);
}

static void
ss_add(MColAcc *a, uint64 val, uint64 repeat)
{
	int			min_idx = 0;

	for (int i = 0; i < a->n_ss; i++)
	{
		if (a->ss[i].val == val)
		{
			a->ss[i].count += repeat;
			return;
		}
		if (a->ss[i].count < a->ss[min_idx].count)
			min_idx = i;
	}
	if (a->n_ss < SS_CAP)
	{
		a->ss[a->n_ss].val = val;
		a->ss[a->n_ss].count = repeat;
		a->ss[a->n_ss].err = 0;
		a->n_ss++;
	}
	else
	{
		a->ss[min_idx].err = a->ss[min_idx].count;
		a->ss[min_idx].val = val;
		a->ss[min_idx].count += repeat;
	}
}

void
sift_mstats_add_int(SiftMStatsBuilder *b, int c, int64 v, uint64 repeat)
{
	MColAcc	   *a;

	if (b == NULL || c < 0 || c >= (int) b->ncols || repeat == 0)
		return;
	a = &b->col[c];
	a->is_int = true;
	a->nonnull += repeat;
	if (v < a->min_i64)
		a->min_i64 = v;
	if (v > a->max_i64)
		a->max_i64 = v;
	sift_mstats_ndv_add_hash(&a->ndv, sift_mstats_hash_i64(v));
	ss_add(a, (uint64) v, repeat);
	for (uint64 r = 0; r < repeat; r++)
		sift_kll_add(&a->hist, (double) v);
}

void
sift_mstats_add_str(SiftMStatsBuilder *b, int c, const void *p, uint32 len, uint64 repeat)
{
	MColAcc	   *a;
	uint64		h;

	if (b == NULL || c < 0 || c >= (int) b->ncols || repeat == 0)
		return;
	a = &b->col[c];
	a->is_str = true;
	a->nonnull += repeat;
	h = sift_mstats_hash_bytes(p, len);
	sift_mstats_ndv_add_hash(&a->ndv, h);
	ss_add(a, h, repeat);
}

void
sift_mstats_add_joint_hashes(SiftMStatsBuilder *b, int col_a, int col_b, uint64 ha, uint64 hb)
{
	MJointAcc  *ja = NULL;
	uint64		combined;

	if (b == NULL || col_a < 0 || col_b < 0 || col_a == col_b || col_a >= (int) b->ncols || col_b >= (int) b->ncols)
		return;
	if (col_a > col_b)
	{
		int			tmp = col_a;
		uint64		ht = ha;

		col_a = col_b;
		col_b = tmp;
		ha = hb;
		hb = ht;
	}
	for (uint16 j = 0; j < b->njoints; j++)
		if (b->joints[j].col_a == (uint16) col_a && b->joints[j].col_b == (uint16) col_b)
		{
			ja = &b->joints[j];
			break;
		}
	if (ja == NULL)
	{
		if (b->njoints >= SIFT_MSTATS_JOINT_MAX)
			return;
		ja = &b->joints[b->njoints++];
		ja->col_a = (uint16) col_a;
		ja->col_b = (uint16) col_b;
		ja->active = true;
	}
	combined = mix64(ha ^ (hb * UINT64CONST(0x9E3779B97F4A7C15)));
	sift_mstats_ndv_add_hash(&ja->ndv, combined);
}

void
sift_mstats_set_ndv_exact(SiftMStatsBuilder *b, int c, uint32 ndv)
{
	if (b == NULL || c < 0 || c >= (int) b->ncols)
		return;
	b->col[c].exact = true;
	b->col[c].exact_ndv = ndv;
}

/* the fences of the rows of an integer column that hold none of its common values; false when those are every row */
static bool
rest_fences(const MColAcc *a, const SiftMStatsMcv *mcvs, int n_mcv, int64 *f)
{
	double		vals[SIFT_MSTATS_MCV_MAX],
				ps[SIFT_MSTATS_HIST_BINS + 1],
				q[SIFT_MSTATS_HIST_BINS + 1];

	for (int i = 0; i < n_mcv; i++)
		vals[i] = (double) (int64) mcvs[i].val_or_hash;
	for (int i = 0; i <= SIFT_MSTATS_HIST_BINS; i++)
		ps[i] = (double) i / SIFT_MSTATS_HIST_BINS;
	if (!sift_kll_quantiles_without(&a->hist, vals, (uint32) n_mcv, ps, SIFT_MSTATS_HIST_BINS + 1, q))
		return false;
	f[0] = q[0] <= (double) a->min_i64 ? a->min_i64 : (int64) q[0];
	f[SIFT_MSTATS_HIST_BINS] = q[SIFT_MSTATS_HIST_BINS] >= (double) a->max_i64 ? a->max_i64 : (int64) q[SIFT_MSTATS_HIST_BINS];
	for (int i = 1; i < SIFT_MSTATS_HIST_BINS; i++)
		f[i] = Max(f[i - 1], q[i] >= (double) f[SIFT_MSTATS_HIST_BINS] ? f[SIFT_MSTATS_HIST_BINS] : (int64) q[i]);
	return true;
}

static void
sort_mcvs_desc(SiftMStatsMcv *m, int n)
{
	for (int i = 1; i < n; i++)
	{
		SiftMStatsMcv v = m[i];
		int			j = i - 1;

		while (j >= 0 && (m[j].count < v.count || (m[j].count == v.count && m[j].val_or_hash > v.val_or_hash)))
		{
			m[j + 1] = m[j];
			j--;
		}
		m[j + 1] = v;
	}
}

static uint8 *
mstats_assemble(uint16 nc, uint32 ng, uint16 nj, uint64 total_rows, uint64 off,
				const SiftMStatsCol *cols, const SiftMStatsJoint *joints,
				const void *col_ndv_base, size_t col_ndv_stride,
				const SiftMStatsMcv *mcv_buf, const int64 *hist_buf,
				const void *joint_ndv_base, size_t joint_ndv_stride)
{
	uint8	   *out = palloc0(off);
	SiftMStatsHdr hdr = {
		.magic = SIFT_MSTATS_MAGIC,
		.version = SIFT_MSTATS_VERSION,
		.ncols = nc,
		.ngranules = ng,
		.njoints = nj,
		.flags = 0,
		.total_rows = total_rows
	};

	memcpy(out, &hdr, sizeof(hdr));
	if (nc > 0)
		memcpy(out + sizeof(hdr), cols, (size_t) nc * sizeof(SiftMStatsCol));
	if (nj > 0)
		memcpy(out + sizeof(hdr) + (size_t) nc * sizeof(SiftMStatsCol), joints, (size_t) nj * sizeof(SiftMStatsJoint));
	for (uint16 c = 0; c < nc; c++)
	{
		if (cols[c].flags & SIFT_MCOL_HAS_NDV)
			memcpy(out + cols[c].ndv_off, (const char *) col_ndv_base + (size_t) c * col_ndv_stride, SIFT_MSTATS_NDV_REGS);
		if (cols[c].flags & SIFT_MCOL_HAS_MCV)
		{
			const size_t mcv_bytes = (size_t) cols[c].n_mcv * sizeof(SiftMStatsMcv);

			memcpy(out + cols[c].mcv_off, &mcv_buf[(size_t) c * SIFT_MSTATS_MCV_MAX], mcv_bytes);
		}
		if (cols[c].flags & SIFT_MCOL_HAS_HIST)
			memcpy(out + cols[c].hist_off, &hist_buf[(size_t) c * (SIFT_MSTATS_HIST_BINS + 1)],
				   (size_t) (cols[c].n_hist + 1) * sizeof(int64));
	}
	for (uint16 j = 0; j < nj; j++)
		memcpy(out + joints[j].ndv_off, (const char *) joint_ndv_base + (size_t) j * joint_ndv_stride, SIFT_MSTATS_NDV_REGS);
	return out;
}

void *
sift_mstats_finish(SiftMStatsBuilder *b, uint32 ngranules, uint64 total_rows, uint64 *len)
{
	uint16		nc = b->ncols;
	uint16		nj = b->njoints;
	SiftMStatsCol *cols = palloc0(Max(nc, 1) * sizeof(SiftMStatsCol));
	SiftMStatsJoint *joints = palloc0(Max(nj, 1) * sizeof(SiftMStatsJoint));
	SiftMStatsMcv *mcv_buf = palloc0((size_t) Max(nc, 1) * SIFT_MSTATS_MCV_MAX * sizeof(SiftMStatsMcv));
	int64	   *hist_buf = palloc0((size_t) Max(nc, 1) * (SIFT_MSTATS_HIST_BINS + 1) * sizeof(int64));
	uint64		off = sizeof(SiftMStatsHdr) + (uint64) nc * sizeof(SiftMStatsCol) +
		(uint64) nj * sizeof(SiftMStatsJoint);
	uint8	   *out;

	for (uint16 c = 0; c < nc; c++)
	{
		MColAcc	   *a = &b->col[c];
		SiftMStatsCol *mc = &cols[c];
		uint64		ndv = a->exact ? a->exact_ndv : sift_mstats_ndv_estimate(&a->ndv);

		mc->nonnull_rows = a->nonnull;
		mc->est_ndv = (uint32) Min(Max(ndv, a->nonnull > 0 ? 1 : 0), Min(a->nonnull, PG_UINT32_MAX));
		if (a->is_str && !a->is_int)
			mc->flags |= SIFT_MCOL_IS_HASH;
		if (a->exact)
			mc->flags |= SIFT_MCOL_NDV_EXACT;
		if (a->nonnull > 0)
		{
			mc->flags |= SIFT_MCOL_HAS_NDV;
			mc->ndv_off = (uint32) off;
			off += SIFT_MSTATS_NDV_REGS;
		}
		if (a->n_ss > 0 && a->nonnull > 0)
		{
			SiftMStatsMcv tmp[SS_CAP];
			int			n_cand = 0;
			int			keep = 0;

			for (int i = 0; i < a->n_ss && n_cand < SS_CAP; i++)
			{
				const uint64 guar = a->ss[i].count > a->ss[i].err ? a->ss[i].count - a->ss[i].err : 0;

				/*
				 * Drop eviction-noise slots when Space-Saving overflowed: only emit
				 * entries whose guaranteed lower bound (count - err) is a real heavy
				 * hitter, using guar so sum(mcv) never exceeds nonnull.
				 */
				if (a->ss[i].err > 0 && (guar <= 1 || guar * 2 < a->ss[i].count))
					continue;
				tmp[n_cand++] = (SiftMStatsMcv) {.val_or_hash = a->ss[i].val,.count = a->ss[i].err > 0 ? guar : a->ss[i].count};
			}
			if (n_cand > 0)
			{
				sort_mcvs_desc(tmp, n_cand);
				keep = Min(n_cand, SIFT_MSTATS_MCV_MAX);
				while (keep > 0 && a->n_ss > SIFT_MSTATS_MCV_MAX && tmp[keep - 1].count <= 1)
					keep--;
			}
			if (keep > 0)
			{
				mc->flags |= SIFT_MCOL_HAS_MCV;
				mc->n_mcv = (uint8) keep;
				mc->mcv_off = (uint32) off;
				memcpy(&mcv_buf[(size_t) c * SIFT_MSTATS_MCV_MAX], tmp, (size_t) keep * sizeof(SiftMStatsMcv));
				off += (uint64) keep * sizeof(SiftMStatsMcv);
			}
		}
		if (a->is_int && a->hist.n > 0 && rest_fences(a, &mcv_buf[(size_t) c * SIFT_MSTATS_MCV_MAX], mc->n_mcv,
													 &hist_buf[(size_t) c * (SIFT_MSTATS_HIST_BINS + 1)]))
		{
			mc->flags |= SIFT_MCOL_HAS_HIST | SIFT_MCOL_HIST_REST;
			mc->n_hist = SIFT_MSTATS_HIST_BINS;
			mc->hist_off = (uint32) off;
			off += (uint64) (SIFT_MSTATS_HIST_BINS + 1) * sizeof(int64);
		}
	}

	for (uint16 j = 0; j < nj; j++)
	{
		uint64		jndv = sift_mstats_ndv_estimate(&b->joints[j].ndv);

		joints[j].col_a = b->joints[j].col_a;
		joints[j].col_b = b->joints[j].col_b;
		joints[j].est_ndv = (uint32) Min(jndv, PG_UINT32_MAX);
		joints[j].ndv_off = (uint32) off;
		off += SIFT_MSTATS_NDV_REGS;
	}

	out = mstats_assemble(nc, ngranules, nj, total_rows, off, cols, joints,
						  nc > 0 ? b->col[0].ndv.reg : NULL, sizeof(b->col[0]),
						  mcv_buf, hist_buf,
						  nj > 0 ? b->joints[0].ndv.reg : NULL, sizeof(b->joints[0]));

	pfree(cols);
	pfree(joints);
	pfree(mcv_buf);
	pfree(hist_buf);
	sift_mstats_free(b);
	*len = off;
	return out;
}

/* ---- merge across parts (compaction) ---- */

void *
sift_mstats_merge(const void *const *blobs, const uint64 *lens, int n, uint64 *len)
{
	SiftMStats *ms;
	SiftMStatsHdr first;
	uint16		nc;
	uint32		ng = 0;
	uint64		total_rows = 0;
	SiftMStatsCol *cols;
	SiftMStatsNdv *col_ndvs;
	SiftMStatsMcv *col_mcvs;
	int64	   *col_hists;
	SiftMStatsJoint joints[SIFT_MSTATS_JOINT_MAX];
	SiftMStatsNdv joint_ndvs[SIFT_MSTATS_JOINT_MAX];
	uint16		nj = 0;
	uint64		off;
	uint8	   *out;

	if (n <= 0 || blobs == NULL || lens == NULL || blobs[0] == NULL || lens[0] < sizeof(first))
		return NULL;
	memcpy(&first, blobs[0], sizeof(first));
	nc = first.ncols;
	ms = palloc0((size_t) n * sizeof(SiftMStats));
	for (int i = 0; i < n; i++)
	{
		if (sift_mstats_open(blobs[i], lens[i], nc, 0, &ms[i]) != NULL)
		{
			pfree(ms);
			return NULL;
		}
		ng += ms[i].hdr.ngranules;
		total_rows += ms[i].hdr.total_rows;
	}

	cols = palloc0(Max(nc, 1) * sizeof(SiftMStatsCol));
	col_ndvs = palloc0(Max(nc, 1) * sizeof(SiftMStatsNdv));
	col_mcvs = palloc0((size_t) Max(nc, 1) * SIFT_MSTATS_MCV_MAX * sizeof(SiftMStatsMcv));
	col_hists = palloc0((size_t) Max(nc, 1) * (SIFT_MSTATS_HIST_BINS + 1) * sizeof(int64));
	memset(joints, 0, sizeof(joints));
	memset(joint_ndvs, 0, sizeof(joint_ndvs));

	/* Merge joint pair HLL sketches */
	for (int i = 0; i < n; i++)
	{
		for (uint16 j = 0; j < ms[i].hdr.njoints; j++)
		{
			SiftMStatsJoint mj = sift_mstats_joint_get(&ms[i], j);
			SiftMStatsNdv jndv;
			int			slot = -1;

			if (!sift_mstats_joint_ndv(&ms[i], j, &jndv))
				continue;
			for (uint16 k = 0; k < nj; k++)
				if (joints[k].col_a == mj.col_a && joints[k].col_b == mj.col_b)
				{
					slot = (int) k;
					break;
				}
			if (slot < 0)
			{
				if (nj >= SIFT_MSTATS_JOINT_MAX)
					continue;
				slot = (int) nj++;
				joints[slot].col_a = mj.col_a;
				joints[slot].col_b = mj.col_b;
			}
			sift_mstats_ndv_merge(&joint_ndvs[slot], &jndv);
		}
	}

	off = sizeof(SiftMStatsHdr) + (uint64) nc * sizeof(SiftMStatsCol) +
		(uint64) nj * sizeof(SiftMStatsJoint);

	for (uint16 c = 0; c < nc; c++)
	{
		bool		has_ndv = false;
		bool		is_hash = false;
		uint64		nonnull = 0;
		SiftMStatsMcv acc_mcv[SS_CAP * 2];
		uint64		kept[SIFT_MSTATS_MCV_MAX];
		int			n_acc = 0,
					keep = 0;
		bool		rest;
		SiftMStatsHistSrc *hs = palloc0((size_t) n * sizeof(SiftMStatsHistSrc));
		int64	   *hf_storage = palloc0((size_t) n * (SIFT_MSTATS_HIST_BINS + 1) * sizeof(int64));
		SiftMStatsMcv *pm_storage = palloc0((size_t) n * SIFT_MSTATS_MCV_MAX * sizeof(SiftMStatsMcv));
		int			nh = 0;

		for (int i = 0; i < n; i++)
		{
			SiftMStatsCol mc = sift_mstats_col_get(&ms[i], c);
			SiftMStatsNdv ndv;
			SiftMStatsMcv *pm = &pm_storage[(size_t) i * SIFT_MSTATS_MCV_MAX];
			int64	   *hf = &hf_storage[(size_t) i * (SIFT_MSTATS_HIST_BINS + 1)];
			int			nm,
						nb;

			nonnull += mc.nonnull_rows;
			if (mc.flags & SIFT_MCOL_IS_HASH)
				is_hash = true;
			if (sift_mstats_col_ndv(&ms[i], c, &ndv))
			{
				sift_mstats_ndv_merge(&col_ndvs[c], &ndv);
				has_ndv = true;
			}
			nm = sift_mstats_col_mcvs(&ms[i], c, pm, SIFT_MSTATS_MCV_MAX);
			for (int k = 0; k < nm; k++)
			{
				bool		found = false;

				for (int m = 0; m < n_acc; m++)
					if (acc_mcv[m].val_or_hash == pm[k].val_or_hash)
					{
						acc_mcv[m].count += pm[k].count;
						found = true;
						break;
					}
				if (!found && n_acc < SS_CAP * 2)
					acc_mcv[n_acc++] = pm[k];
			}
			nb = sift_mstats_col_hist(&ms[i], c, hf);
			if (nb > 0 && mc.nonnull_rows > 0)
				hs[nh++] = sift_mstats_hist_src(&mc, hf, nb, pm, nm, 1.0);
		}

		cols[c].nonnull_rows = nonnull;
		if (is_hash)
			cols[c].flags |= SIFT_MCOL_IS_HASH;
		if (has_ndv)
		{
			uint64		est = sift_mstats_ndv_estimate(&col_ndvs[c]);

			cols[c].flags |= SIFT_MCOL_HAS_NDV;
			cols[c].est_ndv = (uint32) Min(Max(est, nonnull > 0 ? 1 : 0), Min(nonnull, PG_UINT32_MAX));
			cols[c].ndv_off = (uint32) off;
			off += SIFT_MSTATS_NDV_REGS;
		}
		if (n_acc > 0)
		{
			keep = Min(n_acc, SIFT_MSTATS_MCV_MAX);
			sort_mcvs_desc(acc_mcv, n_acc);
			cols[c].flags |= SIFT_MCOL_HAS_MCV;
			cols[c].n_mcv = (uint8) keep;
			cols[c].mcv_off = (uint32) off;
			memcpy(&col_mcvs[(size_t) c * SIFT_MSTATS_MCV_MAX], acc_mcv, (size_t) keep * sizeof(SiftMStatsMcv));
			off += (uint64) keep * sizeof(SiftMStatsMcv);
		}
		for (int k = 0; k < keep; k++)
			kept[k] = acc_mcv[k].val_or_hash;
		if (nh > 0 && sift_mstats_merge_hists(hs, nh, kept, keep, &col_hists[(size_t) c * (SIFT_MSTATS_HIST_BINS + 1)], &rest))
		{
			cols[c].flags |= SIFT_MCOL_HAS_HIST | (rest ? SIFT_MCOL_HIST_REST : 0);
			cols[c].n_hist = SIFT_MSTATS_HIST_BINS;
			cols[c].hist_off = (uint32) off;
			off += (uint64) (SIFT_MSTATS_HIST_BINS + 1) * sizeof(int64);
		}
		pfree(hs);
		pfree(hf_storage);
		pfree(pm_storage);
	}

	for (uint16 j = 0; j < nj; j++)
	{
		joints[j].est_ndv = (uint32) Min(sift_mstats_ndv_estimate(&joint_ndvs[j]), PG_UINT32_MAX);
		joints[j].ndv_off = (uint32) off;
		off += SIFT_MSTATS_NDV_REGS;
	}

	out = mstats_assemble(nc, ng, nj, total_rows, off, cols, joints,
						  nc > 0 ? col_ndvs[0].reg : NULL, sizeof(col_ndvs[0]),
						  col_mcvs, col_hists,
						  nj > 0 ? joint_ndvs[0].reg : NULL, sizeof(joint_ndvs[0]));

	pfree(ms);
	pfree(cols);
	pfree(col_ndvs);
	pfree(col_mcvs);
	pfree(col_hists);
	*len = off;
	return out;
}
