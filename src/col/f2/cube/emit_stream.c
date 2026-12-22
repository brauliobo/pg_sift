/*
 * col/f2/cube/emit_stream.c - O(1 key) streaming scope summary emitter.
 *
 * Each key's section payloads and descriptor tables stream immediately into dedicated
 * LZ4-backed SiftScopePool buffers so peak RAM stays strictly O(1) with respect to the
 * number of keys and active months. On finish, sections are streamed out in exact
 * sift_emit_object() order and each pool is closed as soon as its section finishes.
 * A MemoryContextCallback guarantees all temporary BufFiles close cleanly on error or cancel.
 */
/* check-memory: allow-allocs sparse keydir and topk block directories hold one entry per 256 keys; all per-key payloads and descriptors stream into bounded SiftScopePool buffers */
#include "core/host.h"
#include "storage/fd.h"

#include "col/compress.h"
#include "col/f2/scope/spill_impl.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/opt_stream.h"
#include "core/memtrack.h"

struct SiftEmitStream
{
	MemoryContext mcxt;
	MemoryContext peak_root;
	uint64	   *peak_bytes;
	MemoryContextCallback reset_cb;
	bool		closed;
	bool		shard_mode;
	bool		in_key;
	uint32		key_l1_first;
	uint32		key_l1_count;

	SiftScopeWrite local_out;
	SiftScopeWrite *out;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	uint32		nsec;
	uint64		l1_start;
	uint64		desc_limit;
	uint64		shared_room;
	bool		sharing_room;
	SiftScopePoolBudget *pool_budget;
	SiftOptWriters *opt;

	bool		wide;
	uint32		nrings;
	bool		has_time;
	bool		has_excl;
	bool		off64;
	bool		l0_off64;
	bool		l1_off64;

	uint32		nkeys;
	SiftScopePool root_pool;
	bool		has_root_pool;
	int64	   *keydir;
	uint32		nkeydir;
	uint32		cap_keydir;
	SiftScopePool l1_desc_pool;
	bool		has_l1_desc_pool;
	SiftScopePool l1_hi_pool;
	bool		has_l1_hi_pool;
	uint32		nnodes;
	SiftScopePool topk_pool;
	bool		has_topk_pool;
	bool		raw_topk;
	SiftScopeWrite topk_wr;
	StringInfoData topk_blk;
	uint32		topk_blk_keys;
	uint64		topk_raw;
	SiftScopeTopKBlock64 *topk_dir;
	uint32		topk_nblks;
	uint32		topk_cap_blks;
	SiftScopePool mm_pool;
	SiftScopeWrite mm_wr;
	bool		has_mm_pool;
	SiftScopePool l2_pool;
	SiftScopeWrite l2_wr;
	bool		has_l2_pool;
	SiftScopePool year_pool;
	SiftScopeWrite year_wr;
	bool		has_year_pool;
	SiftScopePool year_desc_pool;
	bool		has_year_desc_pool;
	uint32		nyears;
	SiftScopePool day_pool;
	SiftScopeWrite day_wr;
	bool		has_day_pool;
	SiftScopePool day_desc_pool;
	bool		has_day_desc_pool;
	uint32		ndays;
	SiftScopePool excl_pool;
	SiftScopeWrite excl_wr;
	bool		has_excl_pool;
	SiftScopePool excl_key_pool;
	bool		has_excl_key_pool;
	SiftScopePool excl_year_pool;
	bool		has_excl_year_pool;
	SiftScopePool excl_month_pool;
	bool		has_excl_month_pool;
	SiftScopePool excl_db_pool;
	bool		has_excl_db_pool;
	uint32		nexcl_keys;
	uint32		nexcl_years;
	uint32		nexcl_months;
	uint32		nexcl_dbs;

	/* Reusable single-key scratch arrays for dayblock_emit.c helpers */
	SiftScopeYearCell *tmp_years;
	uint32		cap_tmp_years;
	SiftScopeDayBlockEntry *tmp_days;
	uint32		cap_tmp_days;
	SiftScopeExclKey *tmp_ekeys;
	uint32		cap_tmp_ekeys;
	SiftScopeYearCell *tmp_eyears;
	uint32		cap_tmp_eyears;
	SiftScopeExclMonthCell *tmp_emonths;
	uint32		cap_tmp_emonths;
	SiftScopeDayBlockEntry *tmp_edbs;
	uint32		cap_tmp_edbs;
};

static void *
stream_grow_huge(MemoryContext mcxt, void *p, uint32 *cap, Size elem_size, uint32 init_cap)
{
	*cap = *cap == 0 ? init_cap : *cap * 2;
	/* check-memory: allow sparse 1/256-key directory follows keys of one summary */
	return p == NULL ? MemoryContextAllocHuge(mcxt, (Size) *cap * elem_size) :
		repalloc_huge(p, (Size) *cap * elem_size);	/* check-memory: allow sparse 1/256-key directory follows keys of one summary */
}

static void close_pool_if(SiftScopePool *p, bool *flag)
{
	if (*flag)
	{
		sift_scpool_close(p);
		*flag = false;
	}
}

#define STREAM_POOLS(X) X(root_pool) X(l1_desc_pool) X(l1_hi_pool) X(topk_pool) X(mm_pool) X(l2_pool) X(year_pool) X(year_desc_pool) X(day_pool) \
	X(day_desc_pool) X(excl_pool) X(excl_key_pool) X(excl_year_pool) X(excl_month_pool) X(excl_db_pool)

static void close_all_pools(SiftEmitStream *st, void (*close_pool) (SiftScopePool *))
{
#define CLOSE_POOL(p) if (st->has_##p) { st->has_##p = false; close_pool(&st->p); }
	STREAM_POOLS(CLOSE_POOL)
#undef CLOSE_POOL
}

/* An inline pool is a StringInfo: it stays under MaxAllocSize / 2 so its doubling never asks past MaxAllocSize, however large the budget */
void
sift_emit_stream_raise_pools(SiftEmitStream *st, uint64 limit)
{
	limit = Min(limit, (uint64) SIFT_MEM_POOL_MAX_INLINE);
#define RAISE_POOL(p) if (st->has_##p && st->p.spill.file == NULL) st->p.limit = Max(st->p.limit, limit);
	STREAM_POOLS(RAISE_POOL)
#undef RAISE_POOL
}

uint64
sift_emit_stream_mem_used(const SiftEmitStream *st)
{
	return (uint64) MemoryContextMemAllocated(st->mcxt, true);
}

static uint64 stream_pool_share_limit(uint64 cap, uint64 avail)
{
	const uint64 lim_cap = (uint64) SIFT_MEM_POOL_MAX_INLINE;
	const uint64 base = Max(cap, (uint64) 1024);
	uint64		half_lim,
				max_m;

	if (base > lim_cap || avail >= (lim_cap + 1) + (lim_cap + 1) / 2 - Min(cap, lim_cap + 1))
		return lim_cap;
	half_lim = (avail + cap) / 3;
	if (half_lim < base)
		return base - 1;
	max_m = UINT64CONST(2) << (63 - __builtin_clzll(half_lim));
	return Min(max_m - 1, lim_cap);
}

static void stream_share_room(SiftEmitStream *st)
{
	const uint64 used = sift_emit_stream_mem_used(st);
	const uint64 avail = st->shared_room > used ? st->shared_room - used : 0;

#define SHARE_POOL(p) if (st->has_##p && st->p.spill.file == NULL) \
	st->p.limit = stream_pool_share_limit((uint64) st->p.bytes.maxlen, avail);
	STREAM_POOLS(SHARE_POOL)
#undef SHARE_POOL
}

void sift_emit_stream_set_budget(SiftEmitStream *st, SiftScopePoolBudget *budget)
{
	st->pool_budget = budget;
#define ATTACH_POOL(p) if (st->has_##p) { if (budget != NULL && st->p.spill.file == NULL) st->p.spill.blk = SIFT_SCOPE_SPILL_BLK; sift_scpool_attach_budget(&st->p, budget); }
	STREAM_POOLS(ATTACH_POOL)
#undef ATTACH_POOL
	if (st->opt != NULL) sift_opt_writers_set_budget(st->opt, budget);
}
void sift_emit_stream_share_room(SiftEmitStream *st, uint64 room)
{
	st->shared_room = room;
	st->sharing_room = true;
	stream_share_room(st);
}

static void free_if(void **p)
{
	if (*p != NULL)
	{
		pfree(*p);
		*p = NULL;
	}
}

static void free_tmp_arrays(SiftEmitStream *st)
{
	free_if((void **) &st->tmp_years);
	free_if((void **) &st->tmp_days);
	free_if((void **) &st->tmp_ekeys);
	free_if((void **) &st->tmp_eyears);
	free_if((void **) &st->tmp_emonths);
	free_if((void **) &st->tmp_edbs);
}

static void free_all_arrays(SiftEmitStream *st)
{
	free_if((void **) &st->keydir);
	if (st->topk_blk.data != NULL)
	{
		pfree(st->topk_blk.data);
		st->topk_blk = (StringInfoData) {0};
	}
	free_if((void **) &st->topk_dir);
	free_tmp_arrays(st);
}

static void
emit_stream_reset_cb(void *arg)
{
	SiftEmitStream *st = arg;

	if (st->closed)
		return;
	st->closed = true;
	close_all_pools(st, sift_scpool_close_unwind);
	if (st->opt != NULL) sift_opt_writers_close(st->opt, true);
}
static void stream_close(SiftEmitStream *st, void (*close_pool) (SiftScopePool *))
{
	if (st == NULL || st->closed)
		return;
	free_all_arrays(st);
	close_all_pools(st, close_pool);
	if (st->opt != NULL) sift_opt_writers_close(st->opt, close_pool == sift_scpool_close_unwind);
	st->closed = true;
	MemoryContextDelete(st->mcxt);
}

static void init_pool(SiftScopePool *p, SiftScopeWrite *wr, bool *flag, MemoryContext mcxt, uint64 limit)
{
	sift_scpool_init(p, mcxt, limit);
	if (wr != NULL)
		*wr = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = p};
	*flag = true;
}

void
sift_scpool_stream_and_close(SiftScopeWrite *out, SiftScopePool *p)
{
	if (p->nrefs > 0)
		sift_scope_stream_range(out, &(SiftScopeSection) {.len = p->len,.read = sift_scpool_read,.arg = p}, 0, p->len);
	else if (p->spill.file == NULL)
	{
		if (p->len > 0)
			sift_scope_write(out, p->bytes.data, p->len);
	}
	else
	{
		SiftScopeSpill *spill = &p->spill;
		char	   *raw = palloc(spill->blk);
		char	   *compressed = NULL;
		Size		capacity = 0;

		if (spill->nblks > 0)
			sift_scope_spill_seek(spill, 0);
		for (uint32 b = 0; b < spill->nblks; b++)
		{
			const uint32 len = (uint32) Min((uint64) spill->blk, spill->raw_len - (uint64) b * spill->blk);

			CHECK_FOR_INTERRUPTS();
			sift_scope_spill_read_block(spill, b, len, raw, &compressed, &capacity);
			sift_scope_write(out, raw, len);
		}
		if (spill->wlen > 0)
			sift_scope_write(out, spill->wbuf, spill->wlen);
		if (compressed != NULL)
			pfree(compressed);
		pfree(raw);
	}
	sift_scpool_close(p);
}

static void stream_and_close_pool(SiftScopeWrite *out, SiftScopePool *p, bool *flag)
{
	if (!*flag)
		return;
	sift_scpool_stream_and_close(out, p);
	*flag = false;
}

static SiftEmitStream *
emit_stream_alloc_init(MemoryContext parent, MemoryContext caller, bool wide, uint32 nrings,
					   bool has_time, bool has_excl, bool shard_mode, bool use_opt, uint64 pool_limit)
{
	MemoryContext mcxt = sift_mem_allocset_exact_create(parent, "scope emit stream");
	SiftEmitStream *st;
	uint64		pay_limit;
	uint64		desc_limit;

	MemoryContextSwitchTo(mcxt);
	st = palloc0(sizeof(*st));
	if (temp_file_limit == 0)
		pay_limit = desc_limit = pool_limit > 0 ? Min(pool_limit, (uint64) (MaxAllocSize / 2) - 1) : SIFT_EMIT_STREAM_POOL_CAP;
	else
		pay_limit = desc_limit = pool_limit > 0 ? Min(pool_limit, SIFT_EMIT_STREAM_POOL_CAP) : SIFT_EMIT_STREAM_POOL_CAP;

	st->mcxt = mcxt;
	st->desc_limit = desc_limit;
	st->shard_mode = shard_mode;
	st->reset_cb.func = emit_stream_reset_cb;
	st->reset_cb.arg = st;
	MemoryContextRegisterResetCallback(mcxt, &st->reset_cb);

	st->wide = wide;
	st->nrings = nrings;
	st->has_time = has_time;
	st->has_excl = has_excl;

	init_pool(&st->root_pool, NULL, &st->has_root_pool, mcxt, desc_limit);
	init_pool(&st->l1_desc_pool, NULL, &st->has_l1_desc_pool, mcxt, desc_limit);
	init_pool(&st->topk_pool, &st->topk_wr, &st->has_topk_pool, mcxt, pay_limit);
	init_pool(&st->mm_pool, &st->mm_wr, &st->has_mm_pool, mcxt, pay_limit);
	init_pool(&st->l2_pool, &st->l2_wr, &st->has_l2_pool, mcxt, pay_limit);
	if (st->has_time)
	{
		init_pool(&st->year_pool, &st->year_wr, &st->has_year_pool, mcxt, pay_limit);
		init_pool(&st->year_desc_pool, NULL, &st->has_year_desc_pool, mcxt, desc_limit);
		init_pool(&st->day_pool, &st->day_wr, &st->has_day_pool, mcxt, pay_limit);
		init_pool(&st->day_desc_pool, NULL, &st->has_day_desc_pool, mcxt, desc_limit);
	}
	if (st->has_excl)
	{
		init_pool(&st->excl_pool, &st->excl_wr, &st->has_excl_pool, mcxt, pay_limit);
		init_pool(&st->excl_key_pool, NULL, &st->has_excl_key_pool, mcxt, desc_limit);
		init_pool(&st->excl_year_pool, NULL, &st->has_excl_year_pool, mcxt, desc_limit);
		init_pool(&st->excl_month_pool, NULL, &st->has_excl_month_pool, mcxt, desc_limit);
		init_pool(&st->excl_db_pool, NULL, &st->has_excl_db_pool, mcxt, desc_limit);
	}
	initStringInfo(&st->topk_blk);
	if (!shard_mode && use_opt) { st->opt = palloc0(sizeof(*st->opt)); sift_opt_writers_init(st->opt, mcxt, pay_limit, NULL); }
	return st;
}
SiftOptWriters *sift_emit_stream_opt(SiftEmitStream *st) { return st != NULL ? st->opt : NULL; }
bool sift_emit_stream_is_shard(const SiftEmitStream *st) { return st != NULL && st->shard_mode; }
void sift_emit_stream_set_opt(SiftEmitStream *st, SiftOptWriters *opt) { if (st != NULL) st->opt = opt; }
SiftEmitStream *
sift_emit_stream_begin(StringInfo flat, SiftScopeWrite *stream, const SiftEmit *em, uint64 pool_limit, MemoryContext parent)
{
	MemoryContext caller = CurrentMemoryContext;
	const bool	use_opt = !em->legacy_f2 && !em->no_opt_streams && (em->ndims_meta > 0 || em->nrollups_meta > 0 || (em->hdr.flags & SIFT_SMETA_DSETS) != 0);
	SiftEmitStream *st = emit_stream_alloc_init(parent, caller, em->hdr.total_granules > SIFT_TOPK_COMPACT_GRANS, sift_hdr_rings(&em->hdr),
												em->hdr.time_leaf >= 0, (em->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0, false, use_opt, pool_limit);

	if (st->opt != NULL)
		st->opt->v2 = em->opt_stream_v2;
	st->local_out = (SiftScopeWrite) {.append = sift_scope_write_flat, .arg = flat, .len = flat != NULL ? (uint64) flat->len : 0};
	st->out = stream == NULL ? &st->local_out : stream;
	st->raw_topk = (em->hdr.flags & SIFT_SMETA_L2_ONLY) != 0 && sift_colz_available(SIFT_CC_ALG_ZSTD);
	st->topk_pool.borrow_source = st->out->borrow_source;
	st->topk_wr.borrow = sift_scpool_borrow;
	st->mm_pool.borrow_source = st->l2_pool.borrow_source = st->out->borrow_source;
	st->year_pool.borrow_source = st->day_pool.borrow_source = st->excl_pool.borrow_source = st->out->borrow_source;
	st->mm_wr.borrow = st->l2_wr.borrow = sift_scpool_borrow;
	st->year_wr.borrow = st->day_wr.borrow = st->excl_wr.borrow = sift_scpool_borrow;
	MemoryContextSwitchTo(caller);
	sift_emit_l0_section(st->out, st->dir, &st->nsec, em, &st->l0_off64);
	st->l1_start = sift_emit_begin_section(st->out, st->dir, &st->nsec, SEC_SCOPE_L1);
	return st;
}

SiftEmitStream *
sift_emit_stream_shard_begin(SiftScopeWrite *l1_out, bool wide, uint32 nrings,
							 bool has_time, bool has_excl, uint64 pool_limit)
{
	MemoryContext caller = CurrentMemoryContext;
	SiftEmitStream *st = emit_stream_alloc_init(caller, caller, wide, nrings, has_time, has_excl, true, false, pool_limit);

	st->out = l1_out;
	st->l1_start = l1_out->len;
	MemoryContextSwitchTo(caller);
	return st;
}

static void
stream_put_ring_as(StringInfo out, const SiftKeyRec *rec, bool wide, uint32 nrings)
{
	for (uint32 r = 0; r < nrings; r++)
	{
		SiftScopeNewest e[SIFT_SCOPE_TOPK_CAP];
		SiftTopKHeap h = {.n = sift_ring_count(&rec->root, r), .e = e};

		if (rec->from != NULL)
			h.n = sift_scope_topk_get_ring(rec->from, &rec->root, r, h.e);
		else
			sift_topk_read(rec->topk + sift_ring_start(&rec->root, r, rec->topk_wide), h.n, rec->topk_wide, h.e);
		(void) sift_topk_write(&h, wide, out);
	}
}

static bool
stream_pack_topk_block(StringInfo out, uint64 start, bool legacy)
{
	uint64		raw_len = (uint64) out->len - start;
	uint32		raw32 = (uint32) raw_len;
	char	   *packed;
	Size		cap,
				clen = 0;

	SIFT_INVARIANT(raw_len <= UINT32_MAX, "scope object: the rings take %llu bytes", (unsigned long long) raw_len);
	if (raw_len > 0 && (!legacy || raw_len <= 64 * 1024) && sift_scope_inner_lz4())
	{
		cap = sift_colz_bound(SIFT_CC_ALG_LZ4, raw_len);
		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 0, out->data + start, raw_len, packed, cap);
		if (clen > 0 && (clen + (legacy ? sizeof(raw32) : 0)) * 100 <= raw_len * (100 - SIFT_SCOPE_TOPK_LZ4_MIN_PCT))
		{
			out->len = (int) start;
			if (legacy)
				appendBinaryStringInfo(out, (char *) &raw32, sizeof(raw32));
			appendBinaryStringInfo(out, packed, (int) clen);
			pfree(packed);
			return true;
		}
		pfree(packed);
	}
	return false;
}

static void stream_topk_flush_block(SiftEmitStream *st)
{
	MemoryContext old = MemoryContextSwitchTo(st->mcxt);

	if (st->topk_nblks + 1 >= st->topk_cap_blks)
		st->topk_dir = stream_grow_huge(st->mcxt, st->topk_dir, &st->topk_cap_blks, sizeof(*st->topk_dir), 16);
	st->topk_dir[st->topk_nblks++] = (SiftScopeTopKBlock64) {st->topk_raw, st->topk_pool.len};
	st->topk_raw += (uint64) st->topk_blk.len;
	(void) stream_pack_topk_block(&st->topk_blk, 0, false);
	sift_scpool_append(&st->topk_pool, st->topk_blk.data, (uint64) st->topk_blk.len);
	resetStringInfo(&st->topk_blk);
	st->topk_blk_keys = 0;
	MemoryContextSwitchTo(old);
}

static void stream_topk_append_raw(SiftEmitStream *st, const SiftKeyRec *rec, uint32 bytes)
{
	if (rec->topk_wide != st->wide)
		stream_put_ring_as(&st->topk_blk, rec, st->wide, st->nrings);
	else if (rec->from != NULL)
		sift_scope_bytes_append(&st->topk_blk, &rec->from->topk, sift_scope_ring_offset(&rec->root), bytes);
	else
		appendBinaryStringInfo(&st->topk_blk, rec->topk, (int) bytes);
}

static void stream_topk_key(SiftEmitStream *st, const SiftKeyRec *rec, SiftScopeL2Root *out_root)
{
	MemoryContext old = MemoryContextSwitchTo(st->mcxt);

	if (st->shard_mode || st->raw_topk)
	{
		if (rec->root.flags & SIFT_L2_HAS_TOPK)
		{
			const uint64 off = st->topk_wr.len;
			const uint32 bytes = sift_rings_bytes(&rec->root, st->nrings, st->wide);
			if (rec->from != NULL && rec->topk_wide == st->wide)
				sift_scope_stream_range(&st->topk_wr, &rec->from->topk, sift_scope_ring_offset(&rec->root), bytes);
			else
			{
				resetStringInfo(&st->topk_blk);
				stream_topk_append_raw(st, rec, bytes);
				sift_scope_write(&st->topk_wr, st->topk_blk.data, st->topk_blk.len);
			}
			out_root->topk_off = (uint32) off;
			out_root->reserved0 = (uint32) (off >> 32);
		}
		MemoryContextSwitchTo(old);
		return;
	}
	if (st->topk_blk_keys == SIFT_SCOPE_KEY_BLOCK)
		stream_topk_flush_block(st);
	if (rec->root.flags & SIFT_L2_HAS_TOPK)
	{
		uint64		off = st->topk_raw + (uint64) st->topk_blk.len;
		stream_topk_append_raw(st, rec, sift_rings_bytes(&rec->root, st->nrings, st->wide));
		out_root->topk_off = (uint32) off;
		out_root->reserved0 = (uint32) (off >> 32);
	}
	st->topk_blk_keys++;
	MemoryContextSwitchTo(old);
}

static void
ensure_l1_hi_pool(SiftEmitStream *st, uint32 zeros_before)
{
	static const uint32 zbuf[256] = {0};

	if (st->has_l1_hi_pool)
		return;
	init_pool(&st->l1_hi_pool, NULL, &st->has_l1_hi_pool, st->mcxt, st->desc_limit);
	if (st->pool_budget != NULL)
		sift_scpool_attach_budget(&st->l1_hi_pool, st->pool_budget);
	while (zeros_before > 0)
	{
		uint32		n = Min(zeros_before, (uint32) lengthof(zbuf));

		sift_scpool_append(&st->l1_hi_pool, zbuf, (uint64) n * sizeof(uint32));
		zeros_before -= n;
	}
}

static inline void stream_sample_peak(const SiftEmitStream *st)
{
	if (st->peak_bytes != NULL && st->peak_root != NULL)
	{
		uint64		cur = (uint64) MemoryContextMemAllocated(st->peak_root, true);

		if (cur > *st->peak_bytes)
			*st->peak_bytes = cur;
	}
}

void
sift_emit_stream_set_peak(SiftEmitStream *st, MemoryContext root_cx, uint64 *peak_bytes)
{
	st->peak_root = root_cx;
	st->peak_bytes = peak_bytes;
}

void
sift_emit_stream_key_begin(SiftEmitStream *st)
{
	SIFT_INVARIANT(!st->in_key, "scope emit stream: nested key_begin");
	st->in_key = true;
	st->key_l1_first = st->nnodes;
	st->key_l1_count = 0;
}

void
sift_emit_stream_l1_node(SiftEmitStream *st, const SiftKeyNodeRec *nr)
{
	SiftScopeL1Node d;
	uint32		hi = 0;

	SIFT_INVARIANT(st->in_key, "scope emit stream: l1_node without key_begin");
	sift_emit_l1_node(st->out, st->l1_start, st->nnodes, st->nkeys, nr, &d, &hi, &st->l1_off64);
	sift_emit_stream_stitch_l1_desc(st, &d, hi, st->l1_off64);
	st->key_l1_count++;
	if ((st->key_l1_count & 15) == 0 || st->key_l1_count == 1)
		stream_sample_peak(st);
}

static void stream_record_root(SiftEmitStream *st, const SiftScopeL2Root *root)
{
	const uint32 key_ord = st->nkeys;

	sift_scpool_append(&st->root_pool, root, sizeof(*root));
	st->nkeys++;
	if (!st->shard_mode && (key_ord % SIFT_SCOPE_KEY_BLOCK) == 0)
	{
		if (st->nkeydir == st->cap_keydir)
			st->keydir = stream_grow_huge(st->mcxt, st->keydir, &st->cap_keydir, sizeof(*st->keydir), 16);
		st->keydir[st->nkeydir++] = root->scope_key;
	}
}

void
sift_emit_stream_key_finish(SiftEmitStream *st, SiftKeyRec *rec)
{
	const uint32 key_ord = st->nkeys;
	SiftScopeL2Root root = rec->root;

	SIFT_INVARIANT(st->in_key, "scope emit stream: key_finish without key_begin");
	st->in_key = false;
	root.l1_first = st->key_l1_first;
	root.l1_count = st->key_l1_count;

	stream_topk_key(st, rec, &root);

	if (rec->root.flags & SIFT_L2_HAS_MONTHMAP)
	{
		uint64		off = st->mm_wr.len;
		uint64		src_off = rec->from != NULL ? sift_scope_monthmap_offset(rec->from, &rec->root) : 0;

		if (rec->from != NULL)
			sift_scope_stream_range(&st->mm_wr, &rec->from->monthmap, src_off,
									Min(MAXALIGN((uint64) rec->root.monthmap_len), rec->from->monthmap.len - src_off));
		else
			sift_scope_write(&st->mm_wr, rec->monthmap, rec->root.monthmap_len);
		root.monthmap_off = (uint32) off;
		root.reserved1[1] = (root.reserved1[1] & ~UINT64CONST(0xFFFFFFFF)) | (off >> 32);
		if (off > UINT32_MAX)
			st->off64 = true;
		sift_scope_write_pad(&st->mm_wr);
	}

	sift_emit_l2_root(&st->l2_wr, 0, rec, &root, &st->off64, st->opt);
	if (st->has_time)
	{
		uint32		ny = 0,
					nd = 0;

		sift_emit_years_key(key_ord, rec, &st->year_wr, 0, &st->tmp_years, &ny, &st->cap_tmp_years, st->mcxt, st->opt);
		if (ny > 0)
		{
			sift_scpool_append(&st->year_desc_pool, st->tmp_years, (uint64) ny * sizeof(*st->tmp_years));
			st->nyears += ny;
		}
		sift_emit_dayblocks_key(key_ord, rec, &st->day_wr, 0, &st->tmp_days, &nd, &st->cap_tmp_days, st->mcxt);
		if (nd > 0)
		{
			sift_scpool_append(&st->day_desc_pool, st->tmp_days, (uint64) nd * sizeof(*st->tmp_days));
			st->ndays += nd;
		}
	}

	if (st->has_excl)
	{
		uint32		nk = 0,
					ny = 0,
					nm = 0,
					ndb = 0;

		sift_emit_excl_key(key_ord, rec, &st->excl_wr, 0,
						   &st->tmp_ekeys, &nk, &st->cap_tmp_ekeys,
						   &st->tmp_eyears, &ny, &st->cap_tmp_eyears,
						   &st->tmp_emonths, &nm, &st->cap_tmp_emonths,
						   &st->tmp_edbs, &ndb, &st->cap_tmp_edbs, st->mcxt, st->opt);
		if (nk > 0)
		{
			for (uint32 i = 0; i < nk; i++)
			{
				st->tmp_ekeys[i].year_dir_off += st->nexcl_years;
				st->tmp_ekeys[i].month_dir_off += st->nexcl_months;
			}
			sift_scpool_append(&st->excl_key_pool, st->tmp_ekeys, (uint64) nk * sizeof(*st->tmp_ekeys));
			st->nexcl_keys += nk;
		}
		if (ny > 0)
		{
			sift_scpool_append(&st->excl_year_pool, st->tmp_eyears, (uint64) ny * sizeof(*st->tmp_eyears));
			st->nexcl_years += ny;
		}
		if (nm > 0)
		{
			sift_scpool_append(&st->excl_month_pool, st->tmp_emonths, (uint64) nm * sizeof(*st->tmp_emonths));
			st->nexcl_months += nm;
		}
		if (ndb > 0)
		{
			sift_scpool_append(&st->excl_db_pool, st->tmp_edbs, (uint64) ndb * sizeof(*st->tmp_edbs));
			st->nexcl_dbs += ndb;
		}
	}

	/* 7. Record finalized L2 root & sparse KEYDIR entry */
	stream_record_root(st, &root);
	if (st->sharing_room)
		stream_share_room(st);
	if ((key_ord & 63) == 0)
		stream_sample_peak(st);
}
void
sift_emit_stream_key(SiftEmitStream *st, SiftKeyRec *rec)
{
	sift_emit_stream_key_begin(st);
	for (uint32 j = 0; j < rec->nnodes; j++)
		sift_emit_stream_l1_node(st, &rec->nodes[j]);
	sift_emit_stream_key_finish(st, rec);
}

static void
finish_topk_section(SiftEmitStream *st, SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec)
{
	uint64		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_TOPK);
	uint32		flags;
	if (st->raw_topk)
	{
		stream_and_close_pool(out, &st->topk_pool, &st->has_topk_pool);
		flags = 0;
	}
	else if (st->topk_nblks == 0)
	{
		flags = stream_pack_topk_block(&st->topk_blk, 0, true) ? SIFT_SEC_LZ4 : 0;
		sift_scope_write(out, st->topk_blk.data, (uint64) st->topk_blk.len);
		close_pool_if(&st->topk_pool, &st->has_topk_pool);
	}
	else
	{
		uint32		n;

		if (st->topk_blk_keys > 0)
			stream_topk_flush_block(st);
		n = st->topk_nblks;
		if (n >= st->topk_cap_blks)
			st->topk_dir = stream_grow_huge(st->mcxt, st->topk_dir, &st->topk_cap_blks, sizeof(*st->topk_dir), 16);
		st->topk_dir[n] = (SiftScopeTopKBlock64) {st->topk_raw, st->topk_pool.len};
		stream_and_close_pool(out, &st->topk_pool, &st->has_topk_pool);
		if (st->topk_raw <= UINT32_MAX && st->topk_dir[n].stored_off <= UINT32_MAX)
		{
			SiftScopeTopKBlock *small = palloc(((Size) n + 1) * sizeof(*small));

			for (uint32 i = 0; i <= n; i++)
				small[i] = (SiftScopeTopKBlock) {(uint32) st->topk_dir[i].raw_off, (uint32) st->topk_dir[i].stored_off};
			sift_scope_write(out, small, ((uint64) n + 1) * sizeof(*small));
			pfree(small);
			flags = SIFT_SEC_TOPK_BLOCKS;
		}
		else
		{
			sift_scope_write(out, st->topk_dir, ((uint64) n + 1) * sizeof(*st->topk_dir));
			flags = SIFT_SEC_TOPK_BLOCKS64;
		}
	}
	dir[*nsec].flags = (uint16) flags;
	sift_emit_end_section(out, dir, nsec, s);
	if (st->topk_blk.data != NULL)
	{
		pfree(st->topk_blk.data);
		st->topk_blk = (StringInfoData) {0};
	}
	free_if((void **) &st->topk_dir);
}

static void
finish_excl_section(SiftEmitStream *st, SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec)
{
	uint64		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_EXCL);
	SiftScopeExclFooter ft = {0};

	stream_and_close_pool(out, &st->excl_pool, &st->has_excl_pool);

	sift_scope_write_pad(out);
	ft.nkeys = st->nexcl_keys;
	ft.nyears = st->nexcl_years;
	ft.nmonths = st->nexcl_months;
	ft.ndayblocks = st->nexcl_dbs;
	ft.keys_off = out->len - s;
	stream_and_close_pool(out, &st->excl_key_pool, &st->has_excl_key_pool);
	sift_scope_write_pad(out);
	ft.years_off = out->len - s;
	stream_and_close_pool(out, &st->excl_year_pool, &st->has_excl_year_pool);
	sift_scope_write_pad(out);
	ft.months_off = out->len - s;
	stream_and_close_pool(out, &st->excl_month_pool, &st->has_excl_month_pool);
	sift_scope_write_pad(out);
	ft.dayblocks_off = out->len - s;
	stream_and_close_pool(out, &st->excl_db_pool, &st->has_excl_db_pool);
	sift_scope_write_pad(out);
	sift_scope_write(out, &ft, sizeof(ft));
	sift_emit_end_section(out, dir, nsec, s);
}

static void
finish_desc_section(SiftEmitStream *st, SiftScopeWrite *out, uint16 tag,
					SiftScopePool *pay, bool *has_pay, SiftScopePool *desc, bool *has_desc, uint32 cnt)
{
	uint64		s = sift_emit_begin_section(out, st->dir, &st->nsec, tag);
	uint64		pool;
	uint32		f[2] = {cnt, 0};

	stream_and_close_pool(out, pay, has_pay);
	sift_scope_write_pad(out);
	pool = out->len - s;
	stream_and_close_pool(out, desc, has_desc);
	sift_scope_write(out, f, sizeof(f));
	sift_scope_write(out, &pool, sizeof(uint64));
	sift_emit_end_section(out, st->dir, &st->nsec, s);
}

void
sift_emit_stream_finish(SiftEmitStream *st, SiftEmit *em)
{
	SiftScopeWrite *out = st->out;
	SiftScopeMetaHeader hdr = em->hdr;
	uint64		s,
				pool;

	SIFT_INVARIANT(!st->in_key, "scope emit stream: unfinished key at stream finish");
	SIFT_INVARIANT(st->wide == (hdr.total_granules > SIFT_TOPK_COMPACT_GRANS) &&
				   st->nrings == sift_hdr_rings(&hdr) &&
				   st->has_time == (hdr.time_leaf >= 0) &&
				   st->has_excl == ((hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0),
				   "scope emit stream: header mismatch between begin and finish");
	if (st->l0_off64 || st->l1_off64)
		st->off64 = true;
	hdr.flags = (st->wide ? hdr.flags | SIFT_SMETA_TOPK_WIDE : hdr.flags & ~SIFT_SMETA_TOPK_WIDE) | SIFT_SMETA_VAR_TOPK | SIFT_SMETA_TOPK_DELTA;
	hdr.flags = (hdr.flags & ~(SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64 | SIFT_SMETA_L1_OFF64)) |
		(st->off64 ? SIFT_SMETA_OFF64 : 0) | (st->l0_off64 ? SIFT_SMETA_L0_OFF64 : 0) |
		(st->l1_off64 ? SIFT_SMETA_L1_OFF64 : 0);

	/* Release single-key scratch buffers before streaming sections out */
	free_tmp_arrays(st);

	/* 2. Finish SEC_SCOPE_L1 (payload already streamed directly to out) */
	pool = out->len - st->l1_start;
	sift_scope_write_pad(out);
	stream_and_close_pool(out, &st->l1_desc_pool, &st->has_l1_desc_pool);
	if (st->l1_off64)
		stream_and_close_pool(out, &st->l1_hi_pool, &st->has_l1_hi_pool);
	else
		close_pool_if(&st->l1_hi_pool, &st->has_l1_hi_pool);
	sift_scope_write(out, (uint32[2]) {st->nnodes, st->l1_off64 ? SIFT_SEC_FOOTER_OFF64 : 0}, 2 * sizeof(uint32));
	sift_scope_write(out, &pool, sizeof(uint64));
	sift_emit_end_section(out, st->dir, &st->nsec, st->l1_start);

	finish_topk_section(st, out, st->dir, &st->nsec);

	/* 4. SEC_SCOPE_MONTHMAP */
	s = sift_emit_begin_section(out, st->dir, &st->nsec, SEC_SCOPE_MONTHMAP);
	stream_and_close_pool(out, &st->mm_pool, &st->has_mm_pool);
	sift_emit_end_section(out, st->dir, &st->nsec, s);

	s = sift_emit_begin_section(out, st->dir, &st->nsec, SEC_SCOPE_L2);
	stream_and_close_pool(out, &st->l2_pool, &st->has_l2_pool);
	pool = out->len - s;
	sift_scope_write_pad(out);
	stream_and_close_pool(out, &st->root_pool, &st->has_root_pool);
	sift_scope_write(out, (uint32[2]) {st->nkeys, 0}, 2 * sizeof(uint32));
	sift_scope_write(out, &pool, sizeof(uint64));
	sift_emit_end_section(out, st->dir, &st->nsec, s);

	/* 6 & 7. SEC_SCOPE_L2_YEAR & SEC_SCOPE_DAYBLOCKS */
	if (st->has_time)
	{
		finish_desc_section(st, out, SEC_SCOPE_L2_YEAR, &st->year_pool, &st->has_year_pool,
							&st->year_desc_pool, &st->has_year_desc_pool, st->nyears);
		finish_desc_section(st, out, SEC_SCOPE_DAYBLOCKS, &st->day_pool, &st->has_day_pool,
							&st->day_desc_pool, &st->has_day_desc_pool, st->ndays);
	}

	/* 8. SEC_SCOPE_EXCL */
	if (st->has_excl)
		finish_excl_section(st, out, st->dir, &st->nsec);

	/* 9..16 + Trailer */
	sift_emit_tail_sections(out, st->dir, &st->nsec, em, &hdr, st->nkeys, st->nnodes, st->keydir, st->nkeydir, st->opt);
	stream_close(st, sift_scpool_close);
}

void
sift_emit_stream_abort(SiftEmitStream *st)
{
	stream_close(st, sift_scpool_close_unwind);
}

static void dump_shard_pool(SiftScopeWrite *out, SiftScopePool *p, bool *flag, uint64 *off, uint64 *len)
{
	*off = out->len;
	stream_and_close_pool(out, p, flag);
	*len = out->len - *off;
}

void
sift_emit_stream_shard_finish(SiftEmitStream *st, SiftScopeWrite *out, SiftParShardFooter *ft)
{
	SIFT_INVARIANT(st->shard_mode && !st->in_key, "scope emit stream: invalid shard finish state");
	*ft = (SiftParShardFooter) {
		.magic = SIFT_PAR_SHARD_MAGIC,
		.flags = (st->l1_off64 ? SIFT_PAR_SHARD_L1_OFF64 : 0) | (st->off64 ? SIFT_PAR_SHARD_OFF64 : 0),
		.nkeys = st->nkeys, .nnodes = st->nnodes, .nyears = st->nyears, .ndays = st->ndays,
		.nexcl_keys = st->nexcl_keys, .nexcl_years = st->nexcl_years,
		.nexcl_months = st->nexcl_months, .nexcl_dbs = st->nexcl_dbs,
		.l1_off = st->l1_start, .l1_len = out->len - st->l1_start
	};
	free_tmp_arrays(st);
	dump_shard_pool(out, &st->l1_desc_pool, &st->has_l1_desc_pool, &ft->l1_desc_off, &ft->l1_desc_len);
	if (st->l1_off64)
		dump_shard_pool(out, &st->l1_hi_pool, &st->has_l1_hi_pool, &ft->l1_hi_off, &ft->l1_hi_len);
	else
		close_pool_if(&st->l1_hi_pool, &st->has_l1_hi_pool);
	dump_shard_pool(out, &st->topk_pool, &st->has_topk_pool, &ft->topk_off, &ft->topk_len);
	dump_shard_pool(out, &st->mm_pool, &st->has_mm_pool, &ft->mm_off, &ft->mm_len);
	dump_shard_pool(out, &st->l2_pool, &st->has_l2_pool, &ft->l2_off, &ft->l2_len);
	dump_shard_pool(out, &st->root_pool, &st->has_root_pool, &ft->root_off, &ft->root_len);
	if (st->has_time)
	{
		dump_shard_pool(out, &st->year_pool, &st->has_year_pool, &ft->year_off, &ft->year_len);
		dump_shard_pool(out, &st->year_desc_pool, &st->has_year_desc_pool, &ft->year_desc_off, &ft->year_desc_len);
		dump_shard_pool(out, &st->day_pool, &st->has_day_pool, &ft->day_off, &ft->day_len);
		dump_shard_pool(out, &st->day_desc_pool, &st->has_day_desc_pool, &ft->day_desc_off, &ft->day_desc_len);
	}
	if (st->has_excl)
	{
		dump_shard_pool(out, &st->excl_pool, &st->has_excl_pool, &ft->excl_off, &ft->excl_len);
		dump_shard_pool(out, &st->excl_key_pool, &st->has_excl_key_pool, &ft->excl_key_off, &ft->excl_key_len);
		dump_shard_pool(out, &st->excl_year_pool, &st->has_excl_year_pool, &ft->excl_year_off, &ft->excl_year_len);
		dump_shard_pool(out, &st->excl_month_pool, &st->has_excl_month_pool, &ft->excl_month_off, &ft->excl_month_len);
		dump_shard_pool(out, &st->excl_db_pool, &st->has_excl_db_pool, &ft->excl_db_off, &ft->excl_db_len);
	}
	sift_scope_write(out, ft, sizeof(*ft));
	stream_close(st, sift_scpool_close);
}

void
sift_emit_stream_stitch_info(SiftEmitStream *st, SiftEmitStreamStitch *info)
{
	*info = (SiftEmitStreamStitch) {
		.out = st->out, .l1_start = st->l1_start, .wide = st->wide, .nrings = st->nrings,
		.has_time = st->has_time, .has_excl = st->has_excl,
		.mm_wr = &st->mm_wr, .l2_wr = &st->l2_wr,
		.year_wr = &st->year_wr, .year_desc_pool = &st->year_desc_pool, .nyears = &st->nyears,
		.day_wr = &st->day_wr, .day_desc_pool = &st->day_desc_pool, .ndays = &st->ndays,
		.excl_wr = &st->excl_wr, .excl_key_pool = &st->excl_key_pool,
		.excl_year_pool = &st->excl_year_pool, .excl_month_pool = &st->excl_month_pool,
		.excl_db_pool = &st->excl_db_pool, .nexcl_keys = &st->nexcl_keys,
		.nexcl_years = &st->nexcl_years, .nexcl_months = &st->nexcl_months,
		.nexcl_dbs = &st->nexcl_dbs, .nkeys = &st->nkeys, .nnodes = &st->nnodes
	};
}

void
sift_emit_stream_stitch_l1_desc(SiftEmitStream *st, const SiftScopeL1Node *d, uint32 hi, bool need_off64)
{
	sift_scpool_append(&st->l1_desc_pool, d, sizeof(*d));
	if (need_off64)
		st->l1_off64 = true;
	if (st->l1_off64)
	{
		if (!st->has_l1_hi_pool)
			ensure_l1_hi_pool(st, st->nnodes);
		sift_scpool_append(&st->l1_hi_pool, &hi, sizeof(hi));
	}
	st->nnodes++;
}

void
sift_emit_stream_stitch_root(SiftEmitStream *st, SiftScopeL2Root *root,
							 const char *topk_bytes, uint32 topk_len, bool need_off64)
{
	MemoryContext old = MemoryContextSwitchTo(st->mcxt);

	if (!st->raw_topk && st->topk_blk_keys == SIFT_SCOPE_KEY_BLOCK)
		stream_topk_flush_block(st);
	if (root->flags & SIFT_L2_HAS_TOPK)
	{
		const uint64 off = st->raw_topk ? st->topk_wr.len : st->topk_raw + (uint64) st->topk_blk.len;
		if (st->raw_topk)
			sift_scope_write(&st->topk_wr, topk_bytes, topk_len);
		else if (topk_len > 0)
			appendBinaryStringInfo(&st->topk_blk, topk_bytes, (int) topk_len);
		root->topk_off = (uint32) off;
		root->reserved0 = (uint32) (off >> 32);
	}
	st->topk_blk_keys += !st->raw_topk;
	if (need_off64)
		st->off64 = true;
	stream_record_root(st, root);
	MemoryContextSwitchTo(old);
}

void
sift_key_rec_free(SiftKeyRec *rec, bool free_node_blocks)
{
	if (rec->nodes != NULL)
	{
		if (free_node_blocks)
			for (uint32 j = 0; j < rec->nnodes; j++)
				if (rec->nodes[j].block != NULL)
					pfree((void *) rec->nodes[j].block);
		pfree(rec->nodes);
	}
	if (rec->from == NULL)
	{
		if (rec->topk != NULL) pfree((void *) rec->topk);
		if (rec->monthmap != NULL) pfree((void *) rec->monthmap);
		if (rec->l2block != NULL) pfree((void *) rec->l2block);
	}
	if (rec->l2_years != NULL)
	{
		sift_syear_free(rec->l2_years);
		pfree(rec->l2_years);
	}
	if (rec->l2_days != NULL)
	{
		sift_sday_free(rec->l2_days);
		pfree(rec->l2_days);
	}
	sift_key_excl_free(&rec->excl);
	memset(rec, 0, sizeof(*rec));
}
