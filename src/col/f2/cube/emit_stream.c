/*
 * col/f2/cube/emit_stream.c - O(1 key) streaming scope summary emitter.
 *
 * Each key's section payloads (L1 blocks, TopK blocks, MonthMap, L2 block, Yearly cubes,
 * DayBlocks, and Excluded cubes/dayblocks) stream immediately into dedicated LZ4-backed
 * SiftScopePool buffers while only compact fixed-size descriptor arrays stay in RAM.
 * On finish, sections are streamed out in exact sift_emit_object() order and each pool
 * is closed as soon as its section finishes. A MemoryContextCallback guarantees all
 * temporary BufFiles close cleanly on error or query cancel.
 */
/* check-memory: allow-allocs descriptor arrays follow the keys and L1 nodes of one summary; per-key payloads stream into bounded LZ4-backed SiftScopePool buffers */
#include "core/host.h"
#include "storage/fd.h"

#include "col/compress.h"
#include "col/f2/cube/emit_stream.h"
#include "core/memtrack.h"

struct SiftEmitStream
{
	MemoryContext caller_mcxt;
	MemoryContext mcxt;
	MemoryContextCallback reset_cb;
	bool		closed;

	SiftScopeWrite local_out;
	SiftScopeWrite *out;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	uint32		nsec;
	uint64		l1_start;

	bool		wide;
	uint32		nrings;
	bool		has_time;
	bool		has_excl;
	bool		off64;

	uint32		nkeys;
	uint32		cap_keys;
	SiftScopeL2Root *roots;

	int64	   *keydir;
	uint32		nkeydir;
	uint32		cap_keydir;

	/* SEC_SCOPE_L1 (payload streams directly to st->out; only fixed descriptors stay in RAM) */
	SiftScopeL1Node *l1_descs;
	uint32		nnodes;
	uint32		cap_nodes;

	/* SEC_SCOPE_TOPK */
	SiftScopePool topk_pool;
	bool		has_topk_pool;
	StringInfoData topk_blk;
	uint32		topk_blk_keys;
	uint64		topk_raw;
	SiftScopeTopKBlock64 *topk_dir;
	uint32		topk_nblks;
	uint32		topk_cap_blks;

	/* SEC_SCOPE_MONTHMAP */
	SiftScopePool mm_pool;
	SiftScopeWrite mm_wr;
	bool		has_mm_pool;

	/* SEC_SCOPE_L2 */
	SiftScopePool l2_pool;
	SiftScopeWrite l2_wr;
	bool		has_l2_pool;

	/* SEC_SCOPE_L2_YEAR */
	SiftScopePool year_pool;
	SiftScopeWrite year_wr;
	bool		has_year_pool;
	SiftScopeYearCell *year_cells;
	uint32		nyears;
	uint32		cap_years;

	/* SEC_SCOPE_DAYBLOCKS */
	SiftScopePool day_pool;
	SiftScopeWrite day_wr;
	bool		has_day_pool;
	SiftScopeDayBlockEntry *day_entries;
	uint32		ndays;
	uint32		cap_days;

	/* SEC_SCOPE_EXCL */
	SiftScopePool excl_pool;
	SiftScopeWrite excl_wr;
	bool		has_excl_pool;
	SiftScopeExclKey *excl_keys;
	uint32		nexcl_keys;
	uint32		cap_excl_keys;
	SiftScopeYearCell *excl_years;
	uint32		nexcl_years;
	uint32		cap_excl_years;
	SiftScopeExclMonthCell *excl_months;
	uint32		nexcl_months;
	uint32		cap_excl_months;
	SiftScopeDayBlockEntry *excl_dbs;
	uint32		nexcl_dbs;
	uint32		cap_excl_dbs;
};

static void *
stream_grow_huge(MemoryContext mcxt, void *p, uint32 *cap, Size elem_size, uint32 init_cap)
{
	*cap = *cap == 0 ? init_cap : *cap * 2;
	/* check-memory: allow summary descriptor array follows keys and nodes of one summary */
	return p == NULL ? MemoryContextAllocHuge(mcxt, (Size) *cap * elem_size) :
		repalloc_huge(p, (Size) *cap * elem_size);	/* check-memory: allow summary descriptor array follows keys and nodes of one summary */
}

static void
write_flat_cb(void *arg, const void *bytes, uint64 n)
{
	appendBinaryStringInfo(arg, bytes, (int) n);
}

static void
close_all_pools(SiftEmitStream *st)
{
	if (st->has_topk_pool)
	{
		sift_scpool_close(&st->topk_pool);
		st->has_topk_pool = false;
	}
	if (st->has_mm_pool)
	{
		sift_scpool_close(&st->mm_pool);
		st->has_mm_pool = false;
	}
	if (st->has_l2_pool)
	{
		sift_scpool_close(&st->l2_pool);
		st->has_l2_pool = false;
	}
	if (st->has_year_pool)
	{
		sift_scpool_close(&st->year_pool);
		st->has_year_pool = false;
	}
	if (st->has_day_pool)
	{
		sift_scpool_close(&st->day_pool);
		st->has_day_pool = false;
	}
	if (st->has_excl_pool)
	{
		sift_scpool_close(&st->excl_pool);
		st->has_excl_pool = false;
	}
}

static void
free_all_arrays(SiftEmitStream *st)
{
	if (st->roots != NULL)
	{
		pfree(st->roots);
		st->roots = NULL;
	}
	if (st->keydir != NULL)
	{
		pfree(st->keydir);
		st->keydir = NULL;
	}
	if (st->l1_descs != NULL)
	{
		pfree(st->l1_descs);
		st->l1_descs = NULL;
	}
	if (st->topk_blk.data != NULL)
	{
		pfree(st->topk_blk.data);
		st->topk_blk = (StringInfoData) {0};
	}
	if (st->topk_dir != NULL)
	{
		pfree(st->topk_dir);
		st->topk_dir = NULL;
	}
	if (st->year_cells != NULL)
	{
		pfree(st->year_cells);
		st->year_cells = NULL;
	}
	if (st->day_entries != NULL)
	{
		pfree(st->day_entries);
		st->day_entries = NULL;
	}
	if (st->excl_keys != NULL)
	{
		pfree(st->excl_keys);
		st->excl_keys = NULL;
	}
	if (st->excl_years != NULL)
	{
		pfree(st->excl_years);
		st->excl_years = NULL;
	}
	if (st->excl_months != NULL)
	{
		pfree(st->excl_months);
		st->excl_months = NULL;
	}
	if (st->excl_dbs != NULL)
	{
		pfree(st->excl_dbs);
		st->excl_dbs = NULL;
	}
}

static void
emit_stream_reset_cb(void *arg)
{
	SiftEmitStream *st = arg;

	if (st->closed)
		return;
	st->closed = true;
	close_all_pools(st);
}

static void
init_pool(SiftScopePool *p, SiftScopeWrite *wr, bool *flag, MemoryContext mcxt, uint64 limit)
{
	sift_scpool_init(p, mcxt, limit);
	if (wr != NULL)
		*wr = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = p};
	*flag = true;
}

SiftEmitStream *
sift_emit_stream_begin(StringInfo flat, SiftScopeWrite *stream, const SiftEmit *em, uint64 pool_limit)
{
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext mcxt = sift_mem_allocset_create(caller, "scope emit stream");
	SiftEmitStream *st;
	uint64		sec_limit;

	MemoryContextSwitchTo(mcxt);
	st = palloc0(sizeof(*st));
	if (temp_file_limit == 0)
		sec_limit = (uint64) (MaxAllocSize / 2) - 1;
	else
		sec_limit = pool_limit > 0 ? Min(pool_limit, SIFT_EMIT_STREAM_POOL_CAP) : SIFT_EMIT_STREAM_POOL_CAP;

	st->caller_mcxt = caller;
	st->mcxt = mcxt;
	st->reset_cb.func = emit_stream_reset_cb;
	st->reset_cb.arg = st;
	MemoryContextRegisterResetCallback(mcxt, &st->reset_cb);

	st->local_out = (SiftScopeWrite) {.append = write_flat_cb, .arg = flat, .len = flat != NULL ? (uint64) flat->len : 0};
	st->out = stream == NULL ? &st->local_out : stream;
	SIFT_INVARIANT(st->out->len == 0, "scope object: the output is not empty");

	st->wide = em->hdr.total_granules > SIFT_TOPK_COMPACT_GRANS;
	st->nrings = sift_hdr_rings(&em->hdr);
	st->has_time = em->hdr.time_leaf >= 0;
	st->has_excl = (em->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;

	init_pool(&st->topk_pool, NULL, &st->has_topk_pool, mcxt, sec_limit);
	init_pool(&st->mm_pool, &st->mm_wr, &st->has_mm_pool, mcxt, sec_limit);
	init_pool(&st->l2_pool, &st->l2_wr, &st->has_l2_pool, mcxt, sec_limit);
	if (st->has_time)
	{
		init_pool(&st->year_pool, &st->year_wr, &st->has_year_pool, mcxt, sec_limit);
		init_pool(&st->day_pool, &st->day_wr, &st->has_day_pool, mcxt, sec_limit);
	}
	if (st->has_excl)
		init_pool(&st->excl_pool, &st->excl_wr, &st->has_excl_pool, mcxt, sec_limit);
	initStringInfo(&st->topk_blk);

	/* Switch back to caller context before writing to caller-owned flat/stream */
	MemoryContextSwitchTo(caller);
	sift_emit_l0_section(st->out, st->dir, &st->nsec, em);
	st->l1_start = sift_emit_begin_section(st->out, st->dir, &st->nsec, SEC_SCOPE_L1);
	return st;
}

/* Mirrors ring_io.c put_ring_as + pack_block so SEC_SCOPE_TOPK is byte-for-byte identical */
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

static void
stream_topk_flush_block(SiftEmitStream *st)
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

static void
stream_topk_key(SiftEmitStream *st, const SiftKeyRec *rec, SiftScopeL2Root *out_root)
{
	MemoryContext old = MemoryContextSwitchTo(st->mcxt);

	if (st->topk_blk_keys == SIFT_SCOPE_KEY_BLOCK)
		stream_topk_flush_block(st);
	if (rec->root.flags & SIFT_L2_HAS_TOPK)
	{
		uint32		bytes = sift_rings_bytes(&rec->root, st->nrings, st->wide);
		uint64		off = st->topk_raw + (uint64) st->topk_blk.len;

		if (rec->topk_wide != st->wide)
			stream_put_ring_as(&st->topk_blk, rec, st->wide, st->nrings);
		else if (rec->from != NULL)
			sift_scope_bytes_append(&st->topk_blk, &rec->from->topk, sift_scope_ring_offset(&rec->root), bytes);
		else
			appendBinaryStringInfo(&st->topk_blk, rec->topk, (int) bytes);
		out_root->topk_off = (uint32) off;
		out_root->reserved0 = (uint32) (off >> 32);
	}
	st->topk_blk_keys++;
	MemoryContextSwitchTo(old);
}

void
sift_emit_stream_key(SiftEmitStream *st, SiftKeyRec *rec)
{
	const uint32 key_ord = st->nkeys;
	SiftScopeL2Root root = rec->root;

	/* 1. SEC_SCOPE_L1 (streamed directly to st->out in caller_mcxt — zero L1 temp-file copy) */
	root.l1_first = st->nnodes;
	root.l1_count = rec->nnodes;
	if (rec->nnodes > 0)
	{
		MemoryContext prev_cx = MemoryContextSwitchTo(st->caller_mcxt);

		for (uint32 j = 0; j < rec->nnodes; j++)
		{
			SiftKeyNodeRec *nr = &rec->nodes[j];
			SiftScopeL1Node d = nr->node;
			const SiftScopeSection *sec = nr->sec != NULL ? nr->sec : (nr->from != NULL ? &nr->from->l1 : NULL);
			int64		delta;
			uint64		at;

			sift_scope_write_pad(st->out);
			at = st->out->len - st->l1_start;
			if (at + nr->block_len > UINT32_MAX)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
								errmsg("scope summary level-1 section exceeds 4 GiB offset limit"),
								errhint("Use fewer scope keys or granules per summary.")));
			delta = (int64) at - (int64) d.ref_off;
			sift_emit_block(st->out, nr->block, sec, nr->block_off, nr->block_len,
							d.ref_off, d.month_dir_off, d.nmonths, delta);
			d.node_id = st->nnodes;
			d.key_ordinal = key_ord;
			d.ref_off = sift_scope_shift_u32(d.ref_off, delta, "scope level-1 ref");
			if (d.bloom_len > 0)
				d.bloom_off = sift_scope_shift_u32(d.bloom_off, delta, "scope level-1 bloom");
			d.all_cube_off = sift_scope_shift_u32(d.all_cube_off, delta, "scope level-1 cube");
			if (d.nmonths > 0)
				d.month_dir_off = sift_scope_shift_u32(d.month_dir_off, delta, "scope level-1 month directory");
			if (d.day_len > 0)
				d.day_off = sift_scope_shift_u32(d.day_off, delta, "scope level-1 days");
			if (d.excl_len > 0)
				d.excl_off = sift_scope_shift_u32(d.excl_off, delta, "scope level-1 excl");
			if (st->nnodes == st->cap_nodes)
				st->l1_descs = stream_grow_huge(st->mcxt, st->l1_descs, &st->cap_nodes, sizeof(*st->l1_descs), 64);
			st->l1_descs[st->nnodes++] = d;
		}
		MemoryContextSwitchTo(prev_cx);
	}

	/* 2. SEC_SCOPE_TOPK */
	stream_topk_key(st, rec, &root);

	/* 3. SEC_SCOPE_MONTHMAP */
	if (rec->root.flags & SIFT_L2_HAS_MONTHMAP)
	{
		uint64		off = st->mm_wr.len;
		uint64		src_off = rec->from != NULL ? sift_scope_monthmap_offset(rec->from, &rec->root) : 0;

		if (rec->from != NULL)
			sift_emit_block(&st->mm_wr, NULL, &rec->from->monthmap, src_off, rec->root.monthmap_len, 0, 0, 0, 0);
		else
			sift_scope_write(&st->mm_wr, rec->monthmap, rec->root.monthmap_len);
		root.monthmap_off = (uint32) off;
		root.reserved1[1] = (root.reserved1[1] & ~UINT64CONST(0xFFFFFFFF)) | (off >> 32);
		if (off > UINT32_MAX)
			st->off64 = true;
		sift_scope_write_pad(&st->mm_wr);
	}

	/* 4. SEC_SCOPE_L2 */
	if (rec->l2block_len > 0)
	{
		int64		delta;
		uint64		at;

		sift_scope_write_pad(&st->l2_wr);
		at = st->l2_wr.len;
		if (at + rec->l2block_len > UINT32_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope summary level-2 section exceeds 4 GiB offset limit"),
							errhint("Use fewer scope keys or dimensions per summary.")));
		delta = (int64) at - (int64) rec->l2block_off;
		sift_emit_block(&st->l2_wr, rec->from == NULL ? rec->l2block : NULL,
						rec->from != NULL ? &rec->from->l2 : NULL, rec->l2block_off, rec->l2block_len,
						rec->l2block_off, rec->root.month_dir_off, rec->root.nmonths, delta);
		root.all_cube_off = sift_scope_shift_u32(root.all_cube_off, delta, "scope level-2 cube");
		if (root.nmonths > 0)
			root.month_dir_off = sift_scope_shift_u32(root.month_dir_off, delta, "scope level-2 month directory");
	}

	/* 5. SEC_SCOPE_L2_YEAR & SEC_SCOPE_DAYBLOCKS */
	if (st->has_time)
	{
		sift_emit_years_key(key_ord, rec, &st->year_wr, 0, &st->year_cells, &st->nyears, &st->cap_years, st->mcxt);
		sift_emit_dayblocks_key(key_ord, rec, &st->day_wr, 0, &st->day_entries, &st->ndays, &st->cap_days, st->mcxt);
	}

	/* 6. SEC_SCOPE_EXCL */
	if (st->has_excl)
		sift_emit_excl_key(key_ord, rec, &st->excl_wr, 0,
						   &st->excl_keys, &st->nexcl_keys, &st->cap_excl_keys,
						   &st->excl_years, &st->nexcl_years, &st->cap_excl_years,
						   &st->excl_months, &st->nexcl_months, &st->cap_excl_months,
						   &st->excl_dbs, &st->nexcl_dbs, &st->cap_excl_dbs, st->mcxt);

	/* 7. Record finalized L2 root & KEYDIR entry */
	if (st->nkeys == st->cap_keys)
		st->roots = stream_grow_huge(st->mcxt, st->roots, &st->cap_keys, sizeof(*st->roots), 64);
	st->roots[st->nkeys++] = root;
	if ((key_ord % SIFT_SCOPE_KEY_BLOCK) == 0)
	{
		if (st->nkeydir == st->cap_keydir)
			st->keydir = stream_grow_huge(st->mcxt, st->keydir, &st->cap_keydir, sizeof(*st->keydir), 16);
		st->keydir[st->nkeydir++] = root.scope_key;
	}
}

static void
finish_topk_section(SiftEmitStream *st, SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec)
{
	uint64		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_TOPK);
	uint32		flags;

	if (st->topk_nblks == 0)
	{
		flags = stream_pack_topk_block(&st->topk_blk, 0, true) ? SIFT_SEC_LZ4 : 0;
		sift_scope_write(out, st->topk_blk.data, (uint64) st->topk_blk.len);
		sift_scpool_close(&st->topk_pool);
		st->has_topk_pool = false;
	}
	else
	{
		SiftScopeSection sec;
		uint32		n;

		if (st->topk_blk_keys > 0)
			stream_topk_flush_block(st);
		n = st->topk_nblks;
		if (n >= st->topk_cap_blks)
			st->topk_dir = stream_grow_huge(st->mcxt, st->topk_dir, &st->topk_cap_blks, sizeof(*st->topk_dir), 16);
		st->topk_dir[n] = (SiftScopeTopKBlock64) {st->topk_raw, st->topk_pool.len};
		sec = sift_scpool_section(&st->topk_pool);
		sift_scope_stream_range(out, &sec, 0, sec.len);
		sift_scpool_close(&st->topk_pool);
		st->has_topk_pool = false;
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
	if (st->topk_dir != NULL)
	{
		pfree(st->topk_dir);
		st->topk_dir = NULL;
	}
}

static void
finish_excl_section(SiftEmitStream *st, SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec)
{
	uint64		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_EXCL);
	SiftScopeSection sec = sift_scpool_section(&st->excl_pool);
	SiftScopeExclFooter ft = {0};

	sift_scope_stream_range(out, &sec, 0, sec.len);
	sift_scpool_close(&st->excl_pool);
	st->has_excl_pool = false;

	sift_scope_write_pad(out);
	ft.nkeys = st->nexcl_keys;
	ft.nyears = st->nexcl_years;
	ft.nmonths = st->nexcl_months;
	ft.ndayblocks = st->nexcl_dbs;
	ft.keys_off = out->len - s;
	if (st->nexcl_keys > 0)
		sift_scope_write(out, st->excl_keys, (uint64) st->nexcl_keys * sizeof(*st->excl_keys));
	sift_scope_write_pad(out);
	ft.years_off = out->len - s;
	if (st->nexcl_years > 0)
		sift_scope_write(out, st->excl_years, (uint64) st->nexcl_years * sizeof(*st->excl_years));
	sift_scope_write_pad(out);
	ft.months_off = out->len - s;
	if (st->nexcl_months > 0)
		sift_scope_write(out, st->excl_months, (uint64) st->nexcl_months * sizeof(*st->excl_months));
	sift_scope_write_pad(out);
	ft.dayblocks_off = out->len - s;
	if (st->nexcl_dbs > 0)
		sift_scope_write(out, st->excl_dbs, (uint64) st->nexcl_dbs * sizeof(*st->excl_dbs));
	sift_scope_write_pad(out);
	sift_scope_write(out, &ft, sizeof(ft));
	sift_emit_end_section(out, dir, nsec, s);

	if (st->excl_keys != NULL)
	{
		pfree(st->excl_keys);
		st->excl_keys = NULL;
	}
	if (st->excl_years != NULL)
	{
		pfree(st->excl_years);
		st->excl_years = NULL;
	}
	if (st->excl_months != NULL)
	{
		pfree(st->excl_months);
		st->excl_months = NULL;
	}
	if (st->excl_dbs != NULL)
	{
		pfree(st->excl_dbs);
		st->excl_dbs = NULL;
	}
}

void
sift_emit_stream_finish(SiftEmitStream *st, SiftEmit *em)
{
	SiftScopeWrite *out = st->out;
	SiftScopeMetaHeader hdr = em->hdr;
	uint64		s,
				pool;
	SiftScopeSection sec;

	SIFT_INVARIANT(st->wide == (hdr.total_granules > SIFT_TOPK_COMPACT_GRANS) &&
				   st->nrings == sift_hdr_rings(&hdr) &&
				   st->has_time == (hdr.time_leaf >= 0) &&
				   st->has_excl == ((hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0),
				   "scope emit stream: header mismatch between begin and finish");
	hdr.flags = (st->wide ? hdr.flags | SIFT_SMETA_TOPK_WIDE : hdr.flags & ~SIFT_SMETA_TOPK_WIDE) | SIFT_SMETA_VAR_TOPK | SIFT_SMETA_TOPK_DELTA;
	hdr.flags = st->off64 ? (hdr.flags | SIFT_SMETA_OFF64) : (hdr.flags & ~SIFT_SMETA_OFF64);

	/* 2. Finish SEC_SCOPE_L1 (payload already streamed directly to out) */
	pool = out->len - st->l1_start;
	sift_scope_write_pad(out);
	if (st->nnodes > 0)
		sift_scope_write(out, st->l1_descs, (uint64) st->nnodes * sizeof(*st->l1_descs));
	if (st->l1_descs != NULL)
	{
		pfree(st->l1_descs);
		st->l1_descs = NULL;
	}
	{
		uint32		f[2] = {st->nnodes, 0};

		sift_scope_write(out, f, sizeof(f));
		sift_scope_write(out, &pool, sizeof(uint64));
	}
	sift_emit_end_section(out, st->dir, &st->nsec, st->l1_start);

	/* 3. SEC_SCOPE_TOPK */
	finish_topk_section(st, out, st->dir, &st->nsec);

	/* 4. SEC_SCOPE_MONTHMAP */
	s = sift_emit_begin_section(out, st->dir, &st->nsec, SEC_SCOPE_MONTHMAP);
	sec = sift_scpool_section(&st->mm_pool);
	sift_scope_stream_range(out, &sec, 0, sec.len);
	sift_scpool_close(&st->mm_pool);
	st->has_mm_pool = false;
	sift_emit_end_section(out, st->dir, &st->nsec, s);

	/* 5. SEC_SCOPE_L2 */
	s = sift_emit_begin_section(out, st->dir, &st->nsec, SEC_SCOPE_L2);
	sec = sift_scpool_section(&st->l2_pool);
	pool = sec.len;
	sift_scope_stream_range(out, &sec, 0, sec.len);
	sift_scpool_close(&st->l2_pool);
	st->has_l2_pool = false;
	sift_scope_write_pad(out);
	if (st->nkeys > 0)
		sift_scope_write(out, st->roots, (uint64) st->nkeys * sizeof(*st->roots));
	if (st->roots != NULL)
	{
		pfree(st->roots);
		st->roots = NULL;
	}
	{
		uint32		f[2] = {st->nkeys, 0};

		sift_scope_write(out, f, sizeof(f));
		sift_scope_write(out, &pool, sizeof(uint64));
	}
	sift_emit_end_section(out, st->dir, &st->nsec, s);

	/* 6 & 7. SEC_SCOPE_L2_YEAR & SEC_SCOPE_DAYBLOCKS */
	if (st->has_time)
	{
		s = sift_emit_begin_section(out, st->dir, &st->nsec, SEC_SCOPE_L2_YEAR);
		sec = sift_scpool_section(&st->year_pool);
		sift_scope_stream_range(out, &sec, 0, sec.len);
		sift_scpool_close(&st->year_pool);
		st->has_year_pool = false;
		sift_scope_write_pad(out);
		pool = out->len - s;
		if (st->nyears > 0)
			sift_scope_write(out, st->year_cells, (uint64) st->nyears * sizeof(*st->year_cells));
		if (st->year_cells != NULL)
		{
			pfree(st->year_cells);
			st->year_cells = NULL;
		}
		{
			uint32		f[2] = {st->nyears, 0};

			sift_scope_write(out, f, sizeof(f));
			sift_scope_write(out, &pool, sizeof(uint64));
		}
		sift_emit_end_section(out, st->dir, &st->nsec, s);

		s = sift_emit_begin_section(out, st->dir, &st->nsec, SEC_SCOPE_DAYBLOCKS);
		sec = sift_scpool_section(&st->day_pool);
		sift_scope_stream_range(out, &sec, 0, sec.len);
		sift_scpool_close(&st->day_pool);
		st->has_day_pool = false;
		sift_scope_write_pad(out);
		pool = out->len - s;
		if (st->ndays > 0)
			sift_scope_write(out, st->day_entries, (uint64) st->ndays * sizeof(*st->day_entries));
		if (st->day_entries != NULL)
		{
			pfree(st->day_entries);
			st->day_entries = NULL;
		}
		{
			uint32		f[2] = {st->ndays, 0};

			sift_scope_write(out, f, sizeof(f));
			sift_scope_write(out, &pool, sizeof(uint64));
		}
		sift_emit_end_section(out, st->dir, &st->nsec, s);
	}

	/* 8. SEC_SCOPE_EXCL */
	if (st->has_excl)
		finish_excl_section(st, out, st->dir, &st->nsec);

	/* 9..16 + Trailer */
	sift_emit_tail_sections(out, st->dir, &st->nsec, em, &hdr, st->nkeys, st->nnodes, st->keydir, st->nkeydir);

	st->closed = true;
	free_all_arrays(st);
	close_all_pools(st);
	MemoryContextDelete(st->mcxt);
}

void
sift_emit_stream_abort(SiftEmitStream *st)
{
	if (st == NULL || st->closed)
		return;
	st->closed = true;
	free_all_arrays(st);
	close_all_pools(st);
	MemoryContextDelete(st->mcxt);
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
		rec->nodes = NULL;
	}
	if (rec->from == NULL)
	{
		if (rec->topk != NULL)
			pfree((void *) rec->topk);
		if (rec->monthmap != NULL)
			pfree((void *) rec->monthmap);
		if (rec->l2block != NULL)
			pfree((void *) rec->l2block);
	}
	if (rec->l2_years != NULL)
	{
		sift_syear_free(rec->l2_years);
		pfree(rec->l2_years);
		rec->l2_years = NULL;
	}
	if (rec->l2_days != NULL)
	{
		sift_sday_free(rec->l2_days);
		pfree(rec->l2_days);
		rec->l2_days = NULL;
	}
	if (rec->excl != NULL)
	{
		sift_scube_free(&rec->excl->all);
		sift_syear_free(&rec->excl->years);
		sift_smonth_free(&rec->excl->months);
		sift_sday_free(&rec->excl->days);
		pfree(rec->excl);
		rec->excl = NULL;
	}
	memset(rec, 0, sizeof(*rec));
}
