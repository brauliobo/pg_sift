/*
 * mcxtshim.c - palloc and the memory contexts of the unit tests and tools: one heap of chunks, each charged to the context it was
 * allocated in until that context is reset.
 */
#include "postgres.h"

#include "core/cachebudget.h"
#include "pgshim.h"

/* The workspaces of the codec contexts (col/compress.c) live as long as the backend's caches: a reset of the test keeps them */
static char codec_context;

MemoryContext
sift_host_codec_context(void)
{
	return (MemoryContext) &codec_context;
}

void
sift_cache_free(void *ptr)
{
	pfree(ptr);
}

/* A context: the bytes charged to it and its children since its last reset; a reset makes its chunks and theirs stale */
typedef struct ShimCx
{
	struct ShimCx *parent,
			   *child,
			   *sibling;
	size_t		own,
				bytes;
	uint64		gen;
} ShimCx;

#define SHIM_CX_BLOCK 1024

/* Contexts live in blocks the shim owns and are reused after a delete; their gen keeps growing, so older chunks stay stale */
typedef struct ShimCxBlock
{
	struct ShimCxBlock *next;
	ShimCx		cx[SHIM_CX_BLOCK];
} ShimCxBlock;

typedef struct Chunk
{
	struct Chunk *prev,
			   *next;
	size_t		size;
	size_t		space;
	size_t		off;			/* of the chunk header from the block (aligned allocations) */
	ShimCx	   *cx;
	uint64		gen;
} Chunk;

static Chunk arena = {.prev = &arena, .next = &arena};
static Chunk kept = {.prev = &kept, .next = &kept};	/* the chunks pgshim_keep made permanent, never freed at a reset */
static MemoryContextCallback *reset_cbs;
static size_t live;
static size_t peak_baseline;
static size_t peak_live;
static ShimCxBlock *cx_blocks;
static ShimCx *cx_free;			/* deleted contexts, linked by sibling */

static ShimCx *
shim_cx(MemoryContext c)
{
	for (ShimCxBlock *b = cx_blocks; b != NULL; b = b->next)
		if ((ShimCx *) c >= b->cx && (ShimCx *) c < b->cx + SHIM_CX_BLOCK)
			return (ShimCx *) c;
	return NULL;
}

static void
cx_charge(ShimCx *x, ssize_t n)
{
	x->own += n;
	for (; x != NULL; x = x->parent)
		x->bytes += n;
}

static MemoryContext
cx_create(MemoryContext parent)
{
	ShimCx	   *x;

	if (cx_free == NULL)
	{
		ShimCxBlock *b = calloc(1, sizeof(ShimCxBlock));

		if (b == NULL)
			ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory: a block of contexts")));
		b->next = cx_blocks;
		cx_blocks = b;
		for (int i = SHIM_CX_BLOCK - 1; i >= 0; i--)
		{
			b->cx[i].sibling = cx_free;
			cx_free = &b->cx[i];
		}
	}
	x = cx_free;
	cx_free = x->sibling;
	x->parent = shim_cx(parent);
	x->child = NULL;
	x->sibling = x->parent != NULL ? x->parent->child : NULL;
	if (x->parent != NULL)
		x->parent->child = x;
	return (MemoryContext) x;
}

static void
cx_stale(ShimCx *x)
{
	x->own = x->bytes = 0;
	x->gen++;
	for (ShimCx *c = x->child; c != NULL; c = c->sibling)
		cx_stale(c);
}

#define MAX_LIVE ((size_t) 3 << 30)	/* the "server" is out of memory beyond this */

static void *
chunk_alloc(MemoryContext cx, size_t size, size_t align, int flags)
{
	static bool registered;
	Chunk    *c;
	size_t		al = align > 16 ? align : 16;
	size_t		hdr = TYPEALIGN(al, sizeof(Chunk));
	size_t		space = TYPEALIGN(al, hdr + size);
	uint8	   *base;

	if (!registered)
	{
		registered = true;
		atexit(pgshim_reset);
	}
	if (size > MaxAllocSize && !(flags & MCXT_ALLOC_HUGE))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("invalid memory alloc request size %zu", size)));
	if (size > MAX_LIVE || live + size > MAX_LIVE || !(base = aligned_alloc(al, space)))
	{
		if (flags & MCXT_ALLOC_NO_OOM)
			return NULL;
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory: request of %zu bytes", size)));
	}
	c = (Chunk *) (base + hdr) - 1;
	c->size = size;
	c->space = space;
	c->off = hdr;
	c->cx = shim_cx(cx);
	c->gen = c->cx != NULL ? c->cx->gen : 0;
	if (c->cx != NULL)
		cx_charge(c->cx, size);
	c->next = arena.next;
	c->prev = &arena;
	arena.next->prev = c;
	arena.next = c;
	live += size;
	peak_live = Max(peak_live, live);
	if (flags & MCXT_ALLOC_ZERO)
		memset(c + 1, 0, size);
	return c + 1;
}

static void
chunk_free(void *p)
{
	Chunk    *c = (Chunk *) p - 1;

	c->prev->next = c->next;
	c->next->prev = c->prev;
	live -= c->size;
	if (c->cx != NULL && c->gen == c->cx->gen)
		cx_charge(c->cx, -(ssize_t) c->size);
	free((uint8 *) p - c->off);
}

void
pgshim_keep(void)
{
	reset_cbs = NULL;
	if (arena.next == &arena)
		return;
	arena.next->prev = kept.prev;
	kept.prev->next = arena.next;
	arena.prev->next = &kept;
	kept.prev = arena.prev;
	arena.next = arena.prev = &arena;
}

size_t
pgshim_live_bytes(void)
{
	size_t		n = 0;

	for (Chunk *c = arena.next; c != &arena; c = c->next)
		n += c->size;
	return n;
}

void
pgshim_reset_peak_bytes(void)
{
	peak_baseline = peak_live = live;
}

size_t
pgshim_peak_bytes(void)
{
	return peak_live - peak_baseline;
}

void
pgshim_reset(void)
{
	while (reset_cbs)
	{
		MemoryContextCallback *cb = reset_cbs;

		reset_cbs = cb->next;
		cb->func(cb->arg);
	}
	while (arena.next != &arena)
		chunk_free(arena.next + 1);
}

void *
MemoryContextAllocExtended(MemoryContext c, Size n, int flags)
{
	Chunk	   *k;
	void	   *p = chunk_alloc(c, n, 16, flags);

	if (p == NULL || c != (MemoryContext) &codec_context)
		return p;
	k = (Chunk *) p - 1;
	k->prev->next = k->next;
	k->next->prev = k->prev;
	k->next = k->prev = k;
	return p;
}

void *
MemoryContextAlloc(MemoryContext c, Size n)
{
	return chunk_alloc(c, n, 16, 0);
}

void *
MemoryContextAllocZero(MemoryContext c, Size n)
{
	return chunk_alloc(c, n, 16, MCXT_ALLOC_ZERO);
}

void *
MemoryContextAllocHuge(MemoryContext c, Size n)
{
	return chunk_alloc(c, n, 16, MCXT_ALLOC_HUGE);
}

void *
MemoryContextAllocAligned(MemoryContext c, Size n, Size align, int flags)
{
	return chunk_alloc(c, n, align, flags);
}

static void *
chunk_realloc(void *p, Size n, int flags)
{
	const Chunk *c = (Chunk *) p - 1;
	void	   *q = chunk_alloc((MemoryContext) c->cx, n, 16, flags);
	size_t		old = c->size;

	if (q == NULL)
		return NULL;
	memcpy(q, p, Min(old, n));
	chunk_free(p);
	return q;
}

static Size
mul_size_checked(Size a, Size b)
{
	Size		size;

	if (pg_mul_size_overflow(a, b, &size))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("allocation size overflow")));
	return size;
}

__attribute__((weak)) Size
add_size(Size a, Size b)
{
	Size		size;

	if (pg_add_size_overflow(a, b, &size))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("allocation size overflow")));
	return size;
}

Size
mul_size(Size a, Size b)
{
	return mul_size_checked(a, b);
}

__attribute__((weak)) void *
palloc_mul(Size a, Size b)
{
	return chunk_alloc(CurrentMemoryContext, mul_size_checked(a, b), 16, 0);
}

void *
palloc0_mul(Size a, Size b)
{
	return chunk_alloc(CurrentMemoryContext, mul_size_checked(a, b), 16, MCXT_ALLOC_ZERO);
}

__attribute__((weak)) void *
palloc_mul_extended(Size a, Size b, int flags)
{
	return chunk_alloc(CurrentMemoryContext, mul_size_checked(a, b), 16, flags);
}

void *
palloc_extended(Size n, int flags)
{
	return chunk_alloc(CurrentMemoryContext, n, 16, flags);
}

__attribute__((weak)) void *
palloc_aligned(Size n, Size align, int flags)
{
	return chunk_alloc(CurrentMemoryContext, n, align, flags);
}

void *
palloc(Size n)
{
	return chunk_alloc(CurrentMemoryContext, n, 16, 0);
}

void *
palloc0(Size n)
{
	return chunk_alloc(CurrentMemoryContext, n, 16, MCXT_ALLOC_ZERO);
}

void *
repalloc(void *p, Size n)
{
	return chunk_realloc(p, n, 0);
}

void *
repalloc_huge(void *p, Size n)
{
	return chunk_realloc(p, n, MCXT_ALLOC_HUGE);
}

__attribute__((weak)) void *
repalloc_extended(void *p, Size n, int flags)
{
	return chunk_realloc(p, n, flags);
}

__attribute__((weak)) void *
repalloc0(void *p, Size oldsize, Size size)
{
	void	   *q;

	if (unlikely(oldsize > size))
		ereport(ERROR, (errcode(ERRCODE_INTERNAL_ERROR), errmsg_internal("invalid repalloc0 call: oldsize %zu, new size %zu", oldsize, size)));
	q = chunk_realloc(p, size, 0);
	if (size > oldsize)
		memset((char *) q + oldsize, 0, size - oldsize);
	return q;
}

__attribute__((weak)) void *
repalloc_mul(void *p, Size a, Size b)
{
	return chunk_realloc(p, mul_size_checked(a, b), 0);
}

__attribute__((weak)) void *
repalloc_mul_extended(void *p, Size a, Size b, int flags)
{
	return chunk_realloc(p, mul_size_checked(a, b), flags);
}

void
pfree(void *p)
{
	chunk_free(p);
}

char *
pstrdup(const char *s)
{
	return strcpy(palloc(strlen(s) + 1), s);
}

char *
pnstrdup(const char *s, Size n)
{
	char	   *r = palloc(n + 1);

	memcpy(r, s, n);
	r[n] = '\0';
	return r;
}

MemoryContext
AllocSetContextCreateInternal(MemoryContext parent, const char *name, Size a, Size b, Size c)
{
	return cx_create(parent);
}

Size
GetMemoryChunkSpace(void *p)
{
	const Chunk *c = (Chunk *) p - 1;

	return c->space;
}

__attribute__((weak)) Size
MemoryContextMemAllocated(MemoryContext c, bool recurse)
{
	const ShimCx *x = shim_cx(c);

	return x == NULL ? live : recurse ? x->bytes : x->own;
}

__attribute__((weak)) MemoryContext
GenerationContextCreate(MemoryContext parent, const char *name, Size minContextSize, Size initBlockSize, Size maxBlockSize)
{
	(void) parent;
	(void) name;
	(void) minContextSize;
	(void) initBlockSize;
	(void) maxBlockSize;
	return cx_create(parent);
}

__attribute__((weak)) MemoryContext
SlabContextCreate(MemoryContext parent, const char *name, Size blockSize, Size chunkSize)
{
	return cx_create(parent);
}

static void
cx_release(ShimCx *x)
{
	while (x->child != NULL)
	{
		ShimCx	   *c = x->child;

		x->child = c->sibling;
		cx_release(c);
	}
	x->parent = NULL;
	x->sibling = cx_free;
	cx_free = x;
}

void
MemoryContextDelete(MemoryContext c)
{
	ShimCx	   *x = shim_cx(c);

	MemoryContextReset(c);
	if (x == NULL)
		return;
	if (x->parent != NULL)
	{
		ShimCx	  **p = &x->parent->child;

		while (*p != x)
			p = &(*p)->sibling;
		*p = x->sibling;
	}
	cx_release(x);
}

void
MemoryContextReset(MemoryContext c)
{
	ShimCx	   *x = shim_cx(c);

	if (x == NULL)
		return;
	for (ShimCx *p = x->parent; p != NULL; p = p->parent)
		p->bytes -= x->bytes;
	cx_stale(x);
}

__attribute__((weak)) void
MemoryContextRegisterResetCallback(MemoryContext context, MemoryContextCallback *cb)
{
	(void) context;
	cb->next = reset_cbs;
	reset_cbs = cb;
}
