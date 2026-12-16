/*
 * agg/distinct/fused_spill.c - partitioned incremental spill for fused COUNT(DISTINCT) arms.
 */
#include "postgres.h"

#include "miscadmin.h"
#include "utils/memutils.h"

#include "agg/distinct/fused_spill.h"
#include "agg/order/bsort.h"
#include "agg/spill.h"
#include "core/hash.h"
#include "core/memtrack.h"

#define FS_MIN_BUDGET		(32 * 1024)
#define FS_HT_INIT_CAP		256
#define FS_REC_HDR			(2 * sizeof(uint64))	/* val + mask */
#define FS_SORT_HDR			(2 * sizeof(uint64))	/* group_hash + val (big-endian for bytewise sort) */

typedef struct FusedMergeEntry
{
	uint64		hash;
	uint64		val;
	uint64		mask;
	const uint8 *gkey;			/* NULL when ungrouped; else [plen:u32][prefix] in arena */
	uint32		gkey_len;
	bool		used;
} FusedMergeEntry;

typedef struct FusedArenaChunk
{
	struct FusedArenaChunk *next;
	Size		size;
	Size		used;
	uint8		data[];
} FusedArenaChunk;

struct SiftFusedSpill
{
	MemoryContext cx;
	SiftSpillSet *spill;
	SiftAggBudget *exec_budget;
	uint64		reserved;
	SiftDistinctGroupHash group_hash;
	SiftDistinctKeyEqual equal;
	void	   *equal_arg;
	uint8	   *scratch;
	Size		scratch_cap;
	uint64		spilled_records;
	uint64		spilled_bytes;
	uint64		passes;
	uint64		peak_bytes;
	bool		finished;
};

static uint32
fs_nparts(uint64 budget)
{
	uint32		n = budget <= 64 * 1024 ? 2 : 4;

	while (n < SIFT_SPILL_MAX_PARTS && ((uint64) n * 2 * 8192 + (uint64) Min(n * 2, 4U) * 8200) * 2 <= budget)
		n <<= 1;
	return n;
}

static inline uint64
fs_group_hash(const SiftFusedSpill *fs, const uint8 *gkey, uint32 gkey_len)
{
	if (gkey_len == 0)
		return 0;
	if (fs->group_hash != NULL)
		return fs->group_hash(gkey);
	return hash_bytes_extended(gkey, (int) gkey_len, 0);
}

static inline uint64
fs_pair_hash(const SiftFusedSpill *fs, const uint8 *gkey, uint32 gkey_len, uint64 val)
{
	uint64		h = fs_group_hash(fs, gkey, gkey_len);

	h ^= sift_fmix64(val ^ UINT64CONST(0x9E3779B97F4A7C15));
	return sift_fmix64(h);
}

static void
fs_sync_budget(SiftFusedSpill *fs, uint64 extra)
{
	const uint64 mem = sift_fused_spill_mem_bytes(fs) + extra;

	if (mem > fs->peak_bytes)
		fs->peak_bytes = mem;
	if (fs->exec_budget != NULL)
	{
		if (mem > fs->reserved)
		{
			sift_agg_budget_reserve_force(fs->exec_budget, SIFT_AMEM_SPILL, mem - fs->reserved);
			fs->reserved = mem;
		}
		else if (mem < fs->reserved)
		{
			sift_agg_budget_release(fs->exec_budget, SIFT_AMEM_SPILL, fs->reserved - mem);
			fs->reserved = mem;
		}
	}
}

SiftFusedSpill *
sift_fused_spill_create(MemoryContext cx, uint64 budget,
						SiftAggBudget *exec_budget,
						SiftDistinctGroupHash group_hash,
						SiftDistinctKeyEqual equal,
						void *equal_arg)
{
	SiftFusedSpill *fs = MemoryContextAllocZero(cx, sizeof(SiftFusedSpill));

	fs->cx = cx;
	fs->exec_budget = exec_budget;
	fs->group_hash = group_hash;
	fs->equal = equal;
	fs->equal_arg = equal_arg;
	fs->spill = sift_spill_create(cx, fs_nparts(Max(budget, FS_MIN_BUDGET)));
	fs_sync_budget(fs, 0);
	return fs;
}

static void
fs_ensure_scratch(SiftFusedSpill *fs, Size need)
{
	Size		cap;
	uint8	   *buf;

	if (need <= fs->scratch_cap)
		return;
	cap = Max(need, 256);
	buf = MemoryContextAlloc(fs->cx, cap);
	if (fs->scratch != NULL)
		pfree(fs->scratch);
	fs->scratch = buf;
	fs->scratch_cap = cap;
}

void
sift_fused_spill_put(SiftFusedSpill *fs, const uint8 *gkey, uint32 gkey_len, uint64 val, uint64 mask)
{
	const uint64 h = fs_pair_hash(fs, gkey, gkey_len, val);
	const uint32 part = sift_spill_part_of(h, sift_spill_nparts_of(fs->spill));
	const uint32 rlen = (uint32) FS_REC_HDR + gkey_len;

	if (mask == 0)
		return;
	fs_ensure_scratch(fs, rlen);
	memcpy(fs->scratch, &val, sizeof(val));
	memcpy(fs->scratch + sizeof(val), &mask, sizeof(mask));
	if (gkey_len > 0)
		memcpy(fs->scratch + FS_REC_HDR, gkey, gkey_len);
	sift_spill_put(fs->spill, part, h, fs->scratch, rlen);
	fs_sync_budget(fs, 0);
}

static inline void
put_be64(uint8 *dst, uint64 v)
{
	dst[0] = (uint8) (v >> 56);
	dst[1] = (uint8) (v >> 48);
	dst[2] = (uint8) (v >> 40);
	dst[3] = (uint8) (v >> 32);
	dst[4] = (uint8) (v >> 24);
	dst[5] = (uint8) (v >> 16);
	dst[6] = (uint8) (v >> 8);
	dst[7] = (uint8) v;
}

static inline bool
fs_gkey_equal(const SiftFusedSpill *fs, const uint8 *a, uint32 alen, const uint8 *b, uint32 blen)
{
	if (alen == blen && (alen == 0 || memcmp(a, b, alen) == 0))
		return true;
	return fs->equal != NULL && fs->equal(fs->equal_arg, a, alen, b, blen);
}

static const uint8 *
fs_arena_copy(MemoryContext cx, FusedArenaChunk **head, uint64 *arena_bytes, const uint8 *src, uint32 len)
{
	FusedArenaChunk *c = *head;
	uint8	   *dst;

	if (len == 0)
		return NULL;
	if (c == NULL || c->size - c->used < len)
	{
		const Size	sz = Max((Size) 8192, sizeof(FusedArenaChunk) + len);

		c = MemoryContextAlloc(cx, sz);
		c->size = sz - sizeof(FusedArenaChunk);
		c->used = 0;
		c->next = *head;
		*head = c;
		*arena_bytes += sz;
	}
	dst = c->data + c->used;
	memcpy(dst, src, len);
	c->used += len;
	return dst;
}

static void
fs_emit_entry(SiftFusedSpillEmit emit, void *arg, const uint8 *gkey, uint32 gkey_len, uint64 mask)
{
	if (gkey_len == 0)
		emit(arg, NULL, 0, mask);
	else
	{
		uint32		plen;

		memcpy(&plen, gkey, sizeof(plen));
		emit(arg, gkey + sizeof(plen), plen, mask);
	}
}

typedef struct FsSortGroup
{
	uint8	   *gkey;
	uint32		gkey_len;
	uint64		mask;
} FsSortGroup;

typedef struct FsSortRun
{
	uint8		hdr[FS_SORT_HDR];
	bool		has_hdr;
	FsSortGroup *groups;
	uint32		n;
	uint32		cap;
	MemoryContext cx;
} FsSortRun;

static void
fs_sort_run_flush(FsSortRun *run, MemoryContext outer_cx, SiftFusedSpillEmit emit, void *arg)
{
	MemoryContext prev;

	if (run->n == 0)
		return;
	prev = MemoryContextSwitchTo(outer_cx);
	for (uint32 i = 0; i < run->n; i++)
		fs_emit_entry(emit, arg, run->groups[i].gkey, run->groups[i].gkey_len, run->groups[i].mask);
	MemoryContextSwitchTo(prev);
	MemoryContextReset(run->cx);
	run->n = 0;
}

static void
fs_sort_run_add(const SiftFusedSpill *fs, FsSortRun *run, const uint8 *gkey, uint32 gkey_len, uint64 mask)
{
	for (uint32 i = 0; i < run->n; i++)
		if (fs_gkey_equal(fs, run->groups[i].gkey, run->groups[i].gkey_len, gkey, gkey_len))
		{
			run->groups[i].mask |= mask;
			return;
		}
	if (run->n == run->cap)
	{
		const uint32 cap = Min(run->cap * 2, (uint32) (MaxAllocSize / sizeof(FsSortGroup)));

		if (cap <= run->cap || !AllocSizeIsValid((Size) cap * sizeof(FsSortGroup)))
			ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory")));
		run->groups = repalloc(run->groups, (Size) cap * sizeof(FsSortGroup));
		run->cap = cap;
	}
	run->groups[run->n++] = (FsSortGroup) {
		.gkey = gkey_len > 0 ? memcpy(MemoryContextAlloc(run->cx, gkey_len), gkey, gkey_len) : NULL,
		.gkey_len = gkey_len,
		.mask = mask
	};
}

/* Sort-merge a partition in bounded memory using SiftBlockSort, combining duplicate (group, val) masks via bitwise OR. */
static void
fs_merge_sorted(SiftFusedSpill *fs, uint32 part, uint64 budget, uint8 **buf, uint32 *bufcap,
				SiftFusedSpillEmit emit, void *arg)
{
	MemoryContext pcx = sift_mem_allocset_create(fs->cx, "sift fused spill sort");
	MemoryContext old = MemoryContextSwitchTo(pcx);
	SiftBlockSort *sort = sift_bsort_begin_raw(pcx, Max(budget, FS_MIN_BUDGET), -1, false, true, sift_bsort_bytes_cmp, NULL);
	FsSortRun	run = {.groups = palloc(8 * sizeof(FsSortGroup)), .cap = 8,
					   .cx = sift_mem_allocset_create(pcx, "sift fused sort run")};
	uint64		tag;
	uint32		len;
	const uint8 *rec;
	uint32		rlen;

	sift_spill_rewind(fs->spill, part);
	while (sift_spill_get(fs->spill, part, &tag, buf, bufcap, &len))
	{
		uint64		val,
					mask,
					gh;
		const uint8 *gkey = *buf + FS_REC_HDR;
		const uint32 gkey_len = len - (uint32) FS_REC_HDR;
		const uint32 slen = (uint32) (FS_SORT_HDR + sizeof(uint64)) + gkey_len;

		CHECK_FOR_INTERRUPTS();
		memcpy(&val, *buf, sizeof(val));
		memcpy(&mask, *buf + sizeof(val), sizeof(mask));
		gh = fs_group_hash(fs, gkey, gkey_len);
		fs_ensure_scratch(fs, slen);
		put_be64(fs->scratch, gh);
		put_be64(fs->scratch + sizeof(uint64), val);
		memcpy(fs->scratch + FS_SORT_HDR, &mask, sizeof(mask));
		if (gkey_len > 0)
			memcpy(fs->scratch + FS_SORT_HDR + sizeof(mask), gkey, gkey_len);
		sift_bsort_put_bytes(sort, fs->scratch, slen);
	}
	sift_spill_drop(fs->spill, part);
	sift_bsort_finish(sort);
	while (sift_bsort_next_raw(sort, &rec, &rlen))
	{
		uint64		mask;
		const uint8 *gkey = rec + FS_SORT_HDR + sizeof(uint64);
		const uint32 gkey_len = rlen - (uint32) (FS_SORT_HDR + sizeof(uint64));

		CHECK_FOR_INTERRUPTS();
		memcpy(&mask, rec + FS_SORT_HDR, sizeof(mask));
		if (!run.has_hdr || memcmp(rec, run.hdr, FS_SORT_HDR) != 0)
		{
			fs_sort_run_flush(&run, old, emit, arg);
			memcpy(run.hdr, rec, FS_SORT_HDR);
			run.has_hdr = true;
		}
		fs_sort_run_add(fs, &run, gkey, gkey_len, mask);
	}
	fs_sort_run_flush(&run, old, emit, arg);
	MemoryContextSwitchTo(old);
	fs->spilled_bytes += sift_bsort_spilled_bytes(sort);
	sift_bsort_end(sort);
	MemoryContextDelete(pcx);
	fs->passes++;
}

/* Hash-merge a partition if it fits in budget; returns 0 without dropping the partition if it overflows budget. */
static int
fs_merge_hash(SiftFusedSpill *fs, uint32 part, uint64 budget, uint8 **buf, uint32 *bufcap,
			  SiftFusedSpillEmit emit, void *arg)
{
	MemoryContext pcx = sift_mem_allocset_create(fs->cx, "sift fused spill merge");
	const uint64 lim = Min(budget, (uint64) MaxAllocSize);
	Size		cap = FS_HT_INIT_CAP;
	uint64		nent = 0;
	uint64		arena_bytes = 0;
	FusedArenaChunk *arena = NULL;
	FusedMergeEntry *tab = MemoryContextAllocZero(pcx, cap * sizeof(FusedMergeEntry));
	uint64		tag;
	uint32		len;

	sift_spill_rewind(fs->spill, part);
	while (sift_spill_get(fs->spill, part, &tag, buf, bufcap, &len))
	{
		uint64		val,
					mask;
		const uint8 *gkey = *buf + FS_REC_HDR;
		const uint32 gkey_len = len - (uint32) FS_REC_HDR;
		Size		i;

		CHECK_FOR_INTERRUPTS();
		memcpy(&val, *buf, sizeof(val));
		memcpy(&mask, *buf + sizeof(val), sizeof(mask));
		for (i = tag & (cap - 1); tab[i].used; i = (i + 1) & (cap - 1))
			if (tab[i].hash == tag && tab[i].val == val && fs_gkey_equal(fs, tab[i].gkey, tab[i].gkey_len, gkey, gkey_len))
			{
				tab[i].mask |= mask;
				goto next_rec;
			}
		if ((nent + 1) * 10 > (uint64) cap * 7)
		{
			const Size	ncap = cap * 2;
			const uint64 next_bytes = (uint64) ncap * sizeof(FusedMergeEntry) + arena_bytes;
			FusedMergeEntry *ntab;

			if (next_bytes > lim)
			{
				MemoryContextDelete(pcx);
				return 0;
			}
			ntab = MemoryContextAllocZero(pcx, ncap * sizeof(FusedMergeEntry));
			for (Size k = 0; k < cap; k++)
				if (tab[k].used)
				{
					Size		j = tab[k].hash & (ncap - 1);

					while (ntab[j].used)
						j = (j + 1) & (ncap - 1);
					ntab[j] = tab[k];
				}
			pfree(tab);
			tab = ntab;
			cap = ncap;
			i = tag & (cap - 1);
			while (tab[i].used)
				i = (i + 1) & (cap - 1);
		}
		if ((uint64) cap * sizeof(FusedMergeEntry) + arena_bytes + gkey_len > lim && nent > 0)
		{
			MemoryContextDelete(pcx);
			return 0;
		}
		tab[i] = (FusedMergeEntry) {
			.hash = tag,
			.val = val,
			.mask = mask,
			.gkey = fs_arena_copy(pcx, &arena, &arena_bytes, gkey, gkey_len),
			.gkey_len = gkey_len,
			.used = true
		};
		nent++;
next_rec:
		;
	}
	fs_sync_budget(fs, (uint64) cap * sizeof(FusedMergeEntry) + arena_bytes);
	sift_spill_drop(fs->spill, part);
	for (Size k = 0; k < cap; k++)
		if (tab[k].used)
			fs_emit_entry(emit, arg, tab[k].gkey, tab[k].gkey_len, tab[k].mask);
	MemoryContextDelete(pcx);
	fs_sync_budget(fs, 0);
	fs->passes++;
	return 1;
}

void
sift_fused_spill_finish(SiftFusedSpill *fs, uint64 budget, SiftFusedSpillEmit emit, void *arg)
{
	uint8	   *buf = NULL;
	uint32		bufcap = 0;
	uint32		nparts;

	if (fs->finished)
		return;
	fs->finished = true;
	sift_spill_flush(fs->spill);
	fs_sync_budget(fs, 0);
	nparts = sift_spill_nparts_of(fs->spill);
	fs->spilled_records = sift_spill_total_records(fs->spill);
	fs->spilled_bytes = sift_spill_total_bytes(fs->spill);
	for (uint32 p = 0; p < nparts; p++)
	{
		const uint64 records = sift_spill_part_records(fs->spill, p);
		const uint64 open_bufs = (uint64) (nparts - p) * 8192;
		const uint64 room = budget > open_bufs + FS_MIN_BUDGET ? budget - open_bufs : FS_MIN_BUDGET;

		CHECK_FOR_INTERRUPTS();
		if (records == 0)
			continue;
		if (!fs_merge_hash(fs, p, room, &buf, &bufcap, emit, arg))
			fs_merge_sorted(fs, p, room, &buf, &bufcap, emit, arg);
		fs_sync_budget(fs, 0);
	}
	if (buf != NULL)
		pfree(buf);
	sift_spill_free(fs->spill);
	fs->spill = NULL;
	fs_sync_budget(fs, 0);
}

uint64
sift_fused_spill_mem_bytes(const SiftFusedSpill *fs)
{
	if (fs == NULL)
		return 0;
	return sizeof(*fs) + sift_spill_mem_bytes(fs->spill) + fs->scratch_cap;
}

void
sift_fused_spill_stats(const SiftFusedSpill *fs, uint64 *records, uint64 *bytes, uint64 *passes, uint64 *peak_bytes)
{
	if (fs == NULL)
		return;
	if (records != NULL)
		*records += fs->spilled_records;
	if (bytes != NULL)
		*bytes += fs->spilled_bytes;
	if (passes != NULL)
		*passes += fs->passes;
	if (peak_bytes != NULL && fs->peak_bytes > *peak_bytes)
		*peak_bytes = fs->peak_bytes;
}

void
sift_fused_spill_free(SiftFusedSpill *fs)
{
	if (fs == NULL)
		return;
	if (fs->spill != NULL)
		sift_spill_free(fs->spill);
	if (fs->scratch != NULL)
		pfree(fs->scratch);
	if (fs->exec_budget != NULL && fs->reserved > 0)
		sift_agg_budget_release(fs->exec_budget, SIFT_AMEM_SPILL, fs->reserved);
	pfree(fs);
}
