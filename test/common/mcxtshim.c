/*
 * mcxtshim.c - palloc and the memory contexts of the unit tests and tools: one heap of chunks, each charged to the context it was
 * allocated in until that context is reset.
 */
#include "postgres.h"

#include "common/int.h"
#include "utils/memutils.h"

#include "pgshim.h"

/* The workspaces of the codec contexts (col/compress.c) live as long as the backend's caches: a reset of the test keeps them */
static char codec_context;

MemoryContext
sift_host_codec_context(void)
{
	return (MemoryContext) &codec_context;
}

/* A context: the chunks, child contexts and reset callbacks owned by it, and the bytes it and its children hold */
typedef struct Chunk Chunk;

typedef struct ShimCx
{
	MemoryContextData hdr;
	struct ShimCx *parent,
			   *child,
			   *sibling;
	MemoryContext raw_parent;
	Chunk	   *chunks;
	MemoryContextCallback *reset_cbs;
	size_t		own,
				bytes;
} ShimCx;

#define SHIM_CX_BLOCK 1024

/* Contexts live in blocks the shim owns and are reused after a delete */
typedef struct ShimCxBlock
{
	struct ShimCxBlock *next;
	ShimCx		cx[SHIM_CX_BLOCK];
} ShimCxBlock;

struct Chunk
{
	struct Chunk *prev,
			   *next;
	struct Chunk **cx_prev,
			   *cx_next;
	size_t		size;
	size_t		space;
	size_t		off;			/* of the chunk header from the block (aligned allocations) */
	ShimCx	   *cx;
	bool		kept;
};

static Chunk arena = {.prev = &arena, .next = &arena};
static Chunk kept = {.prev = &kept, .next = &kept};	/* the chunks pgshim_keep made permanent, never freed at a reset */
static MemoryContextCallback *reset_cbs;
static size_t live;
static size_t arena_live;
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
	memset(&x->hdr, 0, sizeof(x->hdr));
	x->parent = shim_cx(parent);
	x->raw_parent = parent;
	x->child = NULL;
	x->chunks = NULL;
	x->reset_cbs = NULL;
	x->own = x->bytes = 0;
	x->sibling = x->parent != NULL ? x->parent->child : NULL;
	x->hdr.parent = parent;
	x->hdr.firstchild = NULL;
	x->hdr.nextchild = (MemoryContext) x->sibling;
	if (x->parent != NULL)
	{
		x->parent->child = x;
		x->parent->hdr.firstchild = (MemoryContext) x;
	}
	return (MemoryContext) x;
}

static void
cx_link(ShimCx *x, Chunk *c)
{
	c->cx = x;
	c->cx_next = x->chunks;
	c->cx_prev = &x->chunks;
	if (x->chunks != NULL)
		x->chunks->cx_prev = &c->cx_next;
	x->chunks = c;
}

static void
cx_unlink(Chunk *c)
{
	if (c->cx_prev == NULL)
		return;
	*c->cx_prev = c->cx_next;
	if (c->cx_next != NULL)
		c->cx_next->cx_prev = c->cx_prev;
	c->cx_prev = NULL;
	c->cx_next = NULL;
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
	c->cx_prev = NULL;
	c->cx_next = NULL;
	c->kept = false;
	if (c->cx != NULL)
	{
		cx_link(c->cx, c);
		cx_charge(c->cx, size);
	}
	c->next = arena.next;
	c->prev = &arena;
	arena.next->prev = c;
	arena.next = c;
	live += size;
	arena_live += size;
	peak_live = Max(peak_live, live);
	if (flags & MCXT_ALLOC_ZERO)
		memset(c + 1, 0, size);
	return c + 1;
}

static void
chunk_free(void *p)
{
	Chunk	   *c = (Chunk *) p - 1;

	c->prev->next = c->next;
	c->next->prev = c->prev;
	live -= c->size;
	if (!c->kept)
		arena_live -= c->size;
	if (c->cx != NULL)
	{
		cx_unlink(c);
		cx_charge(c->cx, -(ssize_t) c->size);
	}
	free((uint8 *) p - c->off);
}

void
pgshim_keep(void)
{
	reset_cbs = NULL;
	for (ShimCxBlock *b = cx_blocks; b != NULL; b = b->next)
		for (int i = 0; i < SHIM_CX_BLOCK; i++)
			b->cx[i].reset_cbs = NULL;
	if (arena.next == &arena)
		return;
	for (Chunk *c = arena.next; c != &arena; c = c->next)
		c->kept = true;
	arena_live = 0;
	arena.next->prev = kept.prev;
	kept.prev->next = arena.next;
	arena.prev->next = &kept;
	kept.prev = arena.prev;
	arena.next = arena.prev = &arena;
}

size_t
pgshim_live_bytes(void)
{
	return arena_live;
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
	for (ShimCxBlock *b = cx_blocks; b != NULL; b = b->next)
		for (int i = 0; i < SHIM_CX_BLOCK; i++)
			while (b->cx[i].reset_cbs != NULL)
			{
				MemoryContextCallback *cb = b->cx[i].reset_cbs;

				b->cx[i].reset_cbs = cb->next;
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
	if (!k->kept)
	{
		k->kept = true;
		arena_live -= k->size;
	}
	return p;
}

void *
MemoryContextAlloc(MemoryContext c, Size n)
{
	return chunk_alloc(c, n, 16, 0);
}

__attribute__((weak)) char *
MemoryContextStrdup(MemoryContext c, const char *s)
{
	return strcpy(MemoryContextAlloc(c, strlen(s) + 1), s);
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

__attribute__((weak)) MemoryContext
GetMemoryChunkContext(void *p)
{
	const Chunk *c = (Chunk *) p - 1;

	return c->cx != NULL ? (MemoryContext) c->cx : CurrentMemoryContext;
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

__attribute__((weak)) MemoryContext
MemoryContextGetParent(MemoryContext c)
{
	const ShimCx *x = shim_cx(c);

	return x != NULL ? x->raw_parent : c;
}

static void
cx_call_reset_cbs(ShimCx *x)
{
	while (x->reset_cbs != NULL)
	{
		MemoryContextCallback *cb = x->reset_cbs;

		x->reset_cbs = cb->next;
		cb->func(cb->arg);
	}
}

static void
cx_free_chunks(ShimCx *x)
{
	while (x->chunks != NULL)
		chunk_free(x->chunks + 1);
}

static void
cx_delete_tree(ShimCx *x)
{
	while (x->child != NULL)
	{
		ShimCx	   *c = x->child;

		x->child = c->sibling;
		x->hdr.firstchild = (MemoryContext) x->child;
		cx_delete_tree(c);
	}
	cx_call_reset_cbs(x);
	cx_free_chunks(x);
	x->parent = NULL;
	x->raw_parent = NULL;
	x->hdr.parent = NULL;
	x->hdr.firstchild = NULL;
	x->hdr.nextchild = NULL;
	x->own = x->bytes = 0;
	x->sibling = cx_free;
	cx_free = x;
}

void
MemoryContextDelete(MemoryContext c)
{
	ShimCx	   *x = shim_cx(c);

	if (x == NULL)
		return;
	if (x->parent != NULL)
	{
		ShimCx	  **p = &x->parent->child;

		while (*p != x)
			p = &(*p)->sibling;
		*p = x->sibling;
		x->parent->hdr.firstchild = (MemoryContext) x->parent->child;
		for (ShimCx *it = x->parent->child; it != NULL; it = it->sibling)
			it->hdr.nextchild = (MemoryContext) it->sibling;
	}
	cx_delete_tree(x);
}

void
MemoryContextReset(MemoryContext c)
{
	ShimCx	   *x = shim_cx(c);

	if (x == NULL)
		return;
	while (x->child != NULL)
	{
		ShimCx	   *ch = x->child;

		x->child = ch->sibling;
		x->hdr.firstchild = (MemoryContext) x->child;
		cx_delete_tree(ch);
	}
	cx_call_reset_cbs(x);
	cx_free_chunks(x);
}

__attribute__((weak)) void
MemoryContextSetParent(MemoryContext context, MemoryContext new_parent)
{
	ShimCx	   *x = shim_cx(context);
	ShimCx	   *np = shim_cx(new_parent);

	if (x == NULL)
		return;
	if (x->parent != NULL)
	{
		ShimCx	  **p = &x->parent->child;

		while (*p != NULL && *p != x)
			p = &(*p)->sibling;
		if (*p == x)
			*p = x->sibling;
		x->parent->hdr.firstchild = (MemoryContext) x->parent->child;
		for (ShimCx *it = x->parent->child; it != NULL; it = it->sibling)
			it->hdr.nextchild = (MemoryContext) it->sibling;
	}
	x->parent = np;
	x->raw_parent = new_parent;
	x->hdr.parent = new_parent;
	x->sibling = np != NULL ? np->child : NULL;
	x->hdr.nextchild = (MemoryContext) x->sibling;
	if (np != NULL)
	{
		np->child = x;
		np->hdr.firstchild = (MemoryContext) x;
	}
}

__attribute__((weak)) bool
MemoryContextIsEmpty(MemoryContext context)
{
	const ShimCx *x = shim_cx(context);

	if (x == NULL)
		return false;
	return x->chunks == NULL && x->child == NULL;
}

__attribute__((weak)) void
MemoryContextRegisterResetCallback(MemoryContext context, MemoryContextCallback *cb)
{
	ShimCx	   *x = shim_cx(context);

	if (x != NULL)
	{
		cb->next = x->reset_cbs;
		x->reset_cbs = cb;
	}
	else
	{
		cb->next = reset_cbs;
		reset_cbs = cb;
	}
}
