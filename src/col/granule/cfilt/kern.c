/*
 * col/granule/cfilt/kern.c - predicates run on the stored form of integer columns (col/granule/cfilt/kern.h).
 */
#include "core/host.h"

#include "core/par/arena.h"
#include "core/cpu.h"
#include "core/fmv.h"
#include "core/cmp.h"
#include "core/popcount.h"

#include "col/granule/cfilt/kern.h"
#include "col/granule/cfilt/simd.h"

#define BLOCK			64

#ifdef SIFT_TESTING
static uint64 cfilt_local_stats[SIFT_CFSTAT_COUNT];
static SiftCfiltStatHook cfilt_stat_hook;

void sift_cfilt_stat_set_hook(SiftCfiltStatHook hook) { __atomic_store_n(&cfilt_stat_hook, hook, __ATOMIC_RELEASE); }

void
sift_cfilt_stat_add(SiftCfiltStatId id, uint64 delta)
{
	SiftCfiltStatHook hook = (delta != 0 && (uint32) id < SIFT_CFSTAT_COUNT) ? __atomic_load_n(&cfilt_stat_hook, __ATOMIC_ACQUIRE) : NULL;

	if (hook != NULL)
		hook(id, delta);
	else if (delta != 0 && (uint32) id < SIFT_CFSTAT_COUNT)
		__atomic_fetch_add(&cfilt_local_stats[id], delta, __ATOMIC_RELAXED);
}

void
sift_cfilt_stat_read_local(uint64 out[SIFT_CFSTAT_COUNT], bool reset)
{
	for (int i = 0; i < SIFT_CFSTAT_COUNT; i++)
		out[i] = reset ? __atomic_exchange_n(&cfilt_local_stats[i], 0, __ATOMIC_RELAXED) : __atomic_load_n(&cfilt_local_stats[i], __ATOMIC_RELAXED);
}
#endif

static inline uint64
le64(const uint8 *p)
{
	uint64		v;

	memcpy(&v, p, 8);
#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__
	v = __builtin_bswap64(v);
#endif
	return v;
}

static inline uint64
width_mask(uint32 bits)
{
	return bits >= 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << bits) - 1;
}

/* ---- the test of a value ---- */

bool
sift_cf_test_value(const SiftCfTest *t, int64 v)
{
	bool		in;

	switch (t->kind)
	{
		case SIFT_CFT_NONE:
			return false;
		case SIFT_CFT_ALL:
			return true;
		case SIFT_CFT_MEMBER:
			return v >= 0 && (uint64) v < t->nmember && ((t->member[v >> 6] >> (v & 63)) & 1);
		case SIFT_CFT_RANGE:
		case SIFT_CFT_NRANGE:
			in = t->lo <= t->hi && (uint64) v - (uint64) t->lo <= (uint64) t->hi - (uint64) t->lo;
			return (t->kind == SIFT_CFT_RANGE) == in;
		default:
			return (t->kind == SIFT_CFT_SET) == sift_set_meets_i64(t->set, t->nset, v, v);
	}
}

static uint32
words_of(uint32 n)
{
	return (n + 63) / 64;
}

static SiftCfResult
finish_live(uint64 *out, const uint64 *live, uint32 n)
{
	uint32		nw = words_of(n),
				cnt = 0,
				lcnt = 0;

	if (n == 0)
		return SIFT_CF_FALSE;
	if (n & 63)
		out[nw - 1] &= (UINT64CONST(1) << (n & 63)) - 1;
	for (uint32 w = 0; w < nw; w++)
	{
		if (live != NULL)
		{
			uint64		lw = (w + 1 == nw && (n & 63)) ? (live[w] & ((UINT64CONST(1) << (n & 63)) - 1)) : live[w];

			out[w] &= lw;
			lcnt += sift_pc64(lw);
		}
		cnt += sift_pc64(out[w]);
	}
	return cnt == 0 ? SIFT_CF_FALSE : cnt == (live != NULL ? lcnt : n) ? SIFT_CF_TRUE : SIFT_CF_BITS;
}

static SiftCfResult finish(uint64 *out, uint32 n) { return finish_live(out, NULL, n); }

static void
invert(uint64 *out, uint32 n)
{
	for (uint32 w = 0; w < words_of(n); w++)
		out[w] = ~out[w];
}

/* What the least and the greatest value of the chunk say of the test, or BITS where they do not decide it */
static SiftCfResult
bounds_verdict(const SiftCfTest *t, const SiftCfBounds *b)
{
	bool		may_in,
				all_in;

	if (t->kind == SIFT_CFT_NONE)
		return SIFT_CF_FALSE;
	if (t->kind == SIFT_CFT_ALL)
		return SIFT_CF_TRUE;
	if (!b->known || t->kind == SIFT_CFT_MEMBER)
		return SIFT_CF_BITS;
	if (t->kind == SIFT_CFT_RANGE || t->kind == SIFT_CFT_NRANGE)
	{
		may_in = t->lo <= t->hi && t->hi >= b->vmin && t->lo <= b->vmax;
		all_in = t->lo <= t->hi && t->lo <= b->vmin && t->hi >= b->vmax;
	}
	else
	{
		uint32 lo = 0,
			   hi = t->nset;

		SIFT_BISECT(uint32, m, lo, hi, t->set[m] < b->vmin);
		may_in = lo < t->nset && t->set[lo] <= b->vmax;
		all_in = b->vmin == b->vmax && may_in;
	}
	if (t->kind == SIFT_CFT_RANGE || t->kind == SIFT_CFT_SET)
		return !may_in ? SIFT_CF_FALSE : all_in ? SIFT_CF_TRUE : SIFT_CF_BITS;
	return !may_in ? SIFT_CF_TRUE : all_in ? SIFT_CF_FALSE : SIFT_CF_BITS;
}

static bool
is_range(const SiftCfTest *t)
{
	return t->kind == SIFT_CFT_RANGE || t->kind == SIFT_CFT_NRANGE;
}

/* ---- offsets at the widths of an array: vector compares ---- */

#define DEFINE_WIDTH_RANGE(W, T) \
	SIFT_FMV_DEFINE_VOID(static, cf_range_w##W, (const uint8 *SIFT_RESTRICT p, uint32 n, T a, T span, uint64 *SIFT_RESTRICT out), (p, n, a, span, out), \
	{ \
		uint32 nw = (n + 63) / 64; \
		for (uint32 w = 0; w < nw; w++) \
		{ \
			T v[BLOCK]; \
			uint32 cnt = n - w * BLOCK < BLOCK ? n - w * BLOCK : BLOCK; \
			uint64 m = 0; \
			memset(v, 0, sizeof(v)); \
			memcpy(v, p + (size_t) w * BLOCK * sizeof(T), cnt * sizeof(T)); \
			for (uint32 j = 0; j < BLOCK; j++) \
				m |= (uint64) ((T) (v[j] - a) <= span) << j; \
			out[w] = m; \
		} \
	})

DEFINE_WIDTH_RANGE(8, uint8)
DEFINE_WIDTH_RANGE(16, uint16)
DEFINE_WIDTH_RANGE(32, uint32)
DEFINE_WIDTH_RANGE(64, uint64)

/* The offsets of one block of cnt values, 64 bits each at most: p is the start of the block, avail the bytes of the chunk from there */
static void
unpack_block(const uint8 *p, size_t avail, uint32 bits, uint32 cnt, uint64 *out)
{
	uint8		tmp[BLOCK * 8 + 32];
	size_t		need = ((size_t) cnt * bits + 7) / 8;
	uint64		mask = width_mask(bits);

	if (avail < need + 16)
	{
		memset(tmp, 0, sizeof(tmp));
		memcpy(tmp, p, need);
		p = tmp;
	}
	if (bits <= 57)
		for (uint32 i = 0; i < cnt; i++)
		{
			size_t		bitpos = (size_t) i * bits;

			out[i] = (le64(p + (bitpos >> 3)) >> (bitpos & 7)) & mask;
		}
	else
		for (uint32 i = 0; i < cnt; i++)
		{
			size_t		bitpos = (size_t) i * bits;
			unsigned __int128 w;

			memcpy(&w, p + (bitpos >> 3), 16);
			out[i] = (uint64) (w >> (bitpos & 7)) & mask;
		}
}

/* The offsets that lie in [a, a + span], as bits: bits 0 is a column of one value, which the caller has answered */
static void
offsets_in_range(const uint8 *packed, uint32 bits, uint32 n, uint64 a, uint64 span, uint64 *out)
{
	uint32		done = 0;

	switch (bits)
	{
		case 8:
			if (sift_cf_simd_w8(packed, n, (uint8) a, (uint8) span, out))
				return;
			cf_range_w8(packed, n, (uint8) a, (uint8) span, out);
			return;
		case 16:
			cf_range_w16(packed, n, (uint16) a, (uint16) span, out);
			return;
		case 32:
			cf_range_w32(packed, n, (uint32) a, (uint32) span, out);
			return;
		case 64:
			cf_range_w64(packed, n, a, span, out);
			return;
		default:
			break;
	}
	done = sift_cf_simd_range_hpack(packed, bits, n, (uint32) a, (uint32) span, out);
	{
		size_t		total = ((size_t) n * bits + 7) / 8;

		for (uint32 w = done / 64; w < words_of(n); w++)
		{
			uint64		u[BLOCK],
						m = 0;
			uint32		cnt = Min(BLOCK, n - w * BLOCK);
			size_t		off = (size_t) w * bits * 8;

			unpack_block(packed + off, total - off, bits, cnt, u);
			for (uint32 j = 0; j < cnt; j++)
				m |= (uint64) (u[j] - a <= span) << j;
			out[w] = m;
		}
	}
}

/* ---- frame of reference ---- */

/* The range test in the space of the offsets from base: BITS with the window [*a, *a + *span] of offsets that pass, else the verdict the window gives of every value */
static SiftCfResult
offset_window(const SiftCfTest *t, int64 base, uint64 maxoff, uint64 *a, uint64 *span)
{
	__int128	lo = (__int128) t->lo - base,
				hi = (__int128) t->hi - base;
	bool		in = t->kind == SIFT_CFT_RANGE;

	if (lo < 0)
		lo = 0;
	if (hi > (__int128) maxoff)
		hi = maxoff;
	if (t->lo > t->hi || lo > hi)
		return in ? SIFT_CF_FALSE : SIFT_CF_TRUE;
	if (lo == 0 && hi == (__int128) maxoff)
		return in ? SIFT_CF_TRUE : SIFT_CF_FALSE;
	*a = (uint64) lo;
	*span = (uint64) (hi - lo);
	return SIFT_CF_BITS;
}

#define SET_BITMAP_BITS		(1 << 18)

/* The keys of a set that a chunk of offsets from base up to maxoff can hold, as a bitmap of the offsets (a bit for each of 0 .. *lim): NULL for a test that is no set, or offsets too many for one */
static uint64 *
set_bitmap(const SiftCfTest *t, int64 base, uint64 maxoff, const SiftCfBounds *range, uint64 *lim)
{
	uint64		top = range->known && (uint64) range->vmax - (uint64) base < maxoff ? (uint64) range->vmax - (uint64) base : maxoff;
	uint64	   *bm;

	if ((t->kind != SIFT_CFT_SET && t->kind != SIFT_CFT_NSET) || top >= SET_BITMAP_BITS)
		return NULL;
	bm = sift_alloc0((top / 64 + 1) * sizeof(uint64));
	for (uint32 i = 0; i < t->nset; i++)
	{
		uint64		off = (uint64) t->set[i] - (uint64) base;

		if (off <= top)
			bm[off >> 6] |= UINT64CONST(1) << (off & 63);
	}
	*lim = top;
	return bm;
}

static inline bool
bitmap_has(const uint64 *bm, uint64 lim, uint64 o)
{
	return o <= lim && ((bm[o >> 6] >> (o & 63)) & 1);
}

SiftCfResult
sift_cf_for(const SiftCfFor *c, const SiftCfTest *t, uint64 *out)
{
	SiftCfResult res;

	if (c->bits > 64)
		return SIFT_CF_UNSUPPORTED;
	if (c->n == 0)
		return SIFT_CF_FALSE;
	res = bounds_verdict(t, &c->range);
	if (res != SIFT_CF_BITS)
		return res;
	if (c->bits == 0)
		return sift_cf_test_value(t, c->base) ? SIFT_CF_TRUE : SIFT_CF_FALSE;
	SIFT_CFSTAT_ADD(SIFT_CFSTAT_PACKED_PASSES, 1);
	memset(out, 0, words_of(c->n) * sizeof(uint64));
	if (is_range(t))
	{
		uint64		a,
					span;

		res = offset_window(t, c->base, width_mask(c->bits), &a, &span);
		if (res != SIFT_CF_BITS)
			return res;
		offsets_in_range(c->packed, c->bits, c->n, a, span, out);
		if (t->kind == SIFT_CFT_NRANGE)
			invert(out, c->n);
		return finish_live(out, c->live, c->n);
	}
	{
		size_t		total = ((size_t) c->n * c->bits + 7) / 8;
		uint64		lim = 0;
		uint64	   *bm = set_bitmap(t, c->base, width_mask(c->bits), &c->range, &lim);
		uint32		done = 0;

		if (bm != NULL)
			done = sift_cf_simd_bitmap_hpack(c->packed, c->bits, c->n, bm, lim, out);
		else if ((t->kind == SIFT_CFT_SET || t->kind == SIFT_CFT_NSET) && c->bits <= 32 && t->nset <= 16)
		{
			uint32		vals[16],
						nvals = 0;
			uint64		wmask = width_mask(c->bits);

			for (uint32 i = 0; i < t->nset; i++)
			{
				uint64		off = (uint64) t->set[i] - (uint64) c->base;

				if (off <= wmask)
					vals[nvals++] = (uint32) off;
			}
			if (nvals == 0)
				return t->kind == SIFT_CFT_SET ? SIFT_CF_FALSE : SIFT_CF_TRUE;
			done = sift_cf_simd_set_hpack(c->packed, c->bits, c->n, vals, nvals, out);
			for (uint32 w = done / 64; w < words_of(c->n); w++)
			{
				uint64		u[BLOCK],
							m = 0;
				uint32		cnt = Min(BLOCK, c->n - w * BLOCK);
				size_t		off = (size_t) w * c->bits * 8;

				unpack_block(c->packed + off, total - off, c->bits, cnt, u);
				for (uint32 j = 0; j < cnt; j++)
					for (uint32 k = 0; k < nvals; k++)
						if (u[j] == vals[k])
						{
							m |= UINT64CONST(1) << j;
							break;
						}
				out[w] = m;
			}
			if (t->kind == SIFT_CFT_NSET)
				invert(out, c->n);
			return finish_live(out, c->live, c->n);
		}
		for (uint32 w = done / 64; w < words_of(c->n); w++)
		{
			uint64		u[BLOCK],
						m = 0;
			uint32		cnt = Min(BLOCK, c->n - w * BLOCK);
			size_t		off = (size_t) w * c->bits * 8;

			if (c->live != NULL && c->live[w] == 0)
				continue;
			unpack_block(c->packed + off, total - off, c->bits, cnt, u);
			if (bm != NULL)
				for (uint32 j = 0; j < cnt; j++)
					m |= (uint64) bitmap_has(bm, lim, u[j]) << j;
			else
				for (uint32 j = 0; j < cnt; j++)
					m |= (uint64) sift_cf_test_value(t, (int64) ((uint64) c->base + u[j])) << j;
			out[w] = m;
		}
		if (bm != NULL)
		{
			sift_free(bm);
			if (t->kind == SIFT_CFT_NSET)
				invert(out, c->n);
		}
	}
	return finish_live(out, c->live, c->n);
}

/* ---- run length ---- */

static void
set_bits(uint64 *out, uint32 pos, uint32 len)
{
	uint32		end = pos + len;

	while (pos < end)
	{
		uint32		w = pos >> 6,
					lo = pos & 63,
					k = Min(end - pos, 64 - lo);
		uint64		m = (k == 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << k) - 1) << lo;

		out[w] |= m;
		pos += k;
	}
}

SiftCfResult
sift_cf_rle(const SiftCfRle *c, const SiftCfTest *t, uint64 *out)
{
	uint64		sum = 0;
	uint32		pos = 0;

	for (uint32 r = 0; r < c->nruns; r++)
		sum += c->lens[r];
	if (sum != c->n)
		return SIFT_CF_UNSUPPORTED;
	if (c->n == 0)
		return SIFT_CF_FALSE;
	memset(out, 0, words_of(c->n) * sizeof(uint64));
	for (uint32 r = 0; r < c->nruns; r++)
	{
		if (sift_cf_test_value(t, c->vals[r]))
			set_bits(out, pos, c->lens[r]);
		pos += c->lens[r];
	}
	return finish(out, c->n);
}

/* ---- dictionary ---- */

/* How many codes the match bits set, and the least and the greatest of them. Every code of the chunk matches only when the match covers all that its width can hold: a code past the dictionary matches none */
static uint32
match_summary(const uint64 *match, uint32 dict_n, uint32 *first, uint32 *last)
{
	uint32		k = 0;

	*first = dict_n;
	*last = 0;
	for (uint32 w = 0, nw = words_of(dict_n); w < nw; w++)
	{
		uint64 word = match[w];

		if (w + 1 == nw && (dict_n & 63))
			word &= (UINT64CONST(1) << (dict_n & 63)) - 1;
		if (word == 0)
			continue;
		if (k == 0)
			*first = (w << 6) + (uint32) __builtin_ctzll(word);
		*last = (w << 6) + (uint32) (63 - __builtin_clzll(word));
		k += sift_pc64(word);
	}
	return k;
}

static bool
code_matches(const uint64 *match, uint32 dict_n, uint64 code)
{
	return code < dict_n && ((match[code >> 6] >> (code & 63)) & 1);
}

/* The first entry of the ascending dict that is not below v (strict: above v) */
static uint32
dict_bound(const int64 *dict, uint32 n, int64 v, bool strict)
{
	uint32		lo = 0,
				hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (strict ? dict[mid] <= v : dict[mid] < v)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

uint32
sift_cf_dict_match_sorted(const int64 *dict, uint32 n, const SiftCfTest *t, uint64 *match)
{
	uint32		from = 0,
				to = 0,
				cnt = 0;

	memset(match, 0, words_of(n) * sizeof(uint64));
	switch (t->kind)
	{
		case SIFT_CFT_NONE:
			return 0;
		case SIFT_CFT_ALL:
			set_bits(match, 0, n);
			return n;
		case SIFT_CFT_RANGE:
		case SIFT_CFT_NRANGE:
			if (t->lo <= t->hi)
			{
				from = dict_bound(dict, n, t->lo, false);
				to = dict_bound(dict, n, t->hi, true);
			}
			if (t->kind == SIFT_CFT_RANGE)
				set_bits(match, from, to - from);
			else
			{
				set_bits(match, 0, from);
				set_bits(match, to, n - to);
			}
			return t->kind == SIFT_CFT_RANGE ? to - from : n - (to - from);
		case SIFT_CFT_MEMBER:
			for (uint32 i = 0; i < n; i++)
				if (sift_cf_test_value(t, dict[i]))
				{
					match[i >> 6] |= UINT64CONST(1) << (i & 63);
					cnt++;
				}
			return cnt;
		default:
			if (n < 64 || t->nset > n / 8)
			{
				for (uint32 di = 0, si = 0; di < n && si < t->nset;)
				{
					if (dict[di] < t->set[si])
						di++;
					else if (dict[di] > t->set[si])
						si++;
					else
					{
						match[di >> 6] |= UINT64CONST(1) << (di & 63);
						cnt++;
						di++;
						si++;
					}
				}
			}
			else
			{
				uint32 base = 0;

				for (uint32 i = 0; i < t->nset && base < n; i++)
				{
					uint32 at = base + dict_bound(dict + base, n - base, t->set[i], false);

					base = at;
					if (at < n && dict[at] == t->set[i] && !((match[at >> 6] >> (at & 63)) & 1))
					{
						match[at >> 6] |= UINT64CONST(1) << (at & 63);
						cnt++;
					}
				}
			}
			if (t->kind == SIFT_CFT_NSET)
			{
				for (uint32 w = 0; w < words_of(n); w++)
					match[w] = ~match[w];
				if (n & 63)
					match[words_of(n) - 1] &= (UINT64CONST(1) << (n & 63)) - 1;
				return n - cnt;
			}
			return cnt;
	}
}

SiftCfResult
sift_cf_dict(const SiftCfDict *c, uint64 *out)
{
	uint32		k,
				first,
				last;
	size_t		total;

	if (c->bits > 32 || (c->dict_n == 0 && c->n > 0) || (c->bits < 32 && c->dict_n > (UINT64CONST(1) << c->bits)))
		return SIFT_CF_UNSUPPORTED;
	if (c->n == 0)
		return SIFT_CF_FALSE;
	k = match_summary(c->match, c->dict_n, &first, &last);
	if (k == 0)
		return SIFT_CF_FALSE;
	if (k == c->dict_n && c->bits < 32 && c->dict_n >= (UINT64CONST(1) << c->bits))
		return SIFT_CF_TRUE;
	SIFT_CFSTAT_ADD(SIFT_CFSTAT_PACKED_PASSES, 1);
	memset(out, 0, words_of(c->n) * sizeof(uint64));
	if (c->bits == 0)
		return (c->match[0] & 1) ? SIFT_CF_TRUE : SIFT_CF_FALSE;
	if (last - first + 1 == k)
	{
		offsets_in_range(c->packed, c->bits, c->n, first, last - first, out);
		return finish_live(out, c->live, c->n);
	}
	total = ((size_t) c->n * c->bits + 7) / 8;
	{
		uint32		done = sift_cf_simd_bitmap_hpack(c->packed, c->bits, c->n, c->match, c->dict_n - 1, out);

		for (uint32 w = done / 64; w < words_of(c->n); w++)
		{
			uint64		u[BLOCK],
						m = 0;
			uint32		cnt = Min(BLOCK, c->n - w * BLOCK);
			size_t		off = (size_t) w * c->bits * 8;

			if (c->live != NULL && c->live[w] == 0)
				continue;
			unpack_block(c->packed + off, total - off, c->bits, cnt, u);
			for (uint32 j = 0; j < cnt; j++)
				m |= (uint64) code_matches(c->match, c->dict_n, u[j]) << j;
			out[w] = m;
		}
	}
	return finish_live(out, c->live, c->n);
}

/* ---- the vertical layout of the codec ---- */

#define VROWS			32
#define VBLOCK			(VROWS * 32)

/* `rows` rows of 32 values of width W (1 .. 32), a row at a time: the 32 values of a row sit in the same bits of 32 consecutive words (or, across a word, of two lots of them), so each row is one shift of a vector */
SIFT_FMV_DEFINE_VOID(static, cf_unpack_rows, (const uint8 *SIFT_RESTRICT src, uint32 W, uint32 rows, uint32 *SIFT_RESTRICT dst), (src, W, rows, dst),
{
	uint32 mask = W >= 32 ? ~0u : (1u << W) - 1;
	for (uint32 r = 0; r < rows; r++)
	{
		uint32 bp = r * W;
		uint32 sh = bp & 31;
		const uint8 *a = src + (size_t) (bp >> 5) * 128;
		uint32 *d = dst + (size_t) r * 32;
		if (sh + W > 32)
		{
			const uint8 *b = a + 128;
			for (uint32 l = 0; l < 32; l++)
			{
				uint32 x, y;
				memcpy(&x, a + 4 * l, 4);
				memcpy(&y, b + 4 * l, 4);
				d[l] = ((x >> sh) | (y << (32 - sh))) & mask;
			}
		}
		else
			for (uint32 l = 0; l < 32; l++)
			{
				uint32 x;
				memcpy(&x, a + 4 * l, 4);
				d[l] = (x >> sh) & mask;
			}
	}
})

/* Block blk of a chunk of n values: how many values it holds, now in dst as u32 */
static uint32
unpack_vblock(const uint8 *words, uint32 W, uint32 n, uint32 blk, uint32 *dst)
{
	uint32		cnt = Min(VBLOCK, n - blk * VBLOCK);

	cf_unpack_rows(words + (size_t) blk * VROWS * W * 4, W, (cnt + 31) / 32, dst);
	return cnt;
}

static inline bool
vblock_is_live(const uint64 *live, uint32 blk, uint32 n)
{
	uint64		acc = 0;

	if (live == NULL)
		return true;
	for (uint32 w = blk * (VBLOCK / 64), w1 = Min(w + VBLOCK / 64, words_of(n)); w < w1; w++)
		acc |= live[w];
	return acc != 0;
}

static inline uint32
vblock_lane(const uint8 *a, uint32 l, uint32 sh, bool cross, uint32 mask)
{
	uint32		x,
				y;

	memcpy(&x, a + 4 * l, 4);
	if (!cross)
		return (x >> sh) & mask;
	memcpy(&y, a + 128 + 4 * l, 4);
	return ((x >> sh) | (y << (32 - sh))) & mask;
}

static void
vblock_set_scalar(const uint8 *src, uint32 W, uint32 rows, const uint32 *vals, uint32 nset, uint64 *out)
{
	uint32		mask = W >= 32 ? ~0u : (1u << W) - 1;

	for (uint32 r = 0; r < rows; r++)
	{
		uint32		bp = r * W, sh = bp & 31, rmask = 0;
		const uint8 *a = src + (size_t) (bp >> 5) * 128;

		for (uint32 l = 0; l < 32; l++)
		{
			uint32		v = vblock_lane(a, l, sh, sh + W > 32, mask);

			for (uint32 k = 0; k < nset; k++)
				if (v == vals[k]) { rmask |= 1u << l; break; }
		}
		out[r >> 1] = (r & 1) == 0 ? (uint64) rmask : (out[r >> 1] | (uint64) rmask << 32);
	}
}

static void
vblock_bitmap_scalar(const uint8 *src, uint32 W, uint32 rows, const uint64 *bm, uint64 lim, uint64 *out)
{
	uint32		mask = W >= 32 ? ~0u : (1u << W) - 1;

	for (uint32 r = 0; r < rows; r++)
	{
		uint32		bp = r * W, sh = bp & 31, rmask = 0;
		const uint8 *a = src + (size_t) (bp >> 5) * 128;

		for (uint32 l = 0; l < 32; l++)
			if (bitmap_has(bm, lim, vblock_lane(a, l, sh, sh + W > 32, mask)))
				rmask |= 1u << l;
		out[r >> 1] = (r & 1) == 0 ? (uint64) rmask : (out[r >> 1] | (uint64) rmask << 32);
	}
}

SiftCfResult
sift_cf_for_vert(const SiftCfForVert *c, const SiftCfTest *t, uint64 *out)
{
	SiftCfResult res;
	uint32		tmp[VBLOCK],
				vals[16],
				nvals = 0;
	uint64		a = 0,
				span = 0,
				lim = 0,
			   *bm;

	if (c->bits < 1 || c->bits > 32)
		return SIFT_CF_UNSUPPORTED;
	if (c->n == 0)
		return SIFT_CF_FALSE;
	res = bounds_verdict(t, &c->range);
	if (res != SIFT_CF_BITS)
		return res;
	if (is_range(t))
	{
		res = offset_window(t, c->base, width_mask(c->bits), &a, &span);
		if (res != SIFT_CF_BITS)
			return res;
	}
	bm = set_bitmap(t, c->base, width_mask(c->bits), &c->range, &lim);
	if (bm == NULL && (t->kind == SIFT_CFT_SET || t->kind == SIFT_CFT_NSET) && t->nset <= 16)
	{
		uint64		wmask = width_mask(c->bits);

		for (uint32 i = 0; i < t->nset; i++)
		{
			uint64		off = (uint64) t->set[i] - (uint64) c->base;

			if (off <= wmask)
				vals[nvals++] = (uint32) off;
		}
		if (nvals == 0)
			return t->kind == SIFT_CFT_SET ? SIFT_CF_FALSE : SIFT_CF_TRUE;
	}
	SIFT_CFSTAT_ADD(SIFT_CFSTAT_PACKED_PASSES, 1);
	memset(out, 0, words_of(c->n) * sizeof(uint64));
	for (uint32 blk = 0; blk * VBLOCK < c->n; blk++)
	{
		uint32		cnt = Min(VBLOCK, c->n - blk * VBLOCK);
		uint32		rows = (cnt + 31) / 32;
		const uint8 *bsrc = c->words + (size_t) blk * VROWS * c->bits * 4;
		uint64	   *bout = out + blk * (VBLOCK / 64);

		if (!vblock_is_live(c->live, blk, c->n))
		{
			SIFT_CFSTAT_ADD(SIFT_CFSTAT_BLOCKS_SKIPPED, 1);
			continue;
		}
		SIFT_CFSTAT_ADD(SIFT_CFSTAT_BLOCKS_TOUCHED, 1);
		SIFT_CFSTAT_ADD(SIFT_CFSTAT_BLOCKS_DECODED, 1);
		if (is_range(t))
		{
			cf_unpack_rows(bsrc, c->bits, rows, tmp);
			cf_range_w32((const uint8 *) tmp, cnt, (uint32) a, (uint32) span, bout);
		}
		else if (bm != NULL || (t->kind == SIFT_CFT_MEMBER && c->base == 0 && t->nmember > 0))
		{
			const uint64 *mb = bm != NULL ? bm : t->member;
			uint64		mlim = bm != NULL ? lim : t->nmember - 1;

			SIFT_CFSTAT_ADD(SIFT_CFSTAT_SIMD_VERT_BM, 1);
			if (!sift_cf_simd_vblock_bitmap(bsrc, c->bits, rows, mb, mlim, bout))
				vblock_bitmap_scalar(bsrc, c->bits, rows, mb, mlim, bout);
		}
		else if (nvals > 0)
		{
			SIFT_CFSTAT_ADD(SIFT_CFSTAT_SIMD_VERT_SET, 1);
			if (!sift_cf_simd_vblock_set(bsrc, c->bits, rows, vals, nvals, bout))
				vblock_set_scalar(bsrc, c->bits, rows, vals, nvals, bout);
		}
		else
		{
			cf_unpack_rows(bsrc, c->bits, rows, tmp);
			for (uint32 j = 0; j < cnt; j++)
				bout[j >> 6] |= (uint64) sift_cf_test_value(t, (int64) ((uint64) c->base + tmp[j])) << (j & 63);
		}
	}
	if (t->kind == SIFT_CFT_NRANGE || ((bm != NULL || nvals > 0) && t->kind == SIFT_CFT_NSET))
		invert(out, c->n);
	if (bm != NULL)
		sift_free(bm);
	return finish_live(out, c->live, c->n);
}

SiftCfResult
sift_cf_dict_vert(const SiftCfDictVert *c, uint64 *out)
{
	uint32		k,
				first,
				last;

	if (c->bits < 1 || c->bits > 32 || c->dict_n == 0 || (c->bits < 32 && c->dict_n > (UINT64CONST(1) << c->bits)))
		return SIFT_CF_UNSUPPORTED;
	if (c->n == 0)
		return SIFT_CF_FALSE;
	k = match_summary(c->match, c->dict_n, &first, &last);
	if (k == 0)
		return SIFT_CF_FALSE;
	if (k == c->dict_n && c->bits < 32 && c->dict_n >= (UINT64CONST(1) << c->bits))
		return SIFT_CF_TRUE;
	if (last - first + 1 == k)
		return sift_cf_for_vert(&(SiftCfForVert) {.base = 0,.bits = c->bits,.n = c->n,.words = c->words,.live = c->live},
								&(SiftCfTest) {.kind = SIFT_CFT_RANGE,.lo = first,.hi = last}, out);
	SIFT_CFSTAT_ADD(SIFT_CFSTAT_PACKED_PASSES, 1);
	memset(out, 0, words_of(c->n) * sizeof(uint64));
	for (uint32 blk = 0; blk * VBLOCK < c->n; blk++)
	{
		uint32		cnt = Min(VBLOCK, c->n - blk * VBLOCK);
		uint32		rows = (cnt + 31) / 32;
		const uint8 *bsrc = c->words + (size_t) blk * VROWS * c->bits * 4;
		uint64	   *bout = out + blk * (VBLOCK / 64);

		if (!vblock_is_live(c->live, blk, c->n))
		{
			SIFT_CFSTAT_ADD(SIFT_CFSTAT_BLOCKS_SKIPPED, 1);
			continue;
		}
		SIFT_CFSTAT_ADD(SIFT_CFSTAT_BLOCKS_TOUCHED, 1);
		SIFT_CFSTAT_ADD(SIFT_CFSTAT_BLOCKS_DECODED, 1);
		SIFT_CFSTAT_ADD(SIFT_CFSTAT_SIMD_VERT_BM, 1);
		if (!sift_cf_simd_vblock_bitmap(bsrc, c->bits, rows, c->match, c->dict_n - 1, bout))
			vblock_bitmap_scalar(bsrc, c->bits, rows, c->match, c->dict_n - 1, bout);
	}
	return finish_live(out, c->live, c->n);
}

/* The vertical delta: block b holds the values from 1024 * b on, the first of which is kept (the checkpoints), and each one is the one before it plus step plus its stored difference */
SiftCfResult
sift_cf_delta_vert(const SiftCfDeltaVert *c, const SiftCfTest *t, uint64 *out)
{
	SiftCfResult res;
	uint32		nblks = (c->n + VBLOCK - 1) / VBLOCK,
				tmp[VBLOCK];
	int64	   *first;
	__int128	min_step,
				max_step;
	bool		asc,
				desc,
				directed;
	uint64		span = (uint64) t->hi - (uint64) t->lo,
				lim = 0,
			   *bm = NULL;
	bool		fast = is_range(t) && t->lo <= t->hi;

	if (c->bits > 32)
		return SIFT_CF_UNSUPPORTED;
	if (c->n == 0)
		return SIFT_CF_FALSE;
	min_step = (__int128) c->step;
	max_step = min_step + (__int128) ((UINT64CONST(1) << c->bits) - 1);
	asc = min_step >= 0;
	desc = max_step <= 0;
	res = bounds_verdict(t, &c->range);
	if (res != SIFT_CF_BITS)
		return res;
	first = sift_alloc(nblks * sizeof(int64));
	first[0] = c->first;
	directed = asc || desc;
	for (uint32 b = 1; b < nblks; b++)
	{
		memcpy(&first[b], c->check + 8 * (size_t) (b - 1), 8);
		directed = directed && (asc ? first[b] >= first[b - 1] : first[b] <= first[b - 1]);
	}
	if (c->range.known && t->kind == SIFT_CFT_SET)
		bm = set_bitmap(t, c->range.vmin, (uint64) c->range.vmax - (uint64) c->range.vmin, &c->range, &lim);
	SIFT_CFSTAT_ADD(SIFT_CFSTAT_PACKED_PASSES, 1);
	memset(out, 0, words_of(c->n) * sizeof(uint64));
	for (uint32 b = 0; b < nblks; b++)
	{
		uint32		from = b * VBLOCK,
					cnt = Min(VBLOCK, c->n - from);
		bool		last = b + 1 == nblks;
		__int128	end = (__int128) first[b] + (__int128) (last ? cnt - 1 : cnt) * (asc ? max_step : min_step);
		bool		bounded = directed && end >= INT64_MIN && end <= INT64_MAX;
		uint64		run = (uint64) first[b];

		if (!vblock_is_live(c->live, b, c->n))
		{
			SIFT_CFSTAT_ADD(SIFT_CFSTAT_BLOCKS_SKIPPED, 1);
			continue;
		}
		if (bounded)
		{
			int64		lo_end = asc ? first[b] : (last ? (int64) end : first[b + 1]),
						hi_end = asc ? (last ? (int64) end : first[b + 1]) : first[b];
			SiftCfBounds blk = {.known = true,.vmin = lo_end,.vmax = hi_end};

			res = bounds_verdict(t, &blk);
			if (res == SIFT_CF_FALSE)
				continue;
			if (res == SIFT_CF_TRUE)
			{
				for (uint32 j = 0; j < cnt; j++)
					out[(from + j) >> 6] |= UINT64CONST(1) << ((from + j) & 63);
				continue;
			}
		}
		SIFT_CFSTAT_ADD(SIFT_CFSTAT_BLOCKS_TOUCHED, 1);
		SIFT_CFSTAT_ADD(SIFT_CFSTAT_BLOCKS_DECODED, 1);
		if (c->bits > 0)
			unpack_vblock(c->words, c->bits, c->n, b, tmp);
		else
			memset(tmp, 0, sizeof(tmp));
		for (uint32 j = 0; j < cnt; j++)
		{
			bool		hit;

			run = j == 0 ? run : run + (uint64) c->step + tmp[j];
			hit = fast ? ((uint64) (int64) run - (uint64) t->lo <= span) == (t->kind == SIFT_CFT_RANGE) :
				bm != NULL ? bitmap_has(bm, lim, run - (uint64) c->range.vmin) : sift_cf_test_value(t, (int64) run);
			out[(from + j) >> 6] |= (uint64) hit << ((from + j) & 63);
		}
	}
	sift_free(first);
	if (bm != NULL)
		sift_free(bm);
	return finish_live(out, c->live, c->n);
}

/* ---- boolean ---- */

SiftCfResult
sift_cf_bool(const uint8 *bits, uint32 n, bool pass0, bool pass1, uint64 *out)
{
	if (n == 0 || (!pass0 && !pass1))
		return SIFT_CF_FALSE;
	if (pass0 && pass1)
		return SIFT_CF_TRUE;
	memset(out, 0, words_of(n) * sizeof(uint64));
	for (uint32 i = 0; i < (n + 7) / 8; i++)
		out[i >> 3] |= (uint64) bits[i] << (8 * (i & 7));
	if (pass0)
		invert(out, n);
	return finish(out, n);
}
