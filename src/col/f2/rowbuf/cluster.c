/*
 * col/rowbuf_cluster.c - the order of the rows of a part of the warm and cold tiers among rows that the sort columns leave tied (col/rowbuf.h, sift_rowbuf_cluster).
 *
 * The sort columns (or none) fix which rows are near each other; inside a run of rows that tie on them, any order is a valid part (the key range of a part is the least and the greatest
 * key of its rows, and no reader assumes the addresses ascend inside a run), so the run is put in the order that makes the chunks of a few low-cardinality columns shortest: the columns
 * with the fewest distinct values first, each run of a value traversing the next column up and then down. With no sort column and no low-cardinality column, a Hilbert curve over two
 * columns keeps rows that are near in both near. Whatever the order costs the row addresses (a part appended in order holds them as a sequence) is counted: the order is kept only
 * when the first granule is at least half a byte a row smaller in the chunks of those columns and its addresses together.
 */
#include "core/host.h"
#include "col/granule/granule.h"

#include "common/hashfn.h"
#include "lib/stringinfo.h"

#include "col/granule/int.h"
#include "col/f2/rowbuf/rowbuf.h"

#define SIFT_CLUSTER_MIN_ROWS		256
#define SIFT_CLUSTER_SAMPLE			1024
#define SIFT_CLUSTER_MORTON_SAMPLE	2048
#define SIFT_CLUSTER_MAX_NDV		256
#define SIFT_CLUSTER_MAX_COLS		3
#define SIFT_CLUSTER_MIN_RUN		4.0
#define SIFT_CLUSTER_MORTON_MIN_NDV	4
#define SIFT_CLUSTER_HASH_SLOTS		2048
#define SIFT_CLUSTER_RANKS			65536
#define SIFT_CLUSTER_MORTON3_MAX	((UINT32_C(1) << 21) - 1)
#define SIFT_CLUSTER_PRUNE_WEIGHT	16.0
#define SIFT_CLUSTER_MIN_SCORE		0.5
#define SIFT_CLUSTER_PROBES			2
#define SIFT_CLUSTER_REPROBE		128

typedef enum ClusterKind
{
	CLUSTER_SNAKE,
	CLUSTER_HILBERT,
	CLUSTER_MORTON
} ClusterKind;

typedef struct ClusterPlan
{
	const SiftRowBuf *rb;
	const SiftPartSpec *spec;
	ClusterKind kind;
	int			ncols;
	int			g0;
	int			cols[SIFT_CLUSTER_MAX_COLS];
	const uint32 *hilbert;		/* CLUSTER_HILBERT: the position of each row on the curve */
	const uint64 *morton;		/* CLUSTER_MORTON: 64-bit 2D/3D Morton code of each row */
} ClusterPlan;

static bool
same_cell(const SiftRowBuf *rb, int c, int r1, int r2)
{
	if (rb->isnull[c][r1] || rb->isnull[c][r2])
		return rb->isnull[c][r1] == rb->isnull[c][r2];
	return sift_rowbuf_cmp_val(rb, c, r1, r2) == 0;
}

static int
cell_cmp(const SiftRowBuf *rb, int c, int r1, int r2)
{
	if (rb->isnull[c][r1] || rb->isnull[c][r2])
		return rb->isnull[c][r1] == rb->isnull[c][r2] ? 0 : (rb->isnull[c][r1] ? 1 : -1);
	return sift_rowbuf_cmp_val(rb, c, r1, r2);
}

static bool
same_group(const SiftRowBuf *rb, const SiftPartSpec *spec, int r1, int r2)
{
	for (int k = 0; k < spec->nsort; k++)
		if (!same_cell(rb, spec->sort_cols[k], r1, r2))
			return false;
	return true;
}

static int
snake_cmp(const void *a, const void *b, void *arg)
{
	const ClusterPlan *p = arg;
	int			r1 = *(const int *) a,
				r2 = *(const int *) b;

	for (int k = 0; k < p->ncols; k++)
	{
		int			cmp = cell_cmp(p->rb, p->cols[k], r1, r2);

		if (cmp != 0)
			return cmp;
	}
	return p->rb->tid[r1] < p->rb->tid[r2] ? -1 : p->rb->tid[r1] > p->rb->tid[r2];
}

static int
hilbert_cmp(const void *a, const void *b, void *arg)
{
	const ClusterPlan *p = arg;
	int			r1 = *(const int *) a,
				r2 = *(const int *) b;

	if (p->hilbert[r1] != p->hilbert[r2])
		return p->hilbert[r1] < p->hilbert[r2] ? -1 : 1;
	return p->rb->tid[r1] < p->rb->tid[r2] ? -1 : p->rb->tid[r1] > p->rb->tid[r2];
}

static int
morton_cmp(const void *a, const void *b, void *arg)
{
	const ClusterPlan *p = arg;
	int			r1 = *(const int *) a,
				r2 = *(const int *) b;

	if (p->morton[r1] != p->morton[r2])
		return p->morton[r1] < p->morton[r2] ? -1 : 1;
	return p->rb->tid[r1] < p->rb->tid[r2] ? -1 : p->rb->tid[r1] > p->rb->tid[r2];
}

static void
reverse_rows(int *perm, int lo, int hi)
{
	for (hi--; lo < hi; lo++, hi--)
	{
		int			t = perm[lo];

		perm[lo] = perm[hi];
		perm[hi] = t;
	}
}

/* The runs of equal values of column c inside [lo, hi) in the opposite order, the rows of each run as they were */
static void
reverse_runs(const ClusterPlan *p, int *perm, int lo, int hi, int c)
{
	reverse_rows(perm, lo, hi);
	for (int a = lo; a < hi;)
	{
		int			b = a + 1;

		while (b < hi && same_cell(p->rb, c, perm[a], perm[b]))
			b++;
		reverse_rows(perm, a, b);
		a = b;
	}
}

/* [lo, hi), ordered by the columns from `level`, as a snake: the runs of the value of each column are visited up and down in turn */
static void
snake(const ClusterPlan *p, int *perm, int lo, int hi, int level, bool flip)
{
	int			j = 0;

	if (flip)
		reverse_runs(p, perm, lo, hi, p->cols[level]);
	if (level + 1 >= p->ncols)
		return;
	for (int a = lo; a < hi; j++)
	{
		int			b = a + 1;

		while (b < hi && same_cell(p->rb, p->cols[level], perm[a], perm[b]))
			b++;
		snake(p, perm, a, b, level + 1, j & 1);
		a = b;
	}
}

static int
morton_axis_cmp(const ClusterPlan *p, int axis, int r1, int r2)
{
	int			c = cell_cmp(p->rb, p->cols[axis], r1, r2);

	if (c != 0)
		return c;
	if (p->morton[r1] != p->morton[r2])
		return p->morton[r1] < p->morton[r2] ? -1 : 1;
	return p->rb->tid[r1] < p->rb->tid[r2] ? -1 : p->rb->tid[r1] > p->rb->tid[r2];
}

/* Iterative 3-way quickselect partitioning perm[lo..hi) around target along axis. */
static void
morton_nth(const ClusterPlan *p, int *perm, int lo, int hi, int target, int axis)
{
	while (hi - lo > 1)
	{
		int			mid = lo + (hi - lo) / 2,
					lt = lo,
					i = lo,
					gt = hi - 1,
					piv,
					t;

		if (morton_axis_cmp(p, axis, perm[mid], perm[lo]) < 0)
		{ t = perm[lo]; perm[lo] = perm[mid]; perm[mid] = t; }
		if (morton_axis_cmp(p, axis, perm[hi - 1], perm[lo]) < 0)
		{ t = perm[lo]; perm[lo] = perm[hi - 1]; perm[hi - 1] = t; }
		if (morton_axis_cmp(p, axis, perm[hi - 1], perm[mid]) < 0)
		{ t = perm[mid]; perm[mid] = perm[hi - 1]; perm[hi - 1] = t; }
		piv = perm[mid];
		while (i <= gt)
		{
			int			cmp = morton_axis_cmp(p, axis, perm[i], piv);

			if (cmp < 0)
			{ t = perm[lt]; perm[lt++] = perm[i]; perm[i++] = t; }
			else if (cmp > 0)
			{ t = perm[i]; perm[i] = perm[gt]; perm[gt--] = t; }
			else
				i++;
		}
		if (target < lt)
			hi = lt;
		else if (target > gt)
			lo = gt + 1;
		else
			return;
	}
}

/* Granule-aligned recursive cyclic split on [lo, hi) so no granule straddles a Morton Z-jump; leaves sort by 64-bit Morton key. */
static void
morton_order_run(const ClusterPlan *p, int *perm, int lo, int hi, int depth)
{
	int			g_lo = (lo / p->g0) + 1;
	int			g_hi = (hi - 1) / p->g0;

	if (g_lo > g_hi)
	{
		if (hi - lo >= 2)
			qsort_arg(perm + lo, hi - lo, sizeof(int), morton_cmp, (void *) p);
		return;
	}
	{
		int			mid = (g_lo + (g_hi - g_lo) / 2) * p->g0;

		morton_nth(p, perm, lo, hi, mid, depth % p->ncols);
		morton_order_run(p, perm, lo, mid, depth + 1);
		morton_order_run(p, perm, mid, hi, depth + 1);
	}
}

/* perm, the identity of rows [0, limit), put in the order of the plan: inside each run of rows that tie on the sort columns */
static void
order_rows(const ClusterPlan *p, int *perm, int limit)
{
	int			g = 0;

	for (int lo = 0; lo < limit; g++)
	{
		int			hi = lo + 1;

		while (hi < limit && same_group(p->rb, p->spec, lo, hi))
			hi++;
		if (hi - lo >= 2)
		{
			if (p->kind == CLUSTER_MORTON && p->g0 > 0)
				morton_order_run(p, perm, lo, hi, 0);
			else
			{
				qsort_arg(perm + lo, hi - lo, sizeof(int), p->kind == CLUSTER_HILBERT ? hilbert_cmp : snake_cmp, (void *) p);
				if (p->kind == CLUSTER_SNAKE)
					snake(p, perm, lo, hi, 0, g & 1);
			}
		}
		lo = hi;
	}
}

static uint64
cell_hash(const SiftRowBuf *rb, int c, int r)
{
	uint64		v;

	if (rb->isnull[c][r])
		return UINT64CONST(0x9E3779B97F4A7C15);
	if (rb->kinds[c] == SIFT_CELL_INT)
		return hash_bytes_uint32_extended((uint32) rb->i[c][r], (uint64) (rb->i[c][r] >> 32)) | 1;
	if (rb->kinds[c] == SIFT_CELL_F8)
	{
		memcpy(&v, &rb->f[c][r], 8);
		return hash_bytes_uint32_extended((uint32) v, v >> 32) | 1;
	}
	return ((uint64) hash_bytes((const unsigned char *) rb->s[c][r], (int) rb->slen[c][r]) << 1) | 1;
}

/* The distinct values of column c in a sample of the rows, or SIFT_CLUSTER_MAX_NDV + 1 as soon as there are more */
static int
sample_ndv(const SiftRowBuf *rb, int c)
{
	uint64		seen[SIFT_CLUSTER_HASH_SLOTS] = {0};
	int			sn = Min(rb->n, SIFT_CLUSTER_SAMPLE),
				ndv = 0;

	for (int i = 0; i < sn && ndv <= SIFT_CLUSTER_MAX_NDV; i++)
	{
		uint64		h = cell_hash(rb, c, (int) ((int64) i * rb->n / sn));
		uint32		slot = (uint32) (h >> 7) % SIFT_CLUSTER_HASH_SLOTS;

		while (seen[slot] != 0 && seen[slot] != h)
			slot = (slot + 1) % SIFT_CLUSTER_HASH_SLOTS;
		if (seen[slot] == 0)
		{
			seen[slot] = h;
			ndv++;
		}
	}
	return ndv;
}

static bool
clusterable(const SiftRowBuf *rb, const SiftPartSpec *spec, int c)
{
	if (sift_rowbuf_is_child(rb, c) || sift_rowbuf_is_group(rb, c) || (spec->hints != NULL && (spec->hints[c] & ~SIFT_CHINT_ASTEXT) == SIFT_CHINT_UUID))
		return false;
	for (int k = 0; k < spec->nsort; k++)
		if (spec->sort_cols[k] == c)
			return false;
	return true;
}

/* The columns of the plan: those with the fewest distinct values (between 2 and ndv_cap), the fewest first; how many */
static int
low_cardinality_cols(const SiftRowBuf *rb, const SiftPartSpec *spec, int ndv_cap, int *cols)
{
	int			ndv[SIFT_CLUSTER_MAX_COLS],
				k = 0;

	for (int c = 0; c < rb->ncols; c++)
	{
		int			d,
					j;

		if (!clusterable(rb, spec, c))
			continue;
		d = sample_ndv(rb, c);
		if (d < 2 || d > ndv_cap || (k == SIFT_CLUSTER_MAX_COLS && d >= ndv[k - 1]))
			continue;
		for (j = k < SIFT_CLUSTER_MAX_COLS ? k++ : k - 1; j > 0 && ndv[j - 1] > d; j--)
		{
			ndv[j] = ndv[j - 1];
			cols[j] = cols[j - 1];
		}
		ndv[j] = d;
		cols[j] = c;
	}
	return k;
}

static int64
cell_rank_key(const SiftRowBuf *rb, int c, int r)
{
	return rb->kinds[c] == SIFT_CELL_INT ? rb->i[c][r] : sift_col_f8_key(rb->f[c][r]);
}

static int
key_cmp(const void *a, const void *b)
{
	int64		x = *(const int64 *) a,
				y = *(const int64 *) b;

	return x < y ? -1 : x > y;
}

static int
sample_column(const SiftRowBuf *rb, int c, int sn, int64 *sample)
{
	int			ns = 0;

	for (int i = 0; i < sn; i++)
	{
		int			r = (int) ((int64) i * rb->n / sn);

		if (!rb->isnull[c][r])
			sample[ns++] = cell_rank_key(rb, c, r);
	}
	if (ns > 1)
		qsort(sample, ns, sizeof(int64), key_cmp);
	return ns;
}

/* Quantile rank in [0, max_rank] with unsigned sub-bucket interpolation; equal values map identically, NULLs last. */
static uint32
sample_rank_scaled(const SiftRowBuf *rb, int c, int r, const int64 *sample, int ns, uint32 max_rank)
{
	int			lo = 0,
				hi = ns;
	int64		v;
	uint64		base;

	if (rb->isnull[c][r] || ns <= 0)
		return max_rank;
	v = cell_rank_key(rb, c, r);
	while (lo < hi)
	{
		int			mid = lo + (hi - lo) / 2;

		if (sample[mid] < v)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo >= ns)
		return max_rank;
	if (sample[lo] == v)
	{
		int			eq_lo = lo,
					eq_hi = ns;

		while (eq_lo < eq_hi)
		{
			int			mid = eq_lo + (eq_hi - eq_lo) / 2;

			if (sample[mid] <= v)
				eq_lo = mid + 1;
			else
				eq_hi = mid;
		}
		return (uint32) (((uint64) (lo + eq_hi - 1) * max_rank) / (uint64) (2 * ns));
	}
	if (lo == 0)
		return 0;
	base = ((uint64) lo * max_rank) / (uint64) ns;
	{
		uint64		span = (uint64) sample[lo] - (uint64) sample[lo - 1];
		uint64		off = (uint64) v - (uint64) sample[lo - 1];
		uint64		prev = ((uint64) (lo - 1) * max_rank) / (uint64) ns;

		if (span > 0 && base > prev)
			return (uint32) Min(prev + (uint64) (((double) off / (double) span) * (double) (base - prev)), (uint64) max_rank);
	}
	return (uint32) Min(base, (uint64) max_rank);
}

/* The position on a Hilbert curve of 65536 x 65536 cells */
static uint32
hilbert_pos(uint32 x, uint32 y)
{
	uint64		d = 0;

	for (uint32 s = SIFT_CLUSTER_RANKS / 2; s > 0; s >>= 1)
	{
		uint32		rx = (x & s) != 0,
					ry = (y & s) != 0;

		d += (uint64) s * s * ((3 * rx) ^ ry);
		if (ry == 0)
		{
			if (rx == 1)
			{
				x = SIFT_CLUSTER_RANKS - 1 - x;
				y = SIFT_CLUSTER_RANKS - 1 - y;
			}
			rx = x;
			x = y;
			y = rx;
		}
	}
	return (uint32) d;
}

/* Two columns of many distinct values (the time column first) to lay the rows out by, or false: how many were found */
static bool
curve_cols(const SiftRowBuf *rb, const SiftPartSpec *spec, int *cols)
{
	int			k = 0;

	for (int pass = 0; pass < 2 && k < 2; pass++)
		for (int c = 0; c < rb->ncols && k < 2; c++)
		{
			bool		first = spec->time_col > 0 && c == spec->time_col - 1;

			if ((rb->kinds[c] != SIFT_CELL_INT && rb->kinds[c] != SIFT_CELL_F8) || !clusterable(rb, spec, c) || first != (pass == 0))
				continue;
			if (sample_ndv(rb, c) > SIFT_CLUSTER_MAX_NDV)
				cols[k++] = c;
		}
	return k == 2;
}

static uint32 *
curve_positions(const SiftRowBuf *rb, const int *cols)
{
	int			sn = Min(rb->n, SIFT_CLUSTER_SAMPLE);
	uint32	   *pos = palloc(Max(rb->n, 1) * sizeof(uint32));	/* check-memory: allow a key of the position of each row of a buffer the caller already holds */
	uint32	   *xy = palloc(Max(rb->n, 1) * sizeof(uint32));	/* check-memory: allow the same rows */
	int64	   *sample = palloc(sn * sizeof(int64));

	for (int k = 0; k < 2; k++)
	{
		int			ns = sample_column(rb, cols[k], sn, sample);

		for (int r = 0; r < rb->n; r++)
		{
			uint32		rank = sample_rank_scaled(rb, cols[k], r, sample, ns, SIFT_CLUSTER_RANKS - 1);

			if (k == 0)
				xy[r] = rank;
			else
				pos[r] = hilbert_pos(xy[r], rank);
		}
	}
	pfree(xy);
	pfree(sample);
	return pos;
}

/* Spread 32 bits into even positions of a 64-bit integer for 2D Morton interleaving. */
static uint64
morton_split2(uint32 v)
{
	uint64		x = v;

	x = (x | (x << 16)) & UINT64CONST(0x0000FFFF0000FFFF);
	x = (x | (x << 8)) & UINT64CONST(0x00FF00FF00FF00FF);
	x = (x | (x << 4)) & UINT64CONST(0x0F0F0F0F0F0F0F0F);
	x = (x | (x << 2)) & UINT64CONST(0x3333333333333333);
	x = (x | (x << 1)) & UINT64CONST(0x5555555555555555);
	return x;
}

static uint64
morton_2d(uint32 x, uint32 y)
{
	return (morton_split2(x) << 1) | morton_split2(y);
}

/* Spread 21 bits into every 3rd position of a 64-bit integer for 3D Morton interleaving (63 bits). */
static uint64
morton_split3(uint32 v)
{
	uint64		x = v & SIFT_CLUSTER_MORTON3_MAX;

	x = (x | (x << 32)) & UINT64CONST(0x001F00000000FFFF);
	x = (x | (x << 16)) & UINT64CONST(0x001F0000FF0000FF);
	x = (x | (x << 8)) & UINT64CONST(0x100F00F00F00F00F);
	x = (x | (x << 4)) & UINT64CONST(0x10C30C30C30C30C3);
	x = (x | (x << 2)) & UINT64CONST(0x1249249249249249);
	return x;
}

static uint64
morton_3d(uint32 x, uint32 y, uint32 z)
{
	return (morton_split3(x) << 2) | (morton_split3(y) << 1) | morton_split3(z);
}

/* Select 2 or 3 ordered numeric/temporal columns (time_col first, then highest NDV >= 4) for 2D/3D Morton clustering. */
static int
morton_cols(const SiftRowBuf *rb, const SiftPartSpec *spec, const SiftCellKind *orig_kinds, int *cols)
{
	int			ndv[SIFT_CLUSTER_MAX_COLS];
	bool		is_time[SIFT_CLUSTER_MAX_COLS];
	int			k = 0;

	for (int c = 0; c < rb->ncols; c++)
	{
		SiftCellKind ok = orig_kinds != NULL ? orig_kinds[c] : rb->kinds[c];
		bool		tm = spec->time_col > 0 && c == spec->time_col - 1;
		int			d,
					j;

		if ((ok != SIFT_CELL_INT && ok != SIFT_CELL_F8) ||
			(rb->kinds[c] != SIFT_CELL_INT && rb->kinds[c] != SIFT_CELL_F8) ||
			!clusterable(rb, spec, c))
			continue;
		d = sample_ndv(rb, c);
		if (d < SIFT_CLUSTER_MORTON_MIN_NDV)
			continue;
		if (k == SIFT_CLUSTER_MAX_COLS &&
			!tm && (is_time[k - 1] || d <= ndv[k - 1]))
			continue;
		for (j = k < SIFT_CLUSTER_MAX_COLS ? k++ : k - 1; j > 0; j--)
		{
			bool		better = tm ? !is_time[j - 1] : (!is_time[j - 1] && d > ndv[j - 1]);

			if (!better)
				break;
			ndv[j] = ndv[j - 1];
			is_time[j] = is_time[j - 1];
			cols[j] = cols[j - 1];
		}
		ndv[j] = d;
		is_time[j] = tm;
		cols[j] = c;
	}
	return k;
}

static uint64 *
morton_positions(const SiftRowBuf *rb, const int *cols, int ncols, uint32 max_rank, uint32 **ranks_out)
{
	int			sn = Min(rb->n, SIFT_CLUSTER_MORTON_SAMPLE);
	uint64	   *pos = palloc(Max(rb->n, 1) * sizeof(uint64));	/* check-memory: allow 64-bit Morton key per row of buffer */
	uint32	   *ranks = palloc(Max(rb->n, 1) * (Size) ncols * sizeof(uint32));	/* check-memory: allow per-axis rank of buffer */
	int64	   *sample = palloc(Max(sn, 1) * sizeof(int64));

	for (int k = 0; k < ncols; k++)
	{
		int			ns = sample_column(rb, cols[k], sn, sample);
		uint32	   *dst = ranks + (Size) k * rb->n;

		for (int r = 0; r < rb->n; r++)
			dst[r] = sample_rank_scaled(rb, cols[k], r, sample, ns, max_rank);
	}
	if (ncols == 2)
		for (int r = 0; r < rb->n; r++)
			pos[r] = morton_2d(ranks[r], ranks[rb->n + r]);
	else
		for (int r = 0; r < rb->n; r++)
			pos[r] = morton_3d(ranks[r], ranks[rb->n + r], ranks[(Size) 2 * rb->n + r]);
	pfree(sample);
	*ranks_out = ranks;
	return pos;
}

/* Average normalized per-granule rank span across all Morton axes in [0.0, 1.0]; lower = tighter zone-map pruning. */
static double
measure_pruning(const SiftRowBuf *rb, const int *cols, int ncols, const uint32 *ranks, uint32 max_rank,
				const int *perm, int g0)
{
	int			n = rb->n;
	int			ng = (n + g0 - 1) / g0;
	double		sum = 0.0;

	if (ng <= 1 || ncols <= 0 || max_rank == 0)
		return 1.0;
	for (int g = 0; g < ng; g++)
	{
		int			lo = g * g0;
		int			hi = Min(lo + g0, n);

		for (int k = 0; k < ncols; k++)
		{
			int			c = cols[k];
			const uint32 *rk = ranks + (Size) k * n;
			uint32		rmin = max_rank,
						rmax = 0;
			bool		any = false;

			for (int i = lo; i < hi; i++)
			{
				int			r = perm == NULL ? i : perm[i];

				if (rb->isnull[c][r])
					continue;
				if (!any)
				{
					rmin = rmax = rk[r];
					any = true;
				}
				else
				{
					if (rk[r] < rmin)
						rmin = rk[r];
					if (rk[r] > rmax)
						rmax = rk[r];
				}
			}
			if (any)
				sum += (double) (rmax - rmin) / (double) max_rank;
		}
	}
	return sum / (double) (ng * ncols);
}

/* The bytes of the chunks of cols[0..ncols) and of the row addresses for rows [off, off + n), in perm order (NULL: identity) */
static uint64
measure_cols(const SiftRowBuf *rb, const SiftPartSpec *spec, const int *cols, int ncols, const int *perm, int off, int n)
{
	SiftChunkOpts opt = {.tier = SIFT_TIER_WARM_L1,.alg = spec->compress_alg,.dict = NULL};
	StringInfoData s;
	SiftChunkRef ref = {0};
	uint64	   *tid = palloc(n * sizeof(uint64));
	int64	   *iv = palloc(n * sizeof(int64));
	double	   *fv = palloc(n * sizeof(double));
	const char **sv = palloc(n * sizeof(char *));
	uint32	   *slen = palloc(n * sizeof(uint32));
	bool	   *isnull = palloc(n);
	uint64		bytes;

	initStringInfo(&s);
	for (int i = 0; i < n; i++)
		tid[i] = rb->tid[perm == NULL ? off + i : perm[off + i]];
	sift_chunk_put_tids(&s, tid, n, &ref, &opt);
	for (int k = 0; k < ncols; k++)
	{
		int			c = cols[k];
		SiftColIn	col = {.kind = rb->kinds[c],.i = iv,.f = fv,.s = sv,.slen = slen,.isnull = isnull,.hint = spec->hints ? spec->hints[c] & ~SIFT_CHINT_ASTEXT : SIFT_CHINT_AUTO,
		.astext = spec->hints && (spec->hints[c] & SIFT_CHINT_ASTEXT),.key_leaf = spec->key_leaf && spec->key_leaf[c],.scale = spec->scales ? spec->scales[c] : 0};

		for (int i = 0; i < n; i++)
		{
			int			r = perm == NULL ? off + i : perm[off + i];

			isnull[i] = rb->isnull[c][r];
			if (rb->kinds[c] == SIFT_CELL_INT)
				iv[i] = rb->i[c][r];
			else if (rb->kinds[c] == SIFT_CELL_F8)
				fv[i] = rb->f[c][r];
			else
			{
				sv[i] = rb->s[c][r];
				slen[i] = rb->slen[c][r];
			}
		}
		ref = (SiftChunkRef) {0};
		sift_chunk_put(&s, &col, n, &ref, &opt);
	}
	bytes = s.len;
	pfree(s.data);
	pfree(tid);
	pfree(iv);
	pfree(fv);
	pfree(sv);
	pfree(slen);
	pfree(isnull);
	return bytes;
}

static uint64
measure(const ClusterPlan *p, const int *perm, int n)
{
	return measure_cols(p->rb, p->spec, p->cols, p->ncols, perm, 0, n);
}

static void
group_stats(const SiftRowBuf *rb, const SiftPartSpec *spec, int *groups_out, int *max_run_out, int *best_lo_out, int *best_hi_out)
{
	int			groups = 1, run_lo = 0, best_lo = 0, best_hi = 1;

	for (int r = 1; r < rb->n; r++)
		if (!same_group(rb, spec, r - 1, r))
		{
			if (r - run_lo > best_hi - best_lo)
				best_lo = run_lo, best_hi = r;
			run_lo = r;
			groups++;
		}
	if (rb->n - run_lo > best_hi - best_lo)
		best_lo = run_lo, best_hi = rb->n;
	*groups_out = groups;
	*max_run_out = best_hi - best_lo;
	*best_lo_out = best_lo;
	*best_hi_out = best_hi;
}

static bool
perm_apply(SiftRowBuf *rb, const int *perm, int g0, bool *cross_granule_out)
{
	bool		any_moved = false,
				cross = false;

	for (int r = 0; r < rb->n; r++)
	{
		if (perm[r] != r)
			any_moved = true;
		if (perm[r] / g0 != r / g0)
			cross = true;
	}
	if (any_moved)
		sift_rowbuf_permute(rb, perm);
	if (cross_granule_out != NULL)
		*cross_granule_out = cross;
	return any_moved;
}

/*
 * Multi-granule compaction clustering: compare identity, 2D/3D 64-bit Morton, and low-cardinality snake using a combined pruning + chunk-byte + row-address score.
 * Returns 1 if rows moved, 0 if evaluated and identity kept, -1 if < 2 eligible numeric Morton axes.
 */
static int
try_morton_cluster(SiftRowBuf *rb, const SiftPartSpec *spec, const SiftCellKind *orig_kinds,
				   int g0, double e_avg, int best_lo, int best_hi, bool *cross_granule_out)
{
	ClusterPlan mp = {.rb = rb,.spec = spec,.kind = CLUSTER_MORTON,.g0 = g0};
	ClusterPlan sp = {.rb = rb,.spec = spec,.kind = CLUSTER_SNAKE};
	int			eval_cols[2 * SIFT_CLUSTER_MAX_COLS], neval = 0;
	int			sample_n = Min(best_hi - best_lo, g0);
	uint32		max_rank, *ranks = NULL;
	int		   *mperm, *sperm = NULL;
	double		span_orig, span_morton, m_score, best_score;
	uint64		bytes_orig, bytes_morton;
	const int  *win = NULL;
	bool		moved = false;

	mp.ncols = morton_cols(rb, spec, orig_kinds, mp.cols);
	if (mp.ncols < 2)
		return -1;
	sp.ncols = low_cardinality_cols(rb, spec, spec->nsort > 0 ? (int) Min((double) SIFT_CLUSTER_MAX_NDV, e_avg / 2.0) : SIFT_CLUSTER_MAX_NDV, sp.cols);
	for (int k = 0; k < mp.ncols; k++)
		eval_cols[neval++] = mp.cols[k];
	for (int k = 0; k < sp.ncols; k++)
	{
		bool		dup = false;

		for (int j = 0; j < neval; j++)
			dup |= eval_cols[j] == sp.cols[k];
		if (!dup)
			eval_cols[neval++] = sp.cols[k];
	}
	max_rank = mp.ncols == 3 ? SIFT_CLUSTER_MORTON3_MAX : UINT32_MAX;
	mp.morton = morton_positions(rb, mp.cols, mp.ncols, max_rank, &ranks);
	for (int k = 0; k < mp.ncols; k++)
		if (measure_pruning(rb, &mp.cols[k], 1, ranks + (Size) k * rb->n, max_rank, NULL, g0) <= 0.15)
		{
			pfree(ranks);
			pfree((void *) mp.morton);
			return 0;
		}
	mperm = palloc(rb->n * sizeof(int));	/* check-memory: allow a permutation of the rows of a buffer the caller already holds */
	for (int r = 0; r < rb->n; r++)
		mperm[r] = r;
	order_rows(&mp, mperm, rb->n);
	span_orig = measure_pruning(rb, mp.cols, mp.ncols, ranks, max_rank, NULL, g0);
	span_morton = measure_pruning(rb, mp.cols, mp.ncols, ranks, max_rank, mperm, g0);
	bytes_orig = measure_cols(rb, spec, eval_cols, neval, NULL, best_lo, sample_n);
	bytes_morton = measure_cols(rb, spec, eval_cols, neval, mperm, best_lo, sample_n);
	m_score = (span_orig - span_morton) * SIFT_CLUSTER_PRUNE_WEIGHT +
		(double) ((int64) bytes_orig - (int64) bytes_morton) / (double) Max(sample_n, 1);
	best_score = m_score;
	if (best_score >= SIFT_CLUSTER_MIN_SCORE)
		win = mperm;
	if (sp.ncols > 0)
	{
		double		span_snake, s_score;
		uint64		bytes_snake;

		sperm = palloc(rb->n * sizeof(int));	/* check-memory: allow a candidate permutation of the buffer */
		for (int r = 0; r < rb->n; r++)
			sperm[r] = r;
		order_rows(&sp, sperm, rb->n);
		span_snake = measure_pruning(rb, mp.cols, mp.ncols, ranks, max_rank, sperm, g0);
		bytes_snake = measure_cols(rb, spec, eval_cols, neval, sperm, best_lo, sample_n);
		s_score = (span_orig - span_snake) * SIFT_CLUSTER_PRUNE_WEIGHT +
			(double) ((int64) bytes_orig - (int64) bytes_snake) / (double) Max(sample_n, 1);
		if (s_score >= SIFT_CLUSTER_MIN_SCORE && s_score > best_score)
			best_score = s_score, win = sperm;
	}
	if (win != NULL)
		moved = perm_apply(rb, win, g0, cross_granule_out);
	if (sperm != NULL)
		pfree(sperm);
	pfree(mperm);
	pfree(ranks);
	pfree((void *) mp.morton);
	return moved ? 1 : 0;
}

static bool
gate_trial(const SiftClusterGate *gate)
{
	return gate == NULL || gate->probes < SIFT_CLUSTER_PROBES || gate->since >= SIFT_CLUSTER_REPROBE;
}

static bool
gate_note(SiftClusterGate *gate, bool trial, bool moved)
{
	if (gate != NULL && trial)
		*gate = (SiftClusterGate) {.probes = gate->probes + 1,.moved = moved};
	return moved;
}

static bool
cluster_internal(SiftRowBuf *rb, const SiftPartSpec *spec, SiftCompressTier tier, SiftClusterGate *gate,
				 const SiftCellKind *orig_kinds, bool allow_morton, bool *cross_granule_out)
{
	ClusterPlan p = {.rb = rb,.spec = spec,.kind = CLUSTER_SNAKE};
	bool		trial = gate_trial(gate);
	double		e_avg;
	int			g0 = Min(rb->n, sift_f2_granule_rows());
	int			groups,
				max_run,
				best_lo,
				best_hi;
	int		   *perm;
	bool		moved = true;

	if (cross_granule_out != NULL)
		*cross_granule_out = false;
	if (!trial)
	{
		gate->since++;
		if (!gate->moved)
			return false;
	}
	if (!SIFT_TIER_IS_COLD(tier) || rb->n < SIFT_CLUSTER_MIN_ROWS || spec->ncols <= spec->nsort)
		return gate_note(gate, trial, false);
	group_stats(rb, spec, &groups, &max_run, &best_lo, &best_hi);
	e_avg = (double) rb->n / groups;
	if (allow_morton && gate == NULL && rb->n > g0 && max_run > g0)
	{
		int			mr = try_morton_cluster(rb, spec, orig_kinds, g0, e_avg, best_lo, best_hi, cross_granule_out);

		if (mr >= 0)
			return mr > 0;
	}
	if (e_avg < SIFT_CLUSTER_MIN_RUN)
		return gate_note(gate, trial, false);
	p.ncols = low_cardinality_cols(rb, spec, spec->nsort > 0 ? (int) Min((double) SIFT_CLUSTER_MAX_NDV, e_avg / 2.0) : SIFT_CLUSTER_MAX_NDV, p.cols);
	if (p.ncols == 0 && spec->nsort == 0 && curve_cols(rb, spec, p.cols))
	{
		p.kind = CLUSTER_HILBERT;
		p.ncols = 2;
		p.hilbert = curve_positions(rb, p.cols);
	}
	if (p.ncols == 0)
		return gate_note(gate, trial, false);
	perm = palloc(rb->n * sizeof(int));	/* check-memory: allow a permutation of the rows of a buffer the caller already holds */
	for (int r = 0; r < rb->n; r++)
		perm[r] = r;
	if (trial)
	{
		order_rows(&p, perm, g0);
		moved = (int64) measure(&p, NULL, g0) - (int64) measure(&p, perm, g0) >= g0 / 2;
	}
	if (moved && (!trial || g0 < rb->n))
	{
		for (int r = 0; r < rb->n; r++)
			perm[r] = r;
		order_rows(&p, perm, rb->n);
	}
	if (moved)
		moved = perm_apply(rb, perm, g0, cross_granule_out);
	pfree(perm);
	if (p.hilbert != NULL)
		pfree((void *) p.hilbert);
	return gate_note(gate, trial, moved);
}

bool
sift_rowbuf_cluster(SiftRowBuf *rb, const SiftPartSpec *spec, SiftCompressTier tier)
{
	return cluster_internal(rb, spec, tier, NULL, NULL, false, NULL);
}

bool
sift_rowbuf_cluster_gated(SiftRowBuf *rb, const SiftPartSpec *spec, SiftCompressTier tier, SiftClusterGate *gate)
{
	return cluster_internal(rb, spec, tier, gate, NULL, false, NULL);
}

bool
sift_rowbuf_cluster_compact(SiftRowBuf *rb, const SiftPartSpec *spec, SiftCompressTier tier,
							const SiftCellKind *orig_kinds, bool *cross_granule_out)
{
	return cluster_internal(rb, spec, tier, NULL, orig_kinds, true, cross_granule_out);
}

void
sift_granule_key_range(const SiftPartSpec *spec, const SiftGranuleView *v, SiftGranuleKeyRange *out)
{
	const int	nint = sift_spec_int_keys(spec);
	const uint32 n = v->hdr->nrows;
	/* check-memory: allow the addresses of the rows of one granule */
	uint64	   *tids = palloc(Max(n, 1) * sizeof(uint64));
	int64	   *ints[SIFT_KEY_ORDER_MAX];
	bool	   *nulls[SIFT_KEY_ORDER_MAX];
	SiftCell   *cells = palloc0(Max(spec->ncols, 1) * sizeof(SiftCell));
	uint8		key[SIFT_BOUND_BYTES],
				prefix[SIFT_BOUND_BYTES];

	memset(out->lo, 0xFF, SIFT_BOUND_BYTES);
	memset(out->plo, 0xFF, SIFT_BOUND_BYTES);
	memset(out->hi, 0, SIFT_BOUND_BYTES);
	memset(out->phi, 0, SIFT_BOUND_BYTES);
	sift_granule_tids(v, tids);
	for (int k = 0; k < nint; k++)
	{
		/* check-memory: allow one integer sort column of one granule */
		ints[k] = palloc(Max(n, 1) * sizeof(int64));
		nulls[k] = palloc(Max(n, 1));
		sift_granule_ints(v, spec->sort_cols[k], ints[k], nulls[k]);
	}
	for (uint32 r = 0; r < n; r++)
	{
		for (int k = 0; k < nint; k++)
			cells[spec->sort_cols[k]] = (SiftCell) {.isnull = nulls[k][r],.i = ints[k][r]};
		sift_row_key(spec, cells, tids[r], key);
		sift_row_key_prefix(spec, cells, prefix);
		if (memcmp(key, out->lo, SIFT_BOUND_BYTES) < 0)
			memcpy(out->lo, key, SIFT_BOUND_BYTES);
		if (memcmp(key, out->hi, SIFT_BOUND_BYTES) > 0)
			memcpy(out->hi, key, SIFT_BOUND_BYTES);
		if (memcmp(prefix, out->plo, SIFT_BOUND_BYTES) < 0)
			memcpy(out->plo, prefix, SIFT_BOUND_BYTES);
		if (memcmp(prefix, out->phi, SIFT_BOUND_BYTES) > 0)
			memcpy(out->phi, prefix, SIFT_BOUND_BYTES);
	}
	for (int k = 0; k < nint; k++)
	{
		pfree(ints[k]);
		pfree(nulls[k]);
	}
	pfree(cells);
	pfree(tids);
}
