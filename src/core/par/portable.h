#ifndef SIFT_CORE_PAR_PORTABLE_H
#define SIFT_CORE_PAR_PORTABLE_H

#include <setjmp.h>
#include <stdatomic.h>
#include "core/host.h"
#include "core/damage.h"

#define SIFT_ARENA_ALIGN	64

typedef struct SiftArena
{
	uint8	   *base;			/* SIFT_ARENA_ALIGN-aligned slab */
	size_t		cap;
	size_t		used;
	size_t		high_water;
} SiftArena;

typedef size_t SiftArenaMark;

/* The slab (cap bytes, SIFT_ARENA_ALIGN-aligned) belongs to the caller */
static inline void
sift_arena_init(SiftArena *a, void *slab, size_t cap)
{
	Assert(((uintptr_t) slab & (SIFT_ARENA_ALIGN - 1)) == 0);
	a->base = slab;
	a->cap = cap;
	a->used = 0;
	a->high_water = 0;
}

/* NULL when the arena cannot hold n more bytes at the alignment (a power of two); no sum here can wrap, whatever n */
static inline void *
sift_arena_alloc(SiftArena *a, size_t n, size_t align)
{
	const size_t pad = (size_t) (-((uintptr_t) a->base + a->used)) & (align - 1);
	size_t		off;

	if (unlikely(pad > a->cap - a->used || n > a->cap - a->used - pad))
		return NULL;
	off = a->used + pad;
	a->used = off + n;
	if (a->used > a->high_water)
		a->high_water = a->used;
	return a->base + off;
}

static inline void *
sift_arena_alloc0(SiftArena *a, size_t n, size_t align)
{
	void	   *p = sift_arena_alloc(a, n, align);

	if (likely(p != NULL))
		memset(p, 0, n);
	return p;
}

static inline SiftArenaMark
sift_arena_mark(const SiftArena *a)
{
	return a->used;
}

static inline void
sift_arena_rewind(SiftArena *a, SiftArenaMark m)
{
	a->used = m;
}

static inline void
sift_arena_reset(SiftArena *a)
{
	a->used = 0;
}

/* An arena of cap bytes in cx (its header and slab are one allocation: one leader allocation per worker, no shared cache line), freed with cx */
extern SiftArena *sift_arena_create(MemoryContext cx, size_t cap);

typedef enum SiftErrCode
{
	SIFT_OK = 0,
	SIFT_ERR_CORRUPT,			/* XX001 */
	SIFT_ERR_UNSUPPORTED,		/* 0A000 */
	SIFT_ERR_RANGE,				/* 22003 */
	SIFT_ERR_INVALID_PARAM,		/* 22023 */
	SIFT_ERR_LIMIT,				/* 54000 */
	SIFT_ERR_ARENA_FULL,		/* arg0: bytes asked, arg1: bytes left; the leader runs the work on the backend path */
	SIFT_ERR_SERIAL,			/* what the worker holds is not for a worker (a value it does not fold): nothing of it is done, and the leader runs it on the backend path */
	SIFT_ERR_WORK_MEM			/* the leader spills */
} SiftErrCode;

typedef struct SiftErr
{
	SiftErrCode code;
	uint32		arg0;
	uint32		arg1;
	const char *hint;			/* a string literal (SIFT_ERR_UNSUPPORTED) */
	char		msg[96];		/* the message of the error, cut at its length */
} SiftErr;

/* The scope of a worker call: where SIFT_FAIL_* and sift_alloc of the thread go until sift_scope_leave. Scopes nest on one thread */
typedef struct SiftScope
{
	SiftArena  *arena;
	SiftErr    *err;
	struct SiftScope *prev;
	jmp_buf    *jmp;			/* of the frame sift_throw unwinds to; NULL for a caller that never throws (Rust) */
} SiftScope;

extern _Thread_local SiftScope *sift_scope;

static inline bool
sift_arena_scoped(void)
{
	return sift_scope != NULL;
}

static inline void
sift_scope_enter(SiftScope *sc, SiftArena *a, SiftErr *err, jmp_buf *jmp)
{
	memset(err, 0, sizeof(*err));
	sc->arena = a;
	sc->err = err;
	sc->prev = sift_scope;
	sc->jmp = jmp;
	sift_scope = sc;
}

static inline void
sift_scope_leave(SiftScope *sc)
{
	sift_scope = sc->prev;
}

#define SIFT_ARENA_TRY(a, err) \
	SiftScope	sift_sc_; \
	jmp_buf		sift_jmp_; \
	sift_scope_enter(&sift_sc_, (a), (err), &sift_jmp_); \
	if (_setjmp(sift_jmp_) == 0) \
	{

#define SIFT_ARENA_END \
		sift_scope_leave(&sift_sc_); \
		return true; \
	} \
	sift_scope_leave(&sift_sc_); \
	return false;

/* Fills the SiftErr of the scope and unwinds to its end */
extern void sift_throw(SiftErrCode code, const char *hint, const char *fmt,...) pg_attribute_printf(3, 4) __attribute__((noreturn));

/*
 * The raise of a decoder that runs on the backend or on a worker. The arguments are those of errmsg (a format and its values); the error
 * of a worker has the text of the one of the backend, cut at the length of SiftErr.msg.
 */
#define SIFT_FAIL_CORRUPT(...) \
	do { \
		if (sift_arena_scoped()) \
			sift_throw(SIFT_ERR_CORRUPT, NULL, __VA_ARGS__); \
		SIFT_DAMAGE_DATA(NULL, errmsg(__VA_ARGS__)); \
	} while (0)

/* hint: a string literal, what to do about it */
#define SIFT_FAIL_UNSUPPORTED(hint, ...) \
	do { \
		if (sift_arena_scoped()) \
			sift_throw(SIFT_ERR_UNSUPPORTED, hint, __VA_ARGS__); \
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg(__VA_ARGS__), errhint("%s", hint))); \
	} while (0)

#define SIFT_FAIL_RANGE(...) \
	do { \
		if (sift_arena_scoped()) \
			sift_throw(SIFT_ERR_RANGE, NULL, __VA_ARGS__); \
		ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg(__VA_ARGS__))); \
	} while (0)

#define SIFT_FAIL_INVALID(...) \
	do { \
		if (sift_arena_scoped()) \
			sift_throw(SIFT_ERR_INVALID_PARAM, NULL, __VA_ARGS__); \
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg(__VA_ARGS__))); \
	} while (0)

/*
 * palloc, palloc0, pfree on a backend; the bump of the arena of the scope inside one (SIFT_ARENA_ALIGN-aligned, SIFT_ERR_ARENA_FULL when it
 * is full). sift_free of a pointer of the arena of a scope does nothing: the arena is rewound, not freed.
 */
extern void *sift_alloc(size_t n);
extern void *sift_alloc0(size_t n);
extern void *sift_alloc_aligned(size_t n, size_t align);
extern void sift_free(void *p);

/* The first error of a set of threads: the first writer wins, the leader reads it once they are joined (or polls sift_errlatch_peek to stop early) */
typedef struct SiftErrLatch
{
	_Atomic uint32 state;
	SiftErr		first;
} SiftErrLatch;

extern void sift_errlatch_init(SiftErrLatch *latch);
/* True when this error is the first one */
extern bool sift_errlatch_post(SiftErrLatch *latch, const SiftErr *err);
/* True when an error was posted */
extern bool sift_errlatch_peek(const SiftErrLatch *latch);
/* True, and the first error in *err, when one was posted and is complete */
extern bool sift_errlatch_get(const SiftErrLatch *latch, SiftErr *err);

extern void sift_err_fill(SiftErr *err, SiftErrCode code, uint32 arg0, uint32 arg1, const char *msg);

/* On the backend: raises the error of a worker as the decoder raises it there (rel: the index, NULL for the one of the context scope, core/pg.h) */
extern void sift_err_rethrow(Relation rel, const SiftErr *err) __attribute__((noreturn));

/* Whether a ranks before b */
typedef bool (*SiftTopKBetter) (const void *a, const void *b, const void *ctx);
struct SiftParTopK;

/* The candidate into the slot dst, once it is among the K best: the bytes that it points to (a text key) are copied into str. false when str has no room */
typedef bool (*SiftTopKStore) (void *dst, const void *cand, struct SiftParTopK *tk);

typedef struct SiftParTopK
{
	uint8	   *slot;			/* k elements of elem_size bytes: a binary heap, the worst at slot 0 */
	size_t		elem_size;
	uint32		k;
	uint32		n;
	SiftArena	str;			/* what store copies: the bytes behind the elements */
	SiftTopKBetter better;
	SiftTopKStore store;		/* NULL: the candidate is copied as it is */
	const void *ctx;
} SiftParTopK;

/* The heap, and str_bytes of the arena a for the bytes behind its elements: false when a does not hold them */
extern bool sift_par_topk_init(SiftParTopK *tk, SiftArena *a, uint32 k, size_t elem_size, size_t str_bytes, SiftTopKBetter better, SiftTopKStore store,
						   const void *ctx);
/* The candidate, when it ranks among the K best; false when store has no room (the heap is as it was) */
extern bool sift_par_topk_offer(SiftParTopK *tk, const void *cand);

/* The worst of the K best; NULL until the heap holds K */
static inline const void *
sift_par_topk_worst(const SiftParTopK *tk)
{
	return tk->n == tk->k ? tk->slot : NULL;
}

/* The elements of the nw heaps in order, as pointers into them (kept in out): *sorted, and in *n the first K of them, or all there are; false when out has no room */
extern bool sift_par_topk_merge(SiftParTopK *const *heap, int nw, SiftArena *out, const void ***sorted, uint32 *n);

/*
 * The bound that threads share: a key that only grows (the larger it is, the more it rules out), raised by compare-and-swap, read before each unit of work. A value becomes a key by the functions
 * below, so that a bound on an integer in either order, or on a score, is one thing. The embedder places it alone on its cache line when threads read it often.
 */
typedef struct SiftAtomicBound
{
	_Atomic uint64 key;
} SiftAtomicBound;

extern void sift_bound_init(SiftAtomicBound *b, uint64 key);
extern uint64 sift_bound_load(const SiftAtomicBound *b);
extern void sift_bound_raise(SiftAtomicBound *b, uint64 key);

/* v as a key: desc, a larger value is the better, and the bound rises with the K-th best; else a smaller one is, and the bound falls */
extern uint64 sift_bound_key_i64(int64 v, bool desc);
/* A score as a key (the larger the better), and back */
extern uint64 sift_bound_key_f32(float v);
extern float sift_bound_f32(uint64 key);

#define SIFT_SB_MIN		256

static inline void
sift_sb_reset(StringInfo s)
{
	s->len = 0;
	s->cursor = 0;
	s->data[0] = '\0';
}

static inline void
sift_sb_init(StringInfo s)
{
	if (likely(!sift_arena_scoped()))
	{
		initStringInfo(s);
		return;
	}
	s->data = sift_alloc(SIFT_SB_MIN);
	s->maxlen = SIFT_SB_MIN;
	sift_sb_reset(s);
}

/* Room for n more bytes and the NUL that ends them */
static inline void
sift_sb_need(StringInfo s, int n)
{
	if (likely(!sift_arena_scoped()))
		enlargeStringInfo(s, n);
	else if (unlikely(s->len + n >= s->maxlen))
	{
		int			cap = Max(2 * s->maxlen, s->len + n + 1);
		char	   *grown = sift_alloc(cap);

		memcpy(grown, s->data, s->len + 1);
		s->data = grown;
		s->maxlen = cap;
	}
}

static inline void
sift_sb_append(StringInfo s, const void *src, int n)
{
	sift_sb_need(s, n);
	memcpy(s->data + s->len, src, n);
	s->len += n;
	s->data[s->len] = '\0';
}

static inline void
sift_sb_spaces(StringInfo s, int n)
{
	sift_sb_need(s, n);
	memset(s->data + s->len, ' ', n);
	s->len += n;
	s->data[s->len] = '\0';
}

static inline void
sift_sb_char(StringInfo s, char c)
{
	sift_sb_append(s, &c, 1);
}

/* Zeros up to the next multiple of 8 bytes: what a reader of the wire MAXALIGNs past */
static inline void
sift_sb_pad8(StringInfo s)
{
	static const char zeros[8] = {0};

	if (s->len & 7)
		sift_sb_append(s, zeros, 8 - (s->len & 7));
}

#define SIFT_RADIX_BITS		6
#define SIFT_RADIX_PARTS	(1 << SIFT_RADIX_BITS)
#define SIFT_RADIX_LINE		64

typedef struct SiftRadixBlock
{
	struct SiftRadixBlock *next;
	uint32		used;
	uint32		cap;
} SiftRadixBlock;

typedef struct SiftRadixStream
{
	SiftRadixBlock *head;
	SiftRadixBlock *tail;
	uint64		nrec;
} SiftRadixStream;

/* Whole records of one layout (a multiple of 8 bytes each: a chunk is read as words); the records of a partition wait in a line until it is full */
typedef struct SiftRadixOut
{
	SiftArena  *arena;
	uint32		block_max;
	SiftRadixStream st[SIFT_RADIX_PARTS];
	uint8		fill[SIFT_RADIX_PARTS];
	_Alignas(64) uint8 line[SIFT_RADIX_PARTS][SIFT_RADIX_LINE];
} SiftRadixOut;

/* The partition of a 64-bit hash: its top bits, so that the low bits stay the place of a key in the table of its partition */
static inline uint32
sift_radix_part(uint64 h)
{
	return (uint32) (h >> (64 - SIFT_RADIX_BITS));
}

extern void sift_radix_simd_init(void);
extern void sift_radix_init(SiftRadixOut *o, SiftArena *a);

/* Called by a thread that has written streams that others read, before it says it is done: the lines it flushed are then in memory */
extern void sift_radix_publish(void);

/* The record that does not fit the line of p (the line goes to its stream first): the slow part of sift_radix_reserve */
extern void *sift_radix_reserve_flush(SiftRadixOut *o, uint32 p, uint32 len);

/* Room for a record of len bytes in partition p, to be written before the next call on o; NULL when the arena has none (nothing is reserved) */
static inline void *
sift_radix_reserve(SiftRadixOut *o, uint32 p, uint32 len)
{
	const uint32 fill = o->fill[p];

	if (len > SIFT_RADIX_LINE - fill)
		return sift_radix_reserve_flush(o, p, len);
	o->fill[p] = fill + len;
	o->st[p].nrec++;
	return o->line[p] + fill;
}

/* A copy of rec; false when the arena has no room */
static inline bool
sift_radix_put(SiftRadixOut *o, uint32 p, const void *rec, uint32 len)
{
	void	   *dst = sift_radix_reserve(o, p, len);

	if (dst == NULL)
		return false;
	memcpy(dst, rec, len);
	return true;
}

/* The records of p in chunks of whole records (the blocks, then what waits in the line); stops at a chunk that returns false, and says so */
typedef bool (*SiftRadixChunkFn) (void *arg, const uint8 *data, uint32 len);
extern bool sift_radix_scan(const SiftRadixOut *o, uint32 p, SiftRadixChunkFn fn, void *arg);

/* The records of p */
static inline uint64
sift_radix_nrec(const SiftRadixOut *o, uint32 p)
{
	return o->st[p].nrec;
}

#endif	/* SIFT_CORE_PAR_PORTABLE_H */
