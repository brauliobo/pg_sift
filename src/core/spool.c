/*
 * core/spool.c - a byte spool in memory within its share of maintenance_work_mem, the bytes beyond it in a temporary file (core/spool.h)
 */
#include "core/host.h"

#include "core/memtrack.h"
#include "core/spool.h"

#define SPOOL_FIRST_BYTES	4096
#define SPOOL_POOL_FIRST_BYTES	256
#define SPOOL_SHARES		32
#define SPOOL_BLOCK_BYTES	8192

typedef struct SpoolBlock
{
	Size		next;
	char		data[SPOOL_BLOCK_BYTES - sizeof(Size)];
} SpoolBlock;

struct SiftSpool
{
	MemoryContext mcxt;
	BufFile    *file;
	char	   *buf;
	Size		cap;
	Size		max;
	Size		resident_blocks;
	uint64		pos;
	SiftSpoolRef ref;
	SiftSpoolArena *arena;
	SiftSpoolPool *pool;
	FileSet    *fs;
	bool		owned;
	char	   *name;
	Size		block;
};

Size
sift_spool_arena_size(Size budget)
{
	return add_size(offsetof(SiftSpoolArena, data), budget / SPOOL_BLOCK_BYTES * SPOOL_BLOCK_BYTES);
}

void
sift_spool_arena_init(SiftSpoolArena *arena, Size budget)
{
	SpinLockInit(&arena->lock);
	arena->next = arena->free = 0;
	pg_atomic_init_u64(&arena->live, 0);
	arena->nblocks = budget / SPOOL_BLOCK_BYTES;
}

Size
sift_spool_arena_used(SiftSpoolArena *arena)
{
	return (Size) pg_atomic_read_u64(&arena->live);
}

Size
sift_spool_arena_free(SiftSpoolArena *arena)
{
	return arena->nblocks * SPOOL_BLOCK_BYTES - sift_spool_arena_used(arena);
}

SiftSpool *
sift_spool_budget(Size budget)
{
	SiftSpool  *sp = palloc0(sizeof(SiftSpool));

	sp->mcxt = CurrentMemoryContext;
	sp->max = Min(budget, MaxAllocSize);
	return sp;
}

SiftSpool *
sift_spool_pool(SiftSpoolPool *pool)
{
	SiftSpool  *sp = sift_spool_budget(pool->budget);

	sp->pool = pool;
	return sp;
}

SiftSpool *
sift_spool_begin(void)
{
	return sift_spool_budget(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / SPOOL_SHARES);
}

SiftSpool *
sift_spool_shared(SiftSpoolArena *arena, FileSet *fs, const char *name)
{
	SiftSpool  *sp = sift_spool_budget(0);

	sp->arena = arena;
	sp->resident_blocks = SIZE_MAX;
	sp->fs = fs;
	sp->name = name ? pstrdup(name) : NULL;
	sp->owned = true;
	return sp;
}

SiftSpool *
sift_spool_open(SiftSpoolArena *arena, FileSet *fs, const char *name, SiftSpoolRef ref)
{
	SiftSpool  *sp = sift_spool_budget(0);

	sp->arena = arena;
	sp->ref = ref;
	sp->block = ref.first;
	if (ref.mem < ref.len)
		sp->file = BufFileOpenFileSet(fs, name, O_RDONLY, false);
	return sp;
}

static SpoolBlock *
spool_block(SiftSpoolArena *arena, Size block)
{
	return (SpoolBlock *) (arena->data + (block - 1) * SPOOL_BLOCK_BYTES);
}

static void
arena_release(SiftSpoolArena *arena, Size first)
{
	Size		last = first;
	uint64		n = 1;

	while (spool_block(arena, last)->next)
	{
		last = spool_block(arena, last)->next;
		n++;
	}
	SpinLockAcquire(&arena->lock);
	spool_block(arena, last)->next = arena->free;
	arena->free = first;
	pg_atomic_fetch_add_u64(&arena->live, (uint64) 0 - n * SPOOL_BLOCK_BYTES);
	SpinLockRelease(&arena->lock);
}

static Size
arena_take(SiftSpoolArena *arena)
{
	Size		block;

	SpinLockAcquire(&arena->lock);
	block = arena->free;
	if (block)
		arena->free = spool_block(arena, block)->next;
	else if (arena->next < arena->nblocks)
		block = ++arena->next;
	if (block)
		pg_atomic_fetch_add_u64(&arena->live, SPOOL_BLOCK_BYTES);
	SpinLockRelease(&arena->lock);
	return block;
}

SiftSpoolRef
sift_spool_export(SiftSpool *sp)
{
	SiftSpoolRef ref = sp->ref;

	if (sp->file)
		BufFileExportFileSet(sp->file);
	sp->owned = false;
	sift_spool_close(sp);
	return ref;
}

void
sift_spool_delete(SiftSpoolArena *arena, FileSet *fs, const char *name, SiftSpoolRef ref)
{
	if (ref.mem < ref.len)
		BufFileDeleteFileSet(fs, name, false);
	if (ref.first)
		arena_release(arena, ref.first);
}

Size
sift_spool_resident(SiftSpoolRef ref)
{
	return ((ref.mem + sizeof(((SpoolBlock *) 0)->data) - 1) / sizeof(((SpoolBlock *) 0)->data)) * SPOOL_BLOCK_BYTES;
}

void
sift_spool_limit_resident(SiftSpool *sp, Size bytes)
{
	sp->resident_blocks = bytes / SPOOL_BLOCK_BYTES;
}

static Size
shared_write(SiftSpool *sp, const char *data, Size len)
{
	Size		written = 0;

	while (written < len)
	{
		Size		off = sp->ref.mem % sizeof(((SpoolBlock *) 0)->data);
		Size		n = Min(len - written, sizeof(((SpoolBlock *) 0)->data) - off);

		if (off == 0)
		{
			if (sp->ref.mem / sizeof(((SpoolBlock *) 0)->data) >= sp->resident_blocks)
				break;
			Size next = arena_take(sp->arena);

			if (next == 0)
				break;
			if (sp->block)
				spool_block(sp->arena, sp->block)->next = next;
			else
				sp->ref.first = next;
			sp->block = next;
			spool_block(sp->arena, next)->next = 0;
		}
		memcpy(spool_block(sp->arena, sp->block)->data + off, data + written, n);
		sp->ref.mem += n;
		written += n;
	}
	return written;
}

static Size
spool_limit(const SiftSpool *sp)
{
	return sp->pool ? Min(sp->max, sp->cap + (sp->pool->budget > sp->pool->used ? sp->pool->budget - sp->pool->used : 0)) : sp->max;
}

static void
free_buffer(SiftSpool *sp)
{
	if (sp->pool)
		sp->pool->used -= sp->cap;
	pfree(sp->buf);
	sp->buf = NULL;
	sp->cap = 0;
}

static void
spill(SiftSpool *sp)
{
	MemoryContext old = MemoryContextSwitchTo(sp->mcxt);

	sp->file = sp->fs ? BufFileCreateFileSet(sp->fs, sp->name) : BufFileCreateTemp(false);
	MemoryContextSwitchTo(old);
}

static void
grow(SiftSpool *sp, uint64 need)
{
	Size		cap = Max(sp->cap, sp->pool ? SPOOL_POOL_FIRST_BYTES : SPOOL_FIRST_BYTES);

	while (cap < need)
		cap *= 2;
	cap = Min(cap, spool_limit(sp));
	sp->buf = sp->buf ? repalloc(sp->buf, cap) : MemoryContextAlloc(sp->mcxt, cap);
	if (sp->pool)
		sp->pool->used += cap - sp->cap;
	sp->cap = cap;
}

/* What of data fits the spool's share of memory after the bytes it holds */
static Size
local_write(SiftSpool *sp, const char *data, Size len)
{
	Size		limit = spool_limit(sp);
	Size		n = limit > sp->ref.mem ? Min(len, limit - sp->ref.mem) : 0;

	if (n == 0)
		return 0;
	if (sp->ref.mem + n > sp->cap)
		grow(sp, sp->ref.mem + n);
	memcpy(sp->buf + sp->ref.mem, data, n);
	sp->ref.mem += n;
	return n;
}

/* The bytes go to memory while the spool's share holds them, the rest to a file: what overflows is written once, what fit never */
void
sift_spool_write(SiftSpool *sp, const void *data, Size len)
{
	Size		mem = 0;

	if (len == 0)
		return;
	if (!sp->file)
		mem = sp->arena ? shared_write(sp, data, len) : local_write(sp, data, len);
	if (mem < len)
	{
		if (!sp->file)
			spill(sp);
		BufFileWrite(sp->file, (const char *) data + mem, len - mem);
	}
	sp->ref.len += len;
}

uint64
sift_spool_len(const SiftSpool *sp)
{
	return sp->ref.len;
}

uint64
sift_spool_temp_bytes(const SiftSpool *sp)
{
	return sp->ref.len - sp->ref.mem;
}

bool
sift_spool_spilled(const SiftSpool *sp)
{
	return sp->file != NULL;
}

void
sift_spool_rewind(SiftSpool *sp)
{
	sp->pos = 0;
	sp->block = sp->ref.first;
	if (sp->file)
		SIFT_INVARIANT(BufFileSeek(sp->file, 0, 0, SEEK_SET) == 0, "sift: could not rewind a spool");
}

static void
spool_read(SiftSpool *sp, char *dst, Size len)
{
	Size		read = 0;

	SIFT_INVARIANT(sp->pos + len <= sp->ref.len, "sift: a spool of %llu bytes read to %llu",
				   (unsigned long long) sp->ref.len, (unsigned long long) (sp->pos + len));
	if (sp->buf && sp->pos < sp->ref.mem)
	{
		read = Min(len, sp->ref.mem - sp->pos);
		if (dst)
			memcpy(dst, sp->buf + sp->pos, read);
		sp->pos += read;
	}
	while (read < len && sp->pos < sp->ref.mem)
	{
		SpoolBlock *block = spool_block(sp->arena, sp->block);
		Size		off = sp->pos % sizeof(block->data);
		Size		n = Min(Min(len - read, sp->ref.mem - sp->pos), sizeof(block->data) - off);

		if (dst)
			memcpy(dst + read, block->data + off, n);
		sp->pos += n;
		read += n;
		if (off + n == sizeof(block->data))
			sp->block = block->next;
	}
	if (read == len)
		return;
	if (dst)
		BufFileReadExact(sp->file, dst + read, len - read);
	else
		SIFT_INVARIANT(BufFileSeek(sp->file, 0, len - read, SEEK_CUR) == 0, "sift: could not skip spool bytes");
	sp->pos += len - read;
}

void
sift_spool_read(SiftSpool *sp, void *dst, Size len)
{
	spool_read(sp, dst, len);
}

void
sift_spool_skip(SiftSpool *sp, Size len)
{
	spool_read(sp, NULL, len);
}

void
sift_spool_seek(SiftSpool *sp, uint64 pos)
{
	SIFT_INVARIANT(pos <= sp->ref.len, "sift: a spool of %llu bytes sought to %llu",
				   (unsigned long long) sp->ref.len, (unsigned long long) pos);
	if (pos == sp->pos)
		return;
	if (sp->file && pos >= sp->ref.mem)
	{
		SIFT_INVARIANT(BufFileSeek(sp->file, 0, (pgoff_t) (pos - sp->ref.mem), SEEK_SET) == 0,
					   "sift: could not seek spool bytes");
		sp->block = 0;
		sp->pos = pos;
		return;
	}
	if (pos < sp->pos)
		sift_spool_rewind(sp);
	sift_spool_skip(sp, pos - sp->pos);
}

void
sift_spool_close(SiftSpool *sp)
{
	if (sp->owned && sp->ref.first)
		arena_release(sp->arena, sp->ref.first);
	if (sp->file)
		BufFileClose(sp->file);
	if (sp->buf)
		free_buffer(sp);
	if (sp->name)
		pfree(sp->name);
	pfree(sp);
}
