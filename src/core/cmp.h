#ifndef SIFT_CMP_H
#define SIFT_CMP_H
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#define SIFT_DEFINE_CMP(name, type) \
static inline int \
name(const void *a, const void *b) \
{ \
	type		x = *(const type *) a, \
				y = *(const type *) b; \
\
	return (x > y) - (x < y); \
}
SIFT_DEFINE_CMP(sift_cmp_i32, int32_t)
SIFT_DEFINE_CMP(sift_cmp_i64, int64_t)
SIFT_DEFINE_CMP(sift_cmp_u64, uint64_t)
SIFT_DEFINE_CMP(sift_cmp_u32, uint32_t)
SIFT_DEFINE_CMP(sift_cmp_f64, double)
static inline uint32_t
sift_i64_sort_unique(int64_t *v, uint32_t n)
{
	uint32_t	m = 0;
	qsort(v, n, sizeof(int64_t), sift_cmp_i64);
	for (uint32_t i = 0; i < n; i++)
		if (m == 0 || v[i] != v[m - 1])
			v[m++] = v[i];
	return m;
}
static inline int
sift_f8_cmp(double a, double b)
{
	bool		an = a != a,
				bn = b != b;
	return an || bn ? an - bn : (a > b) - (a < b);
}
static inline bool
sift_f8_takes(double x, double cur, bool min)
{
	const int	c = sift_f8_cmp(x, cur);
	return min ? c <= 0 : c >= 0;
}
static inline double
sift_f8_quiet(double nan)
{
	uint64_t	bits;
	memcpy(&bits, &nan, sizeof(bits));
	bits |= UINT64_C(0x0008000000000000);
	memcpy(&nan, &bits, sizeof(nan));
	return nan;
}
static inline bool
sift_f8_signaling(double x)
{
	uint64_t	bits;
	memcpy(&bits, &x, sizeof(bits));
	return isnan(x) && !(bits & UINT64_C(0x0008000000000000));
}
static inline double
sift_f8_inf_nan(void)
{
	const double inf = INFINITY;
	return inf - inf;
}
static inline int
sift_term_cmp(const char *a, int alen, const char *b, int blen)
{
	int			c = memcmp(a, b, alen < blen ? alen : blen);
	return c ? c : (alen > blen) - (alen < blen);
}
#define SIFT_BISECT(type, m, lo, hi, below) \
	do { \
		while ((lo) < (hi)) \
		{ \
			type		m = (lo) + ((hi) - (lo)) / 2; \
\
			if (below) \
				(lo) = m + 1; \
			else \
				(hi) = m; \
		} \
	} while (0)
#define SIFT_DEFINE_SORT(NAME, T, LESS) \
static void \
NAME##_sift(T *a, size_t i, size_t n) \
{ \
	T			x = a[i]; \
	size_t		c; \
\
	while ((c = 2 * i + 1) < n) \
	{ \
		if (c + 1 < n && LESS(&a[c], &a[c + 1])) \
			c++; \
		if (!LESS(&x, &a[c])) \
			break; \
		a[i] = a[c]; \
		i = c; \
	} \
	a[i] = x; \
} \
\
static void \
NAME##_rec(T *a, size_t n, int depth) \
{ \
	while (n > 16) \
	{ \
		T			p; \
		size_t		i = 0, \
					j = n - 1, \
					m = n / 2; \
\
		if (depth-- == 0) \
		{ \
			for (size_t k = n / 2; k-- > 0;) \
				NAME##_sift(a, k, n); \
			for (size_t k = n; k-- > 1;) \
			{ \
				T			t = a[0]; \
\
				a[0] = a[k]; \
				a[k] = t; \
				NAME##_sift(a, 0, k); \
			} \
			return; \
		} \
		p = LESS(&a[0], &a[m]) ? (LESS(&a[m], &a[j]) ? a[m] : (LESS(&a[0], &a[j]) ? a[j] : a[0])) : (LESS(&a[0], &a[j]) ? a[0] : (LESS(&a[m], &a[j]) ? a[j] : a[m])); \
		while (i <= j) \
		{ \
			while (LESS(&a[i], &p)) \
				i++; \
			while (LESS(&p, &a[j])) \
				j--; \
			if (i <= j) \
			{ \
				T			t = a[i]; \
\
				a[i++] = a[j]; \
				a[j] = t; \
				if (j-- == 0) \
					break; \
			} \
		} \
		if (j + 1 < n - i) \
		{ \
			NAME##_rec(a, j + 1, depth); \
			a += i; \
			n -= i; \
		} \
		else \
		{ \
			NAME##_rec(a + i, n - i, depth); \
			n = j + 1; \
		} \
	} \
	for (size_t k = 1; k < n; k++) \
	{ \
		T			x = a[k]; \
		size_t		h = k; \
\
		for (; h > 0 && LESS(&x, &a[h - 1]); h--) \
			a[h] = a[h - 1]; \
		a[h] = x; \
	} \
} \
\
static inline void \
NAME(T *a, size_t n) \
{ \
	int			depth = 0; \
\
	for (size_t m = n; m > 1; m >>= 1) \
		depth += 2; \
	NAME##_rec(a, n, depth); \
}
#define SIFT_RADIX_MAX_DIGIT 12
#define SIFT_DEFINE_RADIX_SORT(NAME, T, KEY, KEY2, TIE, ALLOC, FREE, FALLBACK) \
static void \
NAME(T *a, size_t n) \
{ \
	int64_t		mn[2], \
				mx[2]; \
	int			bits[2], \
				dw[2], \
				npass[2], \
				maxd; \
	T		   *tmp, \
			   *src = a, \
			   *dst; \
	uint32_t   *cnt; \
\
	if (n < 512 || n > UINT32_MAX) \
	{ \
		FALLBACK(a, n); \
		return; \
	} \
	mn[0] = mx[0] = KEY(&a[0]); \
	mn[1] = mx[1] = KEY2(&a[0]); \
	for (size_t i = 1; i < n; i++) \
	{ \
		int64_t		k0 = KEY(&a[i]), \
					k1 = KEY2(&a[i]); \
\
		if (TIE(&a[i]) < TIE(&a[i - 1])) \
		{ \
			FALLBACK(a, n); \
			return; \
		} \
		mn[0] = k0 < mn[0] ? k0 : mn[0]; \
		mx[0] = k0 > mx[0] ? k0 : mx[0]; \
		mn[1] = k1 < mn[1] ? k1 : mn[1]; \
		mx[1] = k1 > mx[1] ? k1 : mx[1]; \
	} \
	if (mn[0] == mx[0] && mn[1] == mx[1]) \
		return; \
	maxd = n >= 32768 ? SIFT_RADIX_MAX_DIGIT : n >= 4096 ? 10 : 8; \
	for (int c = 0; c < 2; c++) \
	{ \
		uint64_t	range = (uint64_t) mx[c] - (uint64_t) mn[c]; \
\
		for (bits[c] = 0; bits[c] < 64 && (range >> bits[c]) != 0; bits[c]++) \
			; \
		npass[c] = (bits[c] + maxd - 1) / maxd; \
		dw[c] = npass[c] == 0 ? 0 : (bits[c] + npass[c] - 1) / npass[c]; \
	} \
	if ((tmp = (T *) ALLOC(n * sizeof(T) + ((size_t) 1 << maxd) * sizeof(uint32_t))) == NULL) \
	{ \
		FALLBACK(a, n); \
		return; \
	} \
	cnt = (uint32_t *) (tmp + n); \
	dst = tmp; \
	for (int c = 1; c >= 0; c--) \
	{ \
		for (int k = 0, shift = 0; k < npass[c]; k++, shift += dw[c]) \
		{ \
			uint64_t	mask = ((uint64_t) 1 << dw[c]) - 1, \
						base = (uint64_t) mn[c]; \
			size_t		sum = 0; \
			bool		shared = false; \
			T		   *t; \
\
			memset(cnt, 0, ((size_t) 1 << dw[c]) * sizeof(uint32_t)); \
			if (c == 0) \
				for (size_t i = 0; i < n; i++) \
					cnt[(((uint64_t) KEY(&src[i]) - base) >> shift) & mask]++; \
			else \
				for (size_t i = 0; i < n; i++) \
					cnt[(((uint64_t) KEY2(&src[i]) - base) >> shift) & mask]++; \
			for (size_t b = 0; b <= mask; b++) \
			{ \
				size_t		x = cnt[b]; \
\
				shared |= x == n; \
				cnt[b] = sum; \
				sum += x; \
			} \
			if (shared) \
				continue; \
			if (c == 0) \
				for (size_t i = 0; i < n; i++) \
					dst[cnt[(((uint64_t) KEY(&src[i]) - base) >> shift) & mask]++] = src[i]; \
			else \
				for (size_t i = 0; i < n; i++) \
					dst[cnt[(((uint64_t) KEY2(&src[i]) - base) >> shift) & mask]++] = src[i]; \
			t = src; \
			src = dst; \
			dst = t; \
		} \
	} \
	if (src != a) \
		memcpy(a, src, n * sizeof(T)); \
	FREE(tmp); \
}
#define SIFT_DEFINE_SORT_SCALAR(name, T) \
SIFT_DEFINE_SORT(name##_typed, T, SIFT_SORT_LESS_SCALAR) \
static inline void \
name(void *a, size_t n) \
{ \
	name##_typed((T *) a, n); \
}
#define SIFT_SORT_LESS_SCALAR(x, y) (*(x) < *(y))
SIFT_DEFINE_SORT_SCALAR(sift_sort_i16, int16_t)
SIFT_DEFINE_SORT_SCALAR(sift_sort_i32, int32_t)
SIFT_DEFINE_SORT_SCALAR(sift_sort_i64, int64_t)
SIFT_DEFINE_SORT_SCALAR(sift_sort_u32, uint32_t)
SIFT_DEFINE_SORT_SCALAR(sift_sort_u64, uint64_t)
#define SIFT_DEFINE_HEAP(NAME, T, CTX_T, BEFORE) \
static inline void __attribute__((unused)) \
NAME##_sift_up(T *a, size_t i, CTX_T ctx) \
{ \
	T			x = a[i]; \
	size_t		p; \
	(void) ctx; \
\
	for (; i > 0 && BEFORE(ctx, &x, &a[p = (i - 1) >> 1]); i = p) \
		a[i] = a[p]; \
	a[i] = x; \
} \
\
static inline void __attribute__((unused)) \
NAME##_sift_down(T *a, size_t i, size_t n, CTX_T ctx) \
{ \
	T			x = a[i]; \
	size_t		c; \
	(void) ctx; \
\
	while ((c = 2 * i + 1) < n) \
	{ \
		if (c + 1 < n && BEFORE(ctx, &a[c + 1], &a[c])) \
			c++; \
		if (!BEFORE(ctx, &a[c], &x)) \
			break; \
		a[i] = a[c]; \
		i = c; \
	} \
	a[i] = x; \
} \
\
static inline void __attribute__((unused)) \
NAME##_heapify(T *a, size_t n, CTX_T ctx) \
{ \
	for (size_t i = n / 2; i-- > 0;) \
		NAME##_sift_down(a, i, n, ctx); \
} \
\
static inline void __attribute__((unused)) \
NAME##_push(T *a, size_t n, T x, CTX_T ctx) \
{ \
	a[n] = x; \
	NAME##_sift_up(a, n, ctx); \
}
#endif							/* SIFT_CMP_H */
