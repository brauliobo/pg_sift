/*
 * core/par/radix.c - the partition streams of core/par/radix.h.
 */
#include "core/par/radix.h"
#include "core/cpu.h"

#if defined(__x86_64__)
#include <immintrin.h>
#endif

void
sift_radix_init(SiftRadixOut *o, SiftArena *a)
{
	memset(o, 0, sizeof(*o));
	o->arena = a;
	o->block_max = (uint32) Min(SIFT_RADIX_BLOCK_MAX, Max(SIFT_RADIX_BLOCK_FIRST, a->cap / (SIFT_RADIX_PARTS * 8)));
}

/* len bytes at the end of the stream of p, in a block of the arena (a new one when the tail has no room) */
static void *
stream_reserve(SiftRadixOut *o, uint32 p, uint32 len)
{
	SiftRadixStream *st = &o->st[p];
	SiftRadixBlock *b = st->tail;

	if (b == NULL || b->cap - b->used < len)
	{
		const uint32 cap = Max(len, b == NULL ? SIFT_RADIX_BLOCK_FIRST : Min(o->block_max, b->cap * 2));
		SiftRadixBlock *nb = sift_arena_alloc(o->arena, sizeof(SiftRadixBlock) + cap, SIFT_ARENA_ALIGN);

		if (nb == NULL)
			return NULL;
		nb->next = NULL;
		nb->used = 0;
		nb->cap = cap;
		if (b == NULL)
			st->head = nb;
		else
			b->next = nb;
		st->tail = b = nb;
	}
	b->used += len;
	return (uint8 *) (b + 1) + b->used - len;
}

/* A full line of a stream, past the caches where the host has the instruction: the threads of phase 2 read it from other cores, long after it was written */
typedef struct SiftRadixOps
{
	void		(*line_copy) (void *dst, const void *src);
	void		(*publish) (void);
} SiftRadixOps;

static void
line_copy_scalar(void *dst, const void *src)
{
	memcpy(dst, src, SIFT_RADIX_LINE);
}

static void
publish_scalar(void)
{
}

static const SiftRadixOps radix_ops_scalar = {
	.line_copy = line_copy_scalar,
	.publish = publish_scalar,
};

#if defined(__x86_64__)
static void
line_copy_sse2(void *dst, const void *src)
{
	if (((uintptr_t) dst & 15) == 0)
	{
		for (int i = 0; i < SIFT_RADIX_LINE / 16; i++)
			_mm_stream_si128((__m128i *) dst + i, _mm_loadu_si128((const __m128i *) src + i));
		return;
	}
	memcpy(dst, src, SIFT_RADIX_LINE);
}

static SIFT_TARGET_AVX2 void
line_copy_avx2(void *dst, const void *src)
{
	if (((uintptr_t) dst & 31) == 0)
	{
		for (int i = 0; i < SIFT_RADIX_LINE / 32; i++)
			_mm256_stream_si256((__m256i *) dst + i, _mm256_loadu_si256((const __m256i *) src + i));
		return;
	}
	line_copy_sse2(dst, src);
}

static void
publish_x86(void)
{
	_mm_sfence();
}

static const SiftRadixOps radix_ops_sse2 = {
	.line_copy = line_copy_sse2,
	.publish = publish_x86,
};

static const SiftRadixOps radix_ops_avx2 = {
	.line_copy = line_copy_avx2,
	.publish = publish_x86,
};
#endif

static const SiftRadixOps *radix_ops = &radix_ops_scalar;

static void
radix_rebind(const SiftCpu *cpu)
{
#if defined(__x86_64__)
	if (cpu->active == SIFT_SIMD_SCALAR)
		radix_ops = &radix_ops_scalar;
	else if (cpu->active >= SIFT_SIMD_AVX2 && (cpu->flags & SIFT_CPU_AVX2))
		radix_ops = &radix_ops_avx2;
	else
		radix_ops = &radix_ops_sse2;
#else
	(void) cpu;
	radix_ops = &radix_ops_scalar;
#endif
}

void
sift_radix_simd_init(void)
{
	static bool done;

	if (done)
		return;
	done = true;
	sift_cpu_register(radix_rebind);
}

static inline void
line_copy(void *dst, const void *src)
{
	radix_ops->line_copy(dst, src);
}

void
sift_radix_publish(void)
{
	radix_ops->publish();
}

void *
sift_radix_reserve_flush(SiftRadixOut *o, uint32 p, uint32 len)
{
	const uint32 fill = o->fill[p];
	void	   *dst;

	if (fill > 0)
	{
		dst = stream_reserve(o, p, fill);
		if (dst == NULL)
			return NULL;
		if (fill == SIFT_RADIX_LINE)
			line_copy(dst, o->line[p]);
		else
			memcpy(dst, o->line[p], fill);
		o->fill[p] = 0;
	}
	if (len > SIFT_RADIX_LINE)
	{
		dst = stream_reserve(o, p, len);
		o->st[p].nrec += dst != NULL;
		return dst;
	}
	o->fill[p] = len;
	o->st[p].nrec++;
	return o->line[p];
}

bool
sift_radix_scan(const SiftRadixOut *o, uint32 p, SiftRadixChunkFn fn, void *arg)
{
	for (const SiftRadixBlock *b = o->st[p].head; b != NULL; b = b->next)
		if (b->used > 0 && !fn(arg, (const uint8 *) (b + 1), b->used))
			return false;
	return o->fill[p] == 0 || fn(arg, o->line[p], o->fill[p]);
}

void
sift_radix_mark(const SiftRadixOut *o, SiftRadixMark *m)
{
	m->arena = sift_arena_mark(o->arena);
	for (uint32 p = 0; p < SIFT_RADIX_PARTS; p++)
	{
		m->tail[p] = o->st[p].tail;
		m->used[p] = m->tail[p] != NULL ? m->tail[p]->used : 0;
		m->nrec[p] = o->st[p].nrec;
	}
	memcpy(m->fill, o->fill, sizeof(m->fill));
	memcpy(m->line, o->line, sizeof(m->line));
}

void
sift_radix_rewind(SiftRadixOut *o, const SiftRadixMark *m)
{
	for (uint32 p = 0; p < SIFT_RADIX_PARTS; p++)
	{
		SiftRadixStream *st = &o->st[p];

		st->tail = m->tail[p];
		if (st->tail == NULL)
			st->head = NULL;
		else
		{
			st->tail->next = NULL;
			st->tail->used = m->used[p];
		}
		st->nrec = m->nrec[p];
	}
	memcpy(o->fill, m->fill, sizeof(o->fill));
	memcpy(o->line, m->line, sizeof(o->line));
	sift_arena_rewind(o->arena, m->arena);
}
