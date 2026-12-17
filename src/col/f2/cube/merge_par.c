/*
 * col/f2/cube/merge_par.c - shared parallel key-range scope merge engine (merge_par.h).
 *
 * Leader partitions [0, pm->nkeys) into skew-weighted contiguous key-range items (a key weighs its nodes and
 * months, four times when several sources hold it), isolating heavy keys (> total / (2 * np)) into 1-key items and sorting the work-steal order by
 * descending weight so mega-keys start at T=0. Participants steal items via atomic counter,
 * stream-merge each key range into a per-item SharedFileSet shard with O(1) L1 RAM, and
 * after the barrier the leader stitches shards 0..nitems-1 in ascending key order by copying
 * raw section payloads and patching only running base offsets.
 */
/* check-memory: allow-allocs bounded per-source cursor arrays (<= SIFT_SCOPE_PAR_MERGE_MAX_SRC) and fixed 64 KiB stitch buffers */
#include "postgres.h"

#include "miscadmin.h"
#include "port/atomics.h"
#include "storage/buffile.h"
#include "storage/fd.h"
#include "storage/sharedfileset.h"
#include "utils/memutils.h"

#include "core/bounds.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/ent_month_int.h"
#include "col/f2/cube/merge_par.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/scope/handoff.h"
#include "core/errctx.h"
#include "core/memtrack.h"
#include "core/tempfile.h"

#define SHARD_IO_BUF		(64 * 1024)
#define SHARD_DESC_BATCH	256
#define SHARD_ROOT_BATCH	64
#define SHARD_POOL_CAP		SIFT_EMIT_STREAM_POOL_CAP
#define SHARD_MIN_SLOT		(64 * 1024)

#ifdef SIFT_TESTING
void		(*sift_scope_par_merge_stitch_hook) (uint32 shard_idx,
												 const struct SiftEmitStreamStitch *info) = NULL;
#endif

static void
shard_name(char *buf, const char *prefix, uint32 idx)
{
	snprintf(buf, MAXPGPATH, "%s.%u", prefix, idx);
}

static int32
shard_slot_acquire(SiftScopeParMergePlan *plan)
{
	int32		slot = -1;
	if (plan->pool_nslots == 0)
		return -1;
	SpinLockAcquire(&plan->pool_lock);
	if (plan->pool_free_n > 0)
		slot = (int32) plan->pool_free[--plan->pool_free_n];
	else if (plan->pool_next < plan->pool_nslots)
		slot = (int32) plan->pool_next++;
	SpinLockRelease(&plan->pool_lock);
	return slot;
}

static void
shard_slot_release(SiftScopeParMergePlan *plan, int32 slot)
{
	if (slot < 0 || (uint32) slot >= plan->pool_nslots)
		return;
	SpinLockAcquire(&plan->pool_lock);
	Assert(plan->pool_free_n < plan->pool_nslots);
	plan->pool_free[plan->pool_free_n++] = (uint32) slot;
	SpinLockRelease(&plan->pool_lock);
}

static void
shard_copy_to_write(SiftHandoffReader *hr, uint64 off, uint64 len, SiftScopeWrite *dst, char *buf, uint32 cap)
{
	while (len > 0)
	{
		uint32		take = (uint32) Min((uint64) cap, len);
		CHECK_FOR_INTERRUPTS();
		sift_handoff_read(hr, off, take, buf);
		sift_scope_write(dst, buf, take);
		off += take;
		len -= take;
	}
}

typedef struct OrderSortCtx
{
	const SiftScopeParMergeItem *items;
} OrderSortCtx;

static int
order_desc_cmp(const void *a, const void *b, void *arg)
{
	const OrderSortCtx *ctx = arg;
	uint32		ia = *(const uint32 *) a;
	uint32		ib = *(const uint32 *) b;
	uint64		wa = ctx->items[ia].weight;
	uint64		wb = ctx->items[ib].weight;
	if (wa != wb)
		return wa > wb ? -1 : 1;
	return ia < ib ? -1 : (ia > ib ? 1 : 0);
}

/* The merge cost of key o: its nodes and months in every source that holds it, four times over when several hold it (a join, not a copy) */
static uint64
key_weight(const SiftScopeMergeJob *job, uint32 o, uint32 *cursor, SiftScopeL2Root *rbuf)
{
	const int64 key = sift_spm_key_of(job->pm, o);
	uint64		w = 0;
	uint32		nhave = 0;
	for (uint32 s = 0; s < job->nsrc; s++)
	{
		const SiftScopeMeta *m = job->src[s].meta;
		const SiftScopeL2Root *r = cursor[s] < m->hdr.nkeys ? sift_scope_root_at(m, cursor[s], &rbuf[s]) : NULL;
		if (r != NULL && r->scope_key == key)
		{
			w += (uint64) Max(r->l1_count, 1) + r->nmonths;
			nhave++;
			cursor[s]++;
		}
	}
	return nhave > 1 ? 4 * w : w;
}

bool
sift_scope_par_merge_plan(const SiftScopeMergeJob *job, int np, SiftScopeParMergePlan *plan)
{
	const SiftScopeMeta *m0;
	uint64		total_l1 = 0;
	uint64		total_w = 0;
	uint64		total_l0 = 0;
	uint64		heavy_thresh;
	uint64		rem_w;
	uint32		target_items;
	uint32		max_items;
	uint32		total_grans;
	uint32		cursor[SIFT_SCOPE_PAR_MERGE_MAX_SRC] = {0};
	SiftScopeL2Root rbuf[SIFT_SCOPE_PAR_MERGE_MAX_SRC];
	uint32		nitems = 0;
	uint32		active_items = 0;
	uint32		cur_lo = 0;
	uint64		cur_w = 0;
	memset(plan, 0, sizeof(*plan));
	if (np < 2 || job == NULL || job->pm == NULL || job->spec == NULL ||
		job->nsrc == 0 || job->nsrc > SIFT_SCOPE_PAR_MERGE_MAX_SRC)
		return false;
	for (uint32 s = 0; s < job->nsrc; s++)
	{
		const SiftScopeMeta *m = job->src[s].meta;
		plan->slice_base[s] = (uint32) total_l0;
		total_l0 += m->hdr.nl0_slices;
		total_l1 += m->hdr.nl1_nodes;
	}
	if (total_l0 >= SIFT_SCOPE_INLINE_SCAN)
		return false;
	m0 = job->src[0].meta;
	total_grans = sift_scope_merge_granules(job);
	plan->nsrc = job->nsrc;
	plan->nkeys = job->pm->nkeys;
	plan->nrings = m0->ntopk_rings;
	plan->wide = total_grans > SIFT_TOPK_COMPACT_GRANS;
	for (uint32 r = 0; r < plan->nrings; r++)
		plan->depth[r] = sift_scope_ring_depth(job->spec, job->pm->nkeys, r);
	max_items = Min((uint32) SIFT_SCOPE_PAR_MERGE_MAX_ITEMS, job->pm->nkeys);
	target_items = Min(max_items, (uint32) (12 * np));
	pg_atomic_init_u32(&plan->next_order, 0);
	plan->em_ranges = sift_em_split(job, plan->em_cuts, Min((uint32) np, job->nsrc));
	if (target_items < 2 || total_l1 < 64)
		return plan->em_ranges > 0;
	for (uint32 o = 0; o < job->pm->nkeys; o++)
	{
		CHECK_FOR_INTERRUPTS();
		total_w += key_weight(job, o, cursor, rbuf);
	}
	memset(cursor, 0, sizeof(cursor));
	heavy_thresh = Max((uint64) 1, total_w / (uint64) (2 * np));
	rem_w = total_w;
	for (uint32 o = 0; o < job->pm->nkeys; o++)
	{
		uint32		rem_slots = nitems < target_items ? target_items - nitems : 1;
		uint64		target_w = Max((uint64) 1, (rem_w + rem_slots - 1) / rem_slots);
		uint64		w;
		CHECK_FOR_INTERRUPTS();
		w = key_weight(job, o, cursor, rbuf);
		rem_w = w < rem_w ? rem_w - w : 0;
		if (w > heavy_thresh)
		{
			if (o > cur_lo && (nitems + 2 < max_items || (nitems + 2 == max_items && o + 1 == job->pm->nkeys)))
			{
				plan->items[nitems++] = (SiftScopeParMergeItem) {cur_lo, o, cur_w};
				plan->items[nitems++] = (SiftScopeParMergeItem) {o, o + 1, w};
				cur_lo = o + 1;
				cur_w = 0;
			}
			else if (o == cur_lo && (nitems + 1 < max_items || o + 1 == job->pm->nkeys))
			{
				plan->items[nitems++] = (SiftScopeParMergeItem) {o, o + 1, w};
				cur_lo = o + 1;
				cur_w = 0;
			}
			else
				cur_w += w;
		}
		else if (cur_w > 0 && cur_w + w > target_w && nitems + 1 < max_items)
		{
			plan->items[nitems++] = (SiftScopeParMergeItem) {cur_lo, o, cur_w};
			cur_lo = o;
			cur_w = w;
		}
		else
		{
			cur_w += w;
			if (cur_w >= target_w && o + 1 < job->pm->nkeys && nitems + 1 < max_items)
			{
				plan->items[nitems++] = (SiftScopeParMergeItem) {cur_lo, o + 1, cur_w};
				cur_lo = o + 1;
				cur_w = 0;
			}
		}
	}
	Assert(cur_lo == job->pm->nkeys || nitems < max_items);
	if (cur_lo < job->pm->nkeys)
		plan->items[nitems++] = (SiftScopeParMergeItem) {cur_lo, job->pm->nkeys, cur_w};
	for (uint32 i = 0; i < nitems; i++)
		if (plan->items[i].weight > 0)
			active_items++;
	if (active_items < 2)
		return plan->em_ranges > 0;
	plan->nitems = nitems;
	plan->active_items = active_items;
	for (uint32 i = 0; i < nitems; i++)
		plan->order[i] = i;
	{
		OrderSortCtx sctx = {.items = plan->items};
		qsort_arg(plan->order, nitems, sizeof(uint32), order_desc_cmp, &sctx);
	}
	return true;
}

void
sift_scope_par_merge_set_handoff(SiftScopeParMergePlan *plan, uint64 shm_cap)
{
	const uint32 max_shards = SIFT_SCOPE_PAR_MERGE_MAX_ITEMS + SIFT_SCOPE_PAR_MERGE_MAX_SRC;
	const uint32 total_shards = plan->active_items + plan->em_ranges;
	uint32		nslots;
	plan->pool_nslots = 0;
	plan->pool_next = 0;
	plan->pool_free_n = 0;
	plan->pool_slot_cap = 0;
	if (total_shards == 0 || shm_cap < 4096)
		return;
	nslots = (uint32) Min((uint64) total_shards, Max((uint64) 1, shm_cap / SHARD_MIN_SLOT));
	if (nslots > max_shards)
		nslots = max_shards;
	plan->pool_slot_cap = TYPEALIGN_DOWN(MAXIMUM_ALIGNOF, shm_cap / nslots);
	if (plan->pool_slot_cap == 0)
		return;
	SpinLockInit(&plan->pool_lock);
	plan->pool_nslots = nslots;
}

static void
merge_members(const SiftScopeMergeJob *job, const SiftScopeParMergePlan *plan, uint32 range,
			  SiftScopeWrite *wr, uint64 pool_limit, SiftScopePoolBudget *budget)
{
	SiftScopeSection secs[SIFT_SCOPE_PAR_MERGE_MAX_SRC];
	const int64 *lo = range == 0 ? NULL : &plan->em_cuts[range];
	const int64 *hi = range + 1 == plan->em_ranges ? NULL : &plan->em_cuts[range + 1];
	sift_phase_visit(sift_resource_id(scope_build_members, merge_members_visits, count));
	for (uint32 s = 0; s < job->nsrc; s++)
		secs[s] = job->src[s].meta->entity_month;
	sift_em_merge_range_budget(secs, job->nsrc, lo, hi, wr, pool_limit, budget);
}

void
sift_scope_par_merge_worker(const SiftScopeMergeJob *job, SiftScopeParMergePlan *plan,
							SharedFileSet *fs, const char *prefix, char *shm)
{
	const SiftScopeMeta *m0 = job->src[0].meta;
	const bool	has_time = m0->hdr.time_leaf >= 0;
	const bool	has_excl = (m0->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;
	const Size	part_budget = job->spec->mem_budget > 0 ? job->spec->mem_budget :
		sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, (int) Max(job->nsrc, 1U), 1);
	const uint64 base_lim = job->spec->pool_limit != 0 ? job->spec->pool_limit :
		sift_scope_inline_pool_cap((uint64) sift_mem_pool_cap(part_budget, 16));
	const uint64 shard_lim = Max((uint64) BLCKSZ, Min(base_lim, (uint64) SHARD_POOL_CAP));
	MemoryContext wcx = sift_mem_allocset_exact_create(CurrentMemoryContext, "scope par merge worker");
	SiftScopePoolBudget local_budget = {.limit = part_budget, .live_cx = wcx};
	SiftScopePoolBudget *pb = job->spec->pool_budget != NULL ? job->spec->pool_budget : &local_budget;
	for (;;)
	{
		uint32		ord = pg_atomic_fetch_add_u32(&plan->next_order, 1);
		uint32		idx;
		const SiftScopeParMergeItem *it;
		char		name[MAXPGPATH];
		SiftHandoffWriter hw = {0};
		volatile int32 slot = -1;
		SiftEmitStream *volatile st = NULL;
		SiftScopeWrite wr;
		SiftParShardFooter ft;
		MemoryContext old;
		if (ord >= plan->nitems + plan->em_ranges)
			break;
		CHECK_FOR_INTERRUPTS();
		idx = ord < plan->nitems ? plan->order[ord] : ord;
		it = idx < plan->nitems ? &plan->items[idx] : NULL;
		if (it != NULL && it->weight == 0)
		{
			plan->shard_len[idx] = (SiftHandoffLen) {0};
			plan->shard_slot[idx] = 0;
			continue;
		}
		old = MemoryContextSwitchTo(wcx);
		shard_name(name, prefix, idx);
		if (shm != NULL && plan->pool_nslots > 0)
			slot = shard_slot_acquire(plan);
		PG_TRY();
		{
			char	   *slot_shm = slot >= 0 ? shm + (uint64) slot * plan->pool_slot_cap : NULL;
			uint64		slot_cap = slot >= 0 ? plan->pool_slot_cap : 0;
			SiftHandoffLen len;
			sift_handoff_writer_init(&hw, slot_shm, slot_cap, fs, name, wcx);
			wr = (SiftScopeWrite) {.append = sift_handoff_write, .arg = &hw, .len = 0};
			if (it == NULL)
				merge_members(job, plan, idx - plan->nitems, &wr, shard_lim, pb);
			else
			{
				st = sift_emit_stream_shard_begin(&wr, plan->wide, plan->nrings, has_time, has_excl, shard_lim);
				sift_emit_stream_set_budget(st, pb);
				sift_emit_stream_share_room(st, part_budget);
				sift_scope_merge_key_range(job, plan->slice_base, plan->depth, plan->nrings,
										   plan->wide, it->key_lo, it->key_hi, st, wcx);
				sift_emit_stream_shard_finish(st, &wr, &ft);
				st = NULL;
			}
			len = sift_handoff_finish(&hw);
			if (slot >= 0 && len.shm_len == 0)
			{
				shard_slot_release(plan, slot);
				slot = -1;
			}
			plan->shard_slot[idx] = slot >= 0 ? (uint16) (slot + 1) : 0;
			plan->shard_len[idx] = len;
			slot = -1;
		}
		PG_CATCH();
		{
			ErrorData  *e = sift_error_take(old);
			sift_emit_stream_abort(st);
			sift_buffile_close_unwind(&hw.file);
			if (slot >= 0)
				shard_slot_release(plan, slot);
			sift_error_rethrow(e);
		}
		PG_END_TRY();
		MemoryContextSwitchTo(old);
		sift_mem_reset_release(wcx);
		if (it != NULL && job->range_done != NULL)
			job->range_done();
	}
	sift_mem_delete_release(wcx);
}

static void
stitch_l1_nodes(SiftHandoffReader *hr, const SiftParShardFooter *ft, SiftEmitStream *st,
				const SiftEmitStreamStitch *info, uint32 key_ord_base, uint32 l1_node_base,
				char *io_buf)
{
	const bool	shard_off64 = (ft->flags & SIFT_PAR_SHARD_L1_OFF64) != 0;
	uint64		l1_byte_base;
	uint32		done = 0;
	if (ft->nnodes == 0)
		return;
	sift_scope_write_pad(info->out);
	l1_byte_base = info->out->len - info->l1_start;
	shard_copy_to_write(hr, ft->l1_off, ft->l1_len, info->out, io_buf, SHARD_IO_BUF);
	while (done < ft->nnodes)
	{
		SiftScopeL1Node nodes[SHARD_DESC_BATCH];
		uint32		his[SHARD_DESC_BATCH];
		uint32		take = Min(ft->nnodes - done, (uint32) SHARD_DESC_BATCH);
		CHECK_FOR_INTERRUPTS();
		sift_handoff_read(hr, ft->l1_desc_off + (uint64) done * sizeof(SiftScopeL1Node),
						  (uint64) take * sizeof(SiftScopeL1Node), nodes);
		if (shard_off64)
			sift_handoff_read(hr, ft->l1_hi_off + (uint64) done * sizeof(uint32),
							  (uint64) take * sizeof(uint32), his);
		for (uint32 i = 0; i < take; i++)
		{
			SiftScopeL1Node d = nodes[i];
			const uint32 local_hi = shard_off64 ? his[i] : 0;
			const uint64 local_at = ((uint64) local_hi << 32) | d.ref_off;
			const uint32 old_base = (d.flags & SIFT_L1_REL_OFF) != 0 ? 0 : d.ref_off;
			const uint32 blen = (uint32) (sift_block_end(&d) - old_base);
			const uint64 new_at = l1_byte_base + local_at;
			uint32		new_hi = 0;
			bool		need_off64 = false;
			d.node_id += l1_node_base;
			d.key_ordinal += key_ord_base;
			if (new_at + blen <= UINT32_MAX)
			{
				d.flags = (d.flags & ~SIFT_L1_REL_OFF) | SIFT_L1_CELL_REL;
				d.ref_off = (uint32) new_at;
				if (d.bloom_len > 0)
					d.bloom_off = (uint32) (new_at + (d.bloom_off - old_base));
				d.all_cube_off = (uint32) (new_at + (d.all_cube_off - old_base));
				if (d.nmonths > 0)
					d.month_dir_off = (uint32) (new_at + (d.month_dir_off - old_base));
				if (d.day_len > 0)
					d.day_off = (uint32) (new_at + (d.day_off - old_base));
				if (d.excl_len > 0)
					d.excl_off = (uint32) (new_at + (d.excl_off - old_base));
			}
			else
			{
				d.flags |= SIFT_L1_REL_OFF | SIFT_L1_CELL_REL;
				d.ref_off = (uint32) new_at;
				if (d.bloom_len > 0)
					d.bloom_off = d.bloom_off - old_base;
				d.all_cube_off = d.all_cube_off - old_base;
				if (d.nmonths > 0)
					d.month_dir_off = d.month_dir_off - old_base;
				if (d.day_len > 0)
					d.day_off = d.day_off - old_base;
				if (d.excl_len > 0)
					d.excl_off = d.excl_off - old_base;
				new_hi = (uint32) (new_at >> 32);
				need_off64 = true;
			}
			sift_emit_stream_stitch_l1_desc(st, &d, new_hi, need_off64);
		}
		done += take;
	}
}

static void
stitch_roots_and_topk(SiftHandoffReader *hr, const SiftParShardFooter *ft, SiftEmitStream *st,
					  const SiftEmitStreamStitch *info, uint32 l1_node_base,
					  uint64 mm_byte_base, uint64 l2_byte_base,
					  char **topk_buf, uint32 *topk_cap)
{
	uint64		topk_pos = 0;
	uint32		done = 0;
	while (done < ft->nkeys)
	{
		SiftScopeL2Root roots[SHARD_ROOT_BATCH];
		uint32		tlens[SHARD_ROOT_BATCH];
		uint32		take = Min(ft->nkeys - done, (uint32) SHARD_ROOT_BATCH);
		uint32		batch_topk = 0;
		uint32		toff = 0;
		CHECK_FOR_INTERRUPTS();
		sift_handoff_read(hr, ft->root_off + (uint64) done * sizeof(SiftScopeL2Root),
						  (uint64) take * sizeof(SiftScopeL2Root), roots);
		for (uint32 i = 0; i < take; i++)
		{
			tlens[i] = (roots[i].flags & SIFT_L2_HAS_TOPK) ?
				sift_rings_bytes(&roots[i], info->nrings, info->wide) : 0;
			batch_topk += tlens[i];
		}
		if (batch_topk > 0)
		{
			if (batch_topk > *topk_cap)
			{
				*topk_cap = batch_topk;
				*topk_buf = *topk_buf == NULL ? palloc(*topk_cap) : repalloc(*topk_buf, *topk_cap);
			}
			sift_handoff_read(hr, ft->topk_off + topk_pos, batch_topk, *topk_buf);
			topk_pos += batch_topk;
		}
		for (uint32 i = 0; i < take; i++)
		{
			SiftScopeL2Root r = roots[i];
			bool		need_off64 = false;
			r.l1_first += l1_node_base;
			if (r.flags & SIFT_L2_HAS_MONTHMAP)
			{
				uint64		local_mm = ((uint64) ((uint32) r.reserved1[1]) << 32) | r.monthmap_off;
				uint64		new_mm = mm_byte_base + local_mm;
				r.monthmap_off = (uint32) new_mm;
				r.reserved1[1] = (r.reserved1[1] & ~UINT64CONST(0xFFFFFFFF)) | (new_mm >> 32);
				if (new_mm > UINT32_MAX)
					need_off64 = true;
			}
			if (r.all_cube_len > 0 || r.nmonths > 0)
			{
				const uint32 old_base = (r.flags & SIFT_L2_REL_OFF) != 0 ? 0 : r.all_cube_off;
				const uint64 l2_end = r.nmonths > 0 ?
					(uint64) r.month_dir_off + (uint64) r.nmonths * sizeof(SiftScopeMonthCell) :
					(uint64) old_base + r.all_cube_len;
				const uint32 l2_blen = (uint32) (l2_end - old_base);
				const uint64 new_l2 = l2_byte_base + sift_scope_l2_base(&r);

				if (new_l2 + l2_blen <= UINT32_MAX)
				{
					r.flags = (r.flags & ~SIFT_L2_REL_OFF) | SIFT_L2_CELL_REL;
					r.all_cube_off = (uint32) new_l2;
					if (r.nmonths > 0)
						r.month_dir_off = (uint32) (new_l2 + (r.month_dir_off - old_base));
					r.reserved1[1] &= UINT64CONST(0xFFFFFFFF);
				}
				else
				{
					r.flags |= SIFT_L2_REL_OFF | SIFT_L2_CELL_REL;
					r.all_cube_off = (uint32) new_l2;
					if (r.nmonths > 0)
						r.month_dir_off = r.month_dir_off - old_base;
					r.reserved1[1] = (r.reserved1[1] & UINT64CONST(0xFFFFFFFF)) | ((new_l2 >> 32) << 32);
					need_off64 = true;
				}
			}
			sift_emit_stream_stitch_root(st, &r, tlens[i] > 0 ? *topk_buf + toff : NULL, tlens[i], need_off64);
			toff += tlens[i];
		}
		done += take;
	}
	SIFT_INVARIANT(topk_pos == ft->topk_len, "scope parallel merge: topk shard length mismatch");
}

/* The descriptors of a shard appended to dst_pool: each an elem-byte record that starts with a uint32 key ordinal and holds a uint64 byte offset at off_at */
static void
stitch_descs(SiftHandoffReader *hr, uint64 desc_off, uint32 n, Size elem, Size off_at,
			 SiftScopePool *dst_pool, uint32 *dst_count, uint32 key_ord_base, uint64 byte_base)
{
	uint64		buf[SHARD_DESC_BATCH * 4];

	Assert(elem <= sizeof(buf) / SHARD_DESC_BATCH);
	for (uint32 done = 0, take; done < n; done += take)
	{
		take = Min(n - done, (uint32) SHARD_DESC_BATCH);
		CHECK_FOR_INTERRUPTS();
		sift_handoff_read(hr, desc_off + (uint64) done * elem, (uint64) take * elem, buf);
		for (uint32 i = 0; i < take; i++)
		{
			char	   *e = (char *) buf + i * elem;

			*(uint32 *) e += key_ord_base;
			*(uint64 *) (e + off_at) += byte_base;
		}
		sift_scpool_append(dst_pool, buf, (uint64) take * elem);
	}
	*dst_count += n;
}

static void
stitch_excl(SiftHandoffReader *hr, const SiftParShardFooter *ft, const SiftEmitStreamStitch *info,
			uint32 key_ord_base, char *io_buf)
{
	uint64		excl_base = info->excl_wr->len;
	uint32		year_base = *info->nexcl_years;
	uint32		month_base = *info->nexcl_months;
	uint32		done = 0;

	shard_copy_to_write(hr, ft->excl_off, ft->excl_len, info->excl_wr, io_buf, SHARD_IO_BUF);
	if (ft->nexcl_keys > 0)
	{
		while (done < ft->nexcl_keys)
		{
			SiftScopeExclKey keys[SHARD_DESC_BATCH];
			uint32		take = Min(ft->nexcl_keys - done, (uint32) SHARD_DESC_BATCH);

			CHECK_FOR_INTERRUPTS();
			sift_handoff_read(hr, ft->excl_key_off + (uint64) done * sizeof(SiftScopeExclKey),
							  (uint64) take * sizeof(SiftScopeExclKey), keys);
			for (uint32 i = 0; i < take; i++)
			{
				keys[i].key_ord += key_ord_base;
				keys[i].all_off += excl_base;
				keys[i].year_dir_off += year_base;
				keys[i].month_dir_off += month_base;
			}
			sift_scpool_append(info->excl_key_pool, keys, (uint64) take * sizeof(SiftScopeExclKey));
			done += take;
		}
		*info->nexcl_keys += ft->nexcl_keys;
	}
	stitch_descs(hr, ft->excl_year_off, ft->nexcl_years, sizeof(SiftScopeYearCell), offsetof(SiftScopeYearCell, cube_off),
				 info->excl_year_pool, info->nexcl_years, key_ord_base, excl_base);
	if (ft->nexcl_months > 0)
	{
		done = 0;
		while (done < ft->nexcl_months)
		{
			SiftScopeExclMonthCell cells[SHARD_DESC_BATCH];
			uint32		take = Min(ft->nexcl_months - done, (uint32) SHARD_DESC_BATCH);

			CHECK_FOR_INTERRUPTS();
			sift_handoff_read(hr, ft->excl_month_off + (uint64) done * sizeof(SiftScopeExclMonthCell),
							  (uint64) take * sizeof(SiftScopeExclMonthCell), cells);
			for (uint32 i = 0; i < take; i++)
				cells[i].cube_off += excl_base;
			sift_scpool_append(info->excl_month_pool, cells, (uint64) take * sizeof(SiftScopeExclMonthCell));
			done += take;
		}
		*info->nexcl_months += ft->nexcl_months;
	}
	stitch_descs(hr, ft->excl_db_off, ft->nexcl_dbs, sizeof(SiftScopeDayBlockEntry), offsetof(SiftScopeDayBlockEntry, off),
				 info->excl_db_pool, info->nexcl_dbs, key_ord_base, excl_base);
}

static uint32
rebind_one_cube(const SiftScopeSection *lr_sec, uint64 off, uint32 len, SiftScopeWrite *dst, SiftOptWriters *opt)
{
	StringInfoData cb;
	uint32		out_len;

	if (len == 0)
		return 0;
	initStringInfo(&cb);
	sift_opt_rebind_cube(&cb, NULL, lr_sec, off, len, opt);
	out_len = (uint32) cb.len;
	if (out_len > 0)
		sift_scope_write(dst, cb.data, out_len);
	pfree(cb.data);
	return out_len;
}

static void
rebind_l2_root(const SiftScopeSection *lr_sec, uint64 l2_sec_off, SiftScopeL2Root *r,
			   SiftScopeWrite *l2_wr, SiftOptWriters *opt, bool *need_off64)
{
	const uint64 src_lo = l2_sec_off + sift_scope_l2_base(r);
	const uint64 base = (r->flags & SIFT_L2_REL_OFF) != 0 ? src_lo : l2_sec_off;
	const uint64 cbase = (r->flags & (SIFT_L2_REL_OFF | SIFT_L2_CELL_REL)) != 0 ? src_lo : l2_sec_off;
	const uint64 orig_all_abs = (r->flags & SIFT_L2_REL_OFF) != 0 ? src_lo : l2_sec_off + r->all_cube_off;
	const uint32 orig_all_len = r->all_cube_len;
	StringInfoData blk;
	uint64		new_l2;
	uint32		mdir_rel = 0;

	initStringInfo(&blk);
	if (orig_all_len > 0)
		sift_opt_rebind_cube(&blk, NULL, lr_sec, orig_all_abs, orig_all_len, opt);
	r->all_cube_len = (uint32) blk.len;
	if (r->nmonths > 0)
		mdir_rel = sift_opt_rebind_months(NULL, lr_sec, base + r->month_dir_off, r->nmonths, cbase,
										  orig_all_abs, orig_all_len, 0, r->all_cube_len, opt, &blk);
	sift_scope_write_pad(l2_wr);
	new_l2 = l2_wr->len;
	sift_scope_write(l2_wr, blk.data, (uint64) blk.len);
	if (new_l2 + (uint64) blk.len <= UINT32_MAX)
	{
		r->flags = (r->flags & ~SIFT_L2_REL_OFF) | SIFT_L2_CELL_REL;
		r->all_cube_off = (uint32) new_l2;
		r->month_dir_off = r->nmonths > 0 ? (uint32) (new_l2 + mdir_rel) : 0;
		r->reserved1[1] &= UINT64CONST(0xFFFFFFFF);
	}
	else
	{
		r->flags |= SIFT_L2_REL_OFF | SIFT_L2_CELL_REL;
		r->all_cube_off = (uint32) new_l2;
		r->month_dir_off = r->nmonths > 0 ? mdir_rel : 0;
		r->reserved1[1] = (r->reserved1[1] & UINT64CONST(0xFFFFFFFF)) | ((new_l2 >> 32) << 32);
		*need_off64 = true;
	}
	pfree(blk.data);
}

typedef struct OptCellCursor
{
	SiftHandoffReader *hr;
	const SiftScopeSection *hr_sec;
	uint64		desc_off;
	uint64		data_off;
	uint32		total;
	uint32		pos;
	SiftScopeWrite *dst_wr;
	SiftScopePool *dst_pool;
	uint32	   *dst_cnt;
	SiftOptWriters *opt;
} OptCellCursor;

static void
opt_drain_year_cells(OptCellCursor *c, uint32 key_ord_base, uint32 want_k, uint32 end_pos, bool by_key)
{
	while (c->pos < c->total && (by_key || c->pos < end_pos))
	{
		SiftScopeYearCell cell;

		sift_handoff_read(c->hr, c->desc_off + (uint64) c->pos * sizeof(cell), sizeof(cell), &cell);
		if (by_key && cell.key_ord != want_k)
			break;
		const uint64 orig_off = cell.cube_off;

		cell.key_ord += key_ord_base;
		cell.cube_off = c->dst_wr->len;
		cell.cube_len = rebind_one_cube(c->hr_sec, c->data_off + orig_off, cell.cube_len, c->dst_wr, c->opt);
		sift_scpool_append(c->dst_pool, &cell, sizeof(cell));
		(*c->dst_cnt)++;
		c->pos++;
	}
}

static void
stitch_opt_excl_dbs(SiftHandoffReader *hr, const SiftParShardFooter *ft, const SiftEmitStreamStitch *info,
					uint32 key_ord_base, char *io_buf)
{
	for (uint32 i = 0; i < ft->nexcl_dbs; i++)
	{
		SiftScopeDayBlockEntry db;
		uint64		new_off;

		sift_handoff_read(hr, ft->excl_db_off + (uint64) i * sizeof(db), sizeof(db), &db);
		new_off = info->excl_wr->len;
		shard_copy_to_write(hr, ft->excl_off + db.off, db.len, info->excl_wr, io_buf, SHARD_IO_BUF);
		db.key_ord += key_ord_base;
		db.off = new_off;
		sift_scpool_append(info->excl_db_pool, &db, sizeof(db));
	}
	*info->nexcl_dbs += ft->nexcl_dbs;
}

static void
stitch_opt_shard(SiftHandoffReader *hr, uint64 raw_len, const SiftParShardFooter *ft, SiftEmitStream *st,
				 const SiftEmitStreamStitch *info, SiftOptWriters *opt,
				 uint32 key_ord_base, uint32 l1_node_base, uint64 mm_byte_base,
				 char **topk_buf, uint32 *topk_cap, char *io_buf)
{
	const SiftScopeSection hr_sec = {.len = raw_len, .read = sift_handoff_read, .arg = hr};
	uint64		topk_pos = 0;
	uint32		ek_pos = 0, em_pos = 0;
	OptCellCursor y_cur = {hr, &hr_sec, ft->year_desc_off, ft->year_off, info->has_time ? ft->nyears : 0, 0,
						   info->year_wr, info->year_desc_pool, info->nyears, opt};
	OptCellCursor ey_cur = {hr, &hr_sec, ft->excl_year_off, ft->excl_off, info->has_excl ? ft->nexcl_years : 0, 0,
							info->excl_wr, info->excl_year_pool, info->nexcl_years, opt};

	for (uint32 k = 0; k < ft->nkeys; k++)
	{
		SiftScopeL2Root r;
		uint32		tlen;
		bool		need_off64 = false;

		CHECK_FOR_INTERRUPTS();
		sift_handoff_read(hr, ft->root_off + (uint64) k * sizeof(r), sizeof(r), &r);
		tlen = (r.flags & SIFT_L2_HAS_TOPK) ? sift_rings_bytes(&r, info->nrings, info->wide) : 0;
		if (tlen > *topk_cap)
		{
			*topk_cap = Max(tlen, (uint32) 4096);
			*topk_buf = *topk_buf == NULL ? palloc(*topk_cap) : repalloc(*topk_buf, *topk_cap);
		}
		if (tlen > 0)
			sift_handoff_read(hr, ft->topk_off + topk_pos, tlen, *topk_buf);
		topk_pos += tlen;
		r.l1_first += l1_node_base;
		if (r.flags & SIFT_L2_HAS_MONTHMAP)
		{
			const uint64 new_mm = mm_byte_base + ((((uint64) ((uint32) r.reserved1[1])) << 32) | r.monthmap_off);

			r.monthmap_off = (uint32) new_mm;
			r.reserved1[1] = (r.reserved1[1] & ~UINT64CONST(0xFFFFFFFF)) | (new_mm >> 32);
			if (new_mm > UINT32_MAX)
				need_off64 = true;
		}
		if ((r.all_cube_len > 0 || r.nmonths > 0) && !(r.flags & SIFT_L2_PART_LOCAL))
			rebind_l2_root(&hr_sec, ft->l2_off, &r, info->l2_wr, opt, &need_off64);
		sift_emit_stream_stitch_root(st, &r, tlen > 0 ? *topk_buf : NULL, tlen, need_off64);
		opt_drain_year_cells(&y_cur, key_ord_base, k, 0, true);
		if (info->has_excl && ek_pos < ft->nexcl_keys)
		{
			SiftScopeExclKey ek;

			sift_handoff_read(hr, ft->excl_key_off + (uint64) ek_pos * sizeof(ek), sizeof(ek), &ek);
			if (ek.key_ord == k)
			{
				const uint32 old_y_end = ek.year_dir_off + ek.nyears;
				const uint32 old_m_end = ek.month_dir_off + ek.nmonths;

				const uint64 orig_all_off = ek.all_off;

				ek.key_ord += key_ord_base;
				ek.all_off = info->excl_wr->len;
				ek.all_len = rebind_one_cube(&hr_sec, ft->excl_off + orig_all_off, ek.all_len, info->excl_wr, opt);
				ek.year_dir_off = *info->nexcl_years;
				ek.month_dir_off = *info->nexcl_months;
				opt_drain_year_cells(&ey_cur, key_ord_base, k, old_y_end, false);
				while (em_pos < ft->nexcl_months && em_pos < old_m_end)
				{
					SiftScopeExclMonthCell em;

					sift_handoff_read(hr, ft->excl_month_off + (uint64) em_pos * sizeof(em), sizeof(em), &em);
					const uint64 orig_em_off = em.cube_off;

					em.cube_off = info->excl_wr->len;
					em.cube_len = rebind_one_cube(&hr_sec, ft->excl_off + orig_em_off, em.cube_len, info->excl_wr, opt);
					sift_scpool_append(info->excl_month_pool, &em, sizeof(em));
					(*info->nexcl_months)++;
					em_pos++;
				}
				sift_scpool_append(info->excl_key_pool, &ek, sizeof(ek));
				(*info->nexcl_keys)++;
				ek_pos++;
			}
		}
	}
	SIFT_INVARIANT(topk_pos == ft->topk_len, "scope parallel merge: topk shard length mismatch");
	if (info->has_time && ft->ndays > 0)
	{
		const uint64 day_base = info->day_wr->len;

		shard_copy_to_write(hr, ft->day_off, ft->day_len, info->day_wr, io_buf, SHARD_IO_BUF);
		stitch_descs(hr, ft->day_desc_off, ft->ndays, sizeof(SiftScopeDayBlockEntry), offsetof(SiftScopeDayBlockEntry, off),
					 info->day_desc_pool, info->ndays, key_ord_base, day_base);
	}
	if (info->has_excl && ft->nexcl_dbs > 0)
		stitch_opt_excl_dbs(hr, ft, info, key_ord_base, io_buf);
}

typedef struct ParStitchCtx
{
	SiftScopeParMergePlan *plan;
	SharedFileSet *fs;
	const char *prefix;
	char	   *shm;
} ParStitchCtx;

static void
stitch_shards_cb(const SiftScopeMergeJob *job, const uint32 *slice_base,
				 bool wide, SiftEmitStream *st, MemoryContext root_cx, void *arg)
{
	ParStitchCtx *ctx = arg;
	SiftScopeParMergePlan *plan = ctx->plan;
	SiftEmitStreamStitch info;
	char	   *io_buf = palloc(SHARD_IO_BUF);
	char	   *topk_buf = NULL;
	uint32		topk_cap = 0;

	if (plan->nitems == 0)
		sift_scope_merge_key_range(job, slice_base, plan->depth, plan->nrings, wide, 0, plan->nkeys, st, root_cx);
	if (job->await_ranges != NULL)
		job->await_ranges(job, job->range_arg);
	sift_emit_stream_stitch_info(st, &info);

	for (uint32 idx = 0; idx < plan->nitems; idx++)
	{
		char		name[MAXPGPATH];
		SiftHandoffReader hr = {0};
		SiftHandoffLen slen = plan->shard_len[idx];
		volatile int32 slot = (int32) plan->shard_slot[idx] - 1;
		char	   *slot_shm = (slot >= 0 && ctx->shm != NULL) ? ctx->shm + (uint64) slot * plan->pool_slot_cap : NULL;
		SiftParShardFooter ft;
		uint32		key_ord_base;
		uint32		l1_node_base;
		uint64		mm_byte_base;
		uint64		l2_byte_base;

		CHECK_FOR_INTERRUPTS();
		if (slen.raw_len == 0)
			continue;
		shard_name(name, ctx->prefix, idx);
		PG_TRY();
		{
			sift_handoff_reader_open(&hr, slot_shm, slen, ctx->fs, name);
			SIFT_INVARIANT(slen.raw_len >= sizeof(ft),
						   "scope parallel merge: truncated shard %u (%llu bytes)",
						   idx, (unsigned long long) slen.raw_len);
			sift_handoff_read(&hr, slen.raw_len - sizeof(ft), sizeof(ft), &ft);
			SIFT_INVARIANT(ft.magic == SIFT_PAR_SHARD_MAGIC, "scope parallel merge: bad shard %u magic", idx);

			if (ft.nkeys > 0)
			{
				key_ord_base = *info.nkeys;
				l1_node_base = *info.nnodes;

#ifdef SIFT_TESTING
				if (sift_scope_par_merge_stitch_hook != NULL)
					sift_scope_par_merge_stitch_hook(idx, &info);
#endif
				stitch_l1_nodes(&hr, &ft, st, &info, key_ord_base, l1_node_base, io_buf);

				mm_byte_base = info.mm_wr->len;
				shard_copy_to_write(&hr, ft.mm_off, ft.mm_len, info.mm_wr, io_buf, SHARD_IO_BUF);

				if (sift_emit_stream_opt(st) != NULL)
					stitch_opt_shard(&hr, slen.raw_len, &ft, st, &info, sift_emit_stream_opt(st),
									 key_ord_base, l1_node_base, mm_byte_base, &topk_buf, &topk_cap, io_buf);
				else
				{
					if (ft.l2_len > 0)
					{
						sift_scope_write_pad(info.l2_wr);
						l2_byte_base = info.l2_wr->len;
						shard_copy_to_write(&hr, ft.l2_off, ft.l2_len, info.l2_wr, io_buf, SHARD_IO_BUF);
					}
					else
						l2_byte_base = info.l2_wr->len;

					stitch_roots_and_topk(&hr, &ft, st, &info, l1_node_base, mm_byte_base, l2_byte_base,
										  &topk_buf, &topk_cap);

					if (info.has_time)
					{
						uint64		year_base = info.year_wr->len;
						uint64		day_base = info.day_wr->len;

						shard_copy_to_write(&hr, ft.year_off, ft.year_len, info.year_wr, io_buf, SHARD_IO_BUF);
						stitch_descs(&hr, ft.year_desc_off, ft.nyears, sizeof(SiftScopeYearCell), offsetof(SiftScopeYearCell, cube_off),
									 info.year_desc_pool, info.nyears, key_ord_base, year_base);

						shard_copy_to_write(&hr, ft.day_off, ft.day_len, info.day_wr, io_buf, SHARD_IO_BUF);
						stitch_descs(&hr, ft.day_desc_off, ft.ndays, sizeof(SiftScopeDayBlockEntry), offsetof(SiftScopeDayBlockEntry, off),
									 info.day_desc_pool, info.ndays, key_ord_base, day_base);
					}
					if (info.has_excl)
						stitch_excl(&hr, &ft, &info, key_ord_base, io_buf);
				}
			}
			sift_handoff_reader_close(&hr);
			if (slen.disk_len > 0)
				BufFileDeleteFileSet(&ctx->fs->fs, name, true);
		}
		PG_FINALLY();
		{
			sift_handoff_reader_close(&hr);
			if (slot >= 0)
			{
				plan->shard_slot[idx] = 0;
				shard_slot_release(plan, slot);
				slot = -1;
			}
		}
		PG_END_TRY();
		if (job->range_done != NULL)
			job->range_done();
		if (job->peak_bytes != NULL && (idx % 8 == 0 || idx + 1 == plan->nitems))
		{
			/* check-complexity: allow mem-alloc-hot: strided every 8 shards (<= 32 samples per merge) */
			uint64		cur = (uint64) MemoryContextMemAllocated(root_cx, true);

			if (cur > *job->peak_bytes)
				*job->peak_bytes = cur;
		}
	}
	if (topk_buf != NULL)
		pfree(topk_buf);
	pfree(io_buf);
}

static void
stitch_members(SiftScopeWrite *out, void *arg)
{
	ParStitchCtx *ctx = arg;
	SiftScopeParMergePlan *plan = ctx->plan;
	EmOut		eo;
	MemoryContext cx = CurrentMemoryContext;

	sift_phase_visit(sift_resource_id(scope_build_members, stitch_members_visits, count));
	sift_em_out_init(&eo, out);
	for (uint32 i = 0; i < plan->em_ranges; i++)
	{
		uint32		idx = plan->nitems + i;
		char		name[MAXPGPATH];
		SiftHandoffReader hr = {0};
		SiftHandoffLen slen = plan->shard_len[idx];
		volatile int32 slot = (int32) plan->shard_slot[idx] - 1;
		char	   *slot_shm = (slot >= 0 && ctx->shm != NULL) ? ctx->shm + (uint64) slot * plan->pool_slot_cap : NULL;

		shard_name(name, ctx->prefix, idx);
		PG_TRY();
		{
			sift_handoff_reader_open(&hr, slot_shm, slen, ctx->fs, name);
			sift_em_stitch(&eo, &(SiftScopeSection) {.len = slen.raw_len, .read = sift_handoff_read, .arg = &hr});
			sift_handoff_reader_close(&hr);
			if (slen.disk_len > 0)
				BufFileDeleteFileSet(&ctx->fs->fs, name, true);
		}
		PG_CATCH();
		{
			ErrorData  *e = sift_error_take(cx);

			sift_handoff_reader_close(&hr);
			if (slot >= 0)
			{
				plan->shard_slot[idx] = 0;
				shard_slot_release(plan, slot);
				slot = -1;
			}
			sift_error_rethrow(e);
		}
		PG_END_TRY();
		if (slot >= 0)
		{
			plan->shard_slot[idx] = 0;
			shard_slot_release(plan, slot);
		}
	}
	sift_em_out_finish(&eo);
	sift_em_out_free(&eo);
}

void
sift_scope_par_merge_finish(const SiftScopeMergeJob *job, SiftScopeParMergePlan *plan,
							SharedFileSet *fs, const char *prefix, char *shm)
{
	ParStitchCtx ctx = {.plan = plan, .fs = fs, .prefix = prefix, .shm = shm};

	sift_scope_merge_with(job, NULL, stitch_shards_cb, plan->em_ranges > 0 ? stitch_members : NULL, &ctx);
}
