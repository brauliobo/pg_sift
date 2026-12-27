#ifndef SIFT_CACHEBUDGET_H
#define SIFT_CACHEBUDGET_H
extern void (*const sift_vtbl_runtime_crt[])(void);
extern void (*const sift_vtbl_runtime_crt_host[])(void);
extern void (*const sift_vtbl_runtime_host_pg[])(void);
extern void (*const sift_vtbl_runtime_host_pg_testing[])(void);
#include <stdbool.h>
#include <stdint.h>
#include "core/bounds/gen.h"
typedef enum SiftPhaseId
{
#define X(key, ...) SIFT_PHASE_##key,
	SIFT_OPERATIONS(X)
#undef X
	SIFT_PHASE_COUNT
} SiftPhaseId;
typedef enum SiftResourceId
{
#define X(key, ...) SIFT_RESOURCE_##key,
	SIFT_RESOURCES(X)
#undef X
	SIFT_RESOURCE_COUNT
} SiftResourceId;
#define X(key, phase, unit, ...) SIFT_TYPED_##key##_##unit = SIFT_RESOURCE_##key,
enum
{
	SIFT_RESOURCES(X)
};
#undef X
#define sift_resource_id(phase, resource, unit) ((SiftResourceId) SIFT_TYPED_##phase##_##resource##_##unit)
#ifdef SIFT_TESTING
extern uint64_t sift_backend_visits[SIFT_RESOURCE_COUNT];
#define sift_phase_visit(id) ((void) ++sift_backend_visits[id])
#else
#define sift_phase_visit(id) ((void) 0)
#endif
typedef struct SiftBoundValue
{
	uint64_t	value;
	bool		known;
} SiftBoundValue;
typedef struct SiftPhaseInputs
{
#define X(name) SiftBoundValue name;
	SIFT_BOUND_INPUTS(X)
#undef X
#define X(name) SiftBoundValue lim_##name;
	SIFT_BOUND_LIMITS(X)
#undef X
} SiftPhaseInputs;
static inline SiftBoundValue
sift_bound_value(uint64_t value)
{
	return (SiftBoundValue) {value, true};
}
static inline SiftBoundValue
sift_bound_unknown(void)
{
	return (SiftBoundValue) {0, false};
}
#define SIFT_BOUND_BINARY(op, valid, result) \
static inline SiftBoundValue \
sift_bound_##op(SiftBoundValue left, SiftBoundValue right) \
{ \
	const uint64_t a = left.value, b = right.value; \
	return left.known && right.known && (valid) ? sift_bound_value(result) : sift_bound_unknown(); \
}
SIFT_BOUND_BINARY(add, b <= UINT64_MAX - a, a + b)
SIFT_BOUND_BINARY(sub, a >= b, a - b)
SIFT_BOUND_BINARY(mul, b == 0 || a <= UINT64_MAX / b, a * b)
SIFT_BOUND_BINARY(min, true, a < b ? a : b)
SIFT_BOUND_BINARY(max, true, a > b ? a : b)
SIFT_BOUND_BINARY(floor_div, b != 0, a / b)
SIFT_BOUND_BINARY(ceil_div, b != 0, a / b + (a % b != 0))
#undef SIFT_BOUND_BINARY
static inline SiftBoundValue
sift_bound_if_positive(SiftBoundValue input, SiftBoundValue result)
{
	return input.known && input.value ? result : input;
}
static inline SiftBoundValue
sift_bound_ceil_log(SiftBoundValue input, SiftBoundValue base)
{
	uint64_t	depth = 0;
	if (!input.known || !base.known || base.value < 2)
		return sift_bound_unknown();
	while (input.value > 1)
	{
		input = sift_bound_ceil_div(input, base);
		depth++;
	}
	return sift_bound_value(depth);
}
extern SiftPhaseInputs sift_phase_inputs(void);
extern SiftBoundValue sift_resource_bound(SiftResourceId id, const SiftPhaseInputs *in);
#include "core/host.h"
#define SIFT_CACHE_MAX_KINDS 128
typedef struct SiftCacheCounts
{
	uint64		hits;
	uint64		misses;
} SiftCacheCounts;
typedef struct SiftCacheKind
{
	const char *name;
	uint64		(*oldest) (void *ctx);	/* the sift_cache_tick() of its least recently used entry nobody pins; UINT64_MAX when it has none */
	bool		(*evict_one) (void *ctx);	/* drops that entry; false when none could be dropped */
	void		(*evict_all) (void *ctx);	/* drops every entry nobody pins; NULL: calls evict_one(ctx) until false */
	SiftCacheCounts *counts;	/* NULL: the cache does not count its lookups */
	Size		(*bytes) (void *ctx);	/* the bytes its entries hold; NULL: it does not tell */
	void	   *ctx;
} SiftCacheKind;
static inline void
sift_cache_kind_evict_all(const SiftCacheKind *k)
{
	if (k->evict_all != NULL)
		k->evict_all(k->ctx);
	else
		while (k->evict_one(k->ctx))
			;
}
typedef enum SiftCacheClass
{
	SIFT_CACHE_CLS_PLAN = 0,	/* manifest / plan snapshot cache */
	SIFT_CACHE_CLS_PIN,			/* part pin cache */
	SIFT_CACHE_CLS_ZONE,		/* zone map cache */
	SIFT_CACHE_CLS_DICT,		/* dictionary cache */
	SIFT_CACHE_CLS_COUNT
} SiftCacheClass;
typedef struct SiftScanCacheStats
{
	uint64		hits[SIFT_CACHE_CLS_COUNT];
	uint64		misses[SIFT_CACHE_CLS_COUNT];
} SiftScanCacheStats;
#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)
static inline void
sift_cache_stats_note(SiftCacheClass cls, bool hit)
{
	(void) cls;
	(void) hit;
}
#else
extern PGDLLIMPORT SiftScanCacheStats *sift_active_cache_stats;
static inline void
sift_cache_stats_note(SiftCacheClass cls, bool hit)
{
	if (sift_active_cache_stats != NULL && (unsigned) cls < SIFT_CACHE_CLS_COUNT)
	{
		if (hit)
			sift_active_cache_stats->hits[cls]++;
		else
			sift_active_cache_stats->misses[cls]++;
	}
}
static inline SiftScanCacheStats *
sift_cache_stats_push(SiftScanCacheStats *st)
{
	SiftScanCacheStats *prev = sift_active_cache_stats;
	sift_active_cache_stats = st;
	return prev;
}
static inline void
sift_cache_stats_pop(SiftScanCacheStats *prev)
{
	sift_active_cache_stats = prev;
}
#endif
static inline bool
sift_cache_counted(SiftCacheCounts *c, bool hit)
{
	if (hit)
		c->hits++;
	else
		c->misses++;
	return hit;
}
extern PGDLLIMPORT int sift_backend_cache_kb;
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_cache_stress;
#endif
extern MemoryContext sift_cache_create_context(const char *name);
extern MemoryContext sift_cache_create_context_in(MemoryContext parent, const char *name);
extern void sift_cache_adopt_in(MemoryContext cx, MemoryContext parent);
extern void sift_cache_resync_context(MemoryContext cx);
#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)
#define sift_cache_delete_context(cx) MemoryContextDelete(cx)
#define sift_cache_free(ptr) pfree(ptr)
#else
#define sift_cache_delete_context ((void (*)(MemoryContext cx)) sift_vtbl_runtime_host_pg[12])
extern void sift_cache_retire_context(MemoryContext cx);
extern void sift_cache_free(void *ptr);
#endif
struct HTAB;
extern uint64 sift_cache_tick(void);
extern void sift_cache_register(const SiftCacheKind *kind);
extern bool sift_cache_room(Size need);
extern bool sift_cache_commit(void);
#define sift_cache_discard_all ((void (*)(void)) sift_vtbl_runtime_crt_host[0])
extern Size sift_cache_total_bytes(void);
extern Size sift_cache_limit_bytes(void);
extern Size sift_cache_scan_bytes(void);
#ifndef SIFT_MEMTRACK_H
#define SIFT_MEMTRACK_H
typedef enum SiftMemPressure
{
	SIFT_MEM_OK = 0,			/* under the soft limit (80% of the budget) */
	SIFT_MEM_SOFT = 1,			/* the soft limit or over, under the hard limit (95%): cut, spill or flush now */
	SIFT_MEM_HARD = 2			/* the hard limit or over: spill at once or refuse */
} SiftMemPressure;
typedef enum SiftBudgetClass
{
	SIFT_BUDGET_WORK_MEM = 0,	/* work_mem */
	SIFT_BUDGET_HASH_MEM = 1,	/* work_mem * hash_mem_multiplier */
	SIFT_BUDGET_MAINT_MEM = 2	/* maintenance_work_mem */
} SiftBudgetClass;
#define SIFT_MEM_MIN_QUERY_BYTES	((Size) 256 * 1024)
#define SIFT_MEM_INIT_BLOCK			(8 * 1024)
#define SIFT_MEM_EXACT_BLOCK		(2 * 1024)	/* the blocks of sift_mem_allocset_exact_create */
#define SIFT_MEM_GEN_BLOCK			(64 * 1024)
#define SIFT_MEM_MAX_BLOCK			(256 * 1024)
#define SIFT_MEM_SOFT_PCT			80
#define SIFT_MEM_HARD_PCT			95
#define SIFT_MEM_POOL_MAX_INLINE	((Size) (MaxAllocSize / 2) - 1)
typedef struct SiftMemGrant
{
	MemoryContextCallback cleanup;
	Size		held;
} SiftMemGrant;
typedef struct SiftMemTracker
{
	const char *name;			/* what it measures: the row of sift._test_mem_highwater() */
	MemoryContext root_cx;		/* the tree MemoryContextMemAllocated measures */
	SiftBudgetClass cls;
	Size		budget;
	Size		soft_limit;
	Size		hard_limit;
	Size		peak_bytes;
	uint64		checks;			/* exact walks of the tree */
	uint32		sample_mask;	/* a power of two minus one: an inexact check in a row loop walks the tree once in sample_mask + 1 calls */
	uint32		sample_cnt;
	Size		last_used;
	Size		admitted_bytes;	/* bytes currently admitted to cluster-wide sift.max_server_memory_usage */
	bool		admit_denied;	/* true when cluster-wide admission refused growth: spill immediately */
	bool		owns_cx;		/* sift_mem_end() deletes root_cx */
	struct SiftMemTracker *parent;	/* server credit is held at the root */
	Size		base;			/* what the tree held when the tracker began (sift_mem_rebase): not counted */
} SiftMemTracker;
extern int	sift_mem_maint_kb(void);
extern Size sift_mem_raw_bytes(SiftBudgetClass cls);
extern Size sift_mem_par_budget(SiftBudgetClass cls, int nparticipants, int noperators);
extern Size sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators);
static inline Size
sift_mem_pool_cap(Size budget, uint32 nshares)
{
	const Size	share = budget / Max(nshares, 1U);
	return Max((Size) BLCKSZ, Min(share, SIFT_MEM_POOL_MAX_INLINE));
}
extern void sift_mem_init(SiftMemTracker *t, const char *name, MemoryContext parent_cx, bool create_child, SiftBudgetClass cls, int nparticipants, int noperators);
extern void sift_mem_init_slice(SiftMemTracker *t, const char *name, MemoryContext cx, bool owns_cx, SiftBudgetClass cls, Size budget);
extern void sift_mem_init_sub(SiftMemTracker *t, const char *name, MemoryContext cx, bool owns_cx, Size slice_bytes);
extern void sift_mem_rebase(SiftMemTracker *t);
extern void sift_mem_commit(SiftMemGrant *grant, MemoryContext cx, Size bytes);
extern void sift_mem_end(SiftMemTracker *t);
extern Size sift_mem_used(SiftMemTracker *t);
extern SiftMemPressure sift_mem_shared_pressure(const SiftMemTracker *t);
extern SiftMemPressure sift_mem_pressure(SiftMemTracker *t, bool exact);
extern bool sift_mem_would_exceed(SiftMemTracker *t, Size extra);
extern void *sift_mem_alloc(SiftMemTracker *t, MemoryContext cx, Size bytes);
extern MemoryContext sift_mem_allocset_create(MemoryContext parent, const char *name);
extern MemoryContext sift_mem_generation_create(MemoryContext parent, const char *name);
extern MemoryContext sift_mem_allocset_exact_create(MemoryContext parent, const char *name);
extern void sift_mem_release_os(Size freed_bytes);
extern void sift_mem_reset_release(MemoryContext cx);
extern void sift_mem_delete_release(MemoryContext cx);
extern void sift_mem_trim_os(void);
#define sift_mem_note_freed ((void (*)(Size freed)) sift_vtbl_runtime_crt[27])
extern void sift_mem_trim_if_free(Size min_free_bytes);
typedef struct SiftRssReleaseReport SiftRssReleaseReport;
static inline void
sift_budget_check(Size bytes, int budget_kb, const char *what, const char *setting, const char *hint)
{
	if (bytes > (Size) budget_kb * 1024)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("%s needs %zu kB, more than %s (%d kB)", what, (size_t) ((bytes + 1023) / 1024), setting, budget_kb),
						errhint("Raise %s%s%s.", setting, hint ? ", or " : "", hint ? hint : "")));
}
#ifdef SIFT_TESTING
#define sift_mem_assert_within ((void (*)(SiftMemTracker *t)) sift_vtbl_runtime_host_pg_testing[8])
#define sift_mem_assert_sample ((void (*)(SiftMemTracker *t)) sift_vtbl_runtime_host_pg_testing[7])
#define sift_mem_assert_sampled(t) \
	do { if (((t)->sample_cnt++ & (t)->sample_mask) == 0) sift_mem_assert_sample(t); } while (0)
#else
#define sift_mem_assert_within(t) ((void) 0)
#define sift_mem_assert_sampled(t) ((void) 0)
#endif
#endif							/* SIFT_MEMTRACK_H */
#include <math.h>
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
#endif /* SIFT_CACHEBUDGET_H */
