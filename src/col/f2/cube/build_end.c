/*
 * col/f2/cube/build_end.c - finalizes L1 nodes, L2 cubes, yearly rollups and entity-month
 * summaries, then emits the scope object; a build cut in runs writes each run as an object
 * and merges them. Portable (core/host.h only).
 */
/* check-memory: allow-allocs arrays follow the keys and L1 nodes of one run, which the budget bounds */
#include "core/host.h"
#include "core/progress.h"
#include "core/bounds.h"
#include "storage/fd.h"

#include "core/cmp.h"
#include "core/errctx.h"
#include "core/memtrack.h"
#include "col/f2/cube/build_int.h"
#include "col/f2/cube/emit_stream.h"
#include "core/tempfile.h"


static int
node_cmp(const void *a, const void *b)
{
	const NodeRec *x = a,
			   *y = b;
	if (x->pm_ord != y->pm_ord)
		return x->pm_ord < y->pm_ord ? -1 : 1;
	if (x->d.member_lo != y->d.member_lo)
		return x->d.member_lo < y->d.member_lo ? -1 : 1;
	return x->first_arrival < y->first_arrival ? -1 : x->first_arrival > y->first_arrival;
}

int
sift_sbld_key_ord_cmp(const void *a, const void *b)
{
	const KeyAcc *x = *(KeyAcc *const *) a,
			   *y = *(KeyAcc *const *) b;
	return x->ord < y->ord ? -1 : x->ord > y->ord;
}

int
sift_sbld_node_arrival_cmp(const void *a, const void *b)
{
	const NodeRec *x = a,
			   *y = b;
	if (x->pm_ord != y->pm_ord)
		return x->pm_ord < y->pm_ord ? -1 : 1;
	return x->first_arrival < y->first_arrival ? -1 : x->first_arrival > y->first_arrival;
}

typedef struct EndNode
{
	SiftScopeSection block;
	SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
	uint32		nrefs;
	bool		valid;
} EndNode;

typedef enum CoalSrcKind
{
	COAL_SRC_L1POOL = 0,
	COAL_SRC_FINAL = 1,
	COAL_SRC_POOL = 2
} CoalSrcKind;

typedef struct CoalescedRec
{
	SiftScopeL1Node node;
	uint64		block_off;
	uint32		block_len;
	uint32		first_arrival;
	CoalSrcKind src;
} CoalescedRec;

static int
coalesced_cmp(const void *a, const void *b)
{
	const CoalescedRec *x = a,
			   *y = b;
	if (x->node.member_lo != y->node.member_lo)
		return x->node.member_lo < y->node.member_lo ? -1 : 1;
	return x->first_arrival < y->first_arrival ? -1 : x->first_arrival > y->first_arrival;
}

static inline bool
end_coalescible_meta(uint32 arefs, uint32 brefs)
{
	return arefs + brefs <= SIFT_SCOPE_L1_CAP;
}

static void
decode_l1_refs(const char *blk, uint32 ref_len, uint32 nrefs, SiftScopeGranRef *out)
{
	WireCur		c;
	int64		prev = 0;
	wire_cur(&c, blk, ref_len);
	for (uint32 i = 0; i < nrefs; i++)
	{
		uint64		g = wire_get_var(&c);
		uint32		slice = (uint32) wire_get_var(&c) - 1;
		prev = i == 0 ? wire_unzig(g) : prev + wire_unzig(g);
		out[i] = (SiftScopeGranRef) {(uint32) prev, slice};
	}
	SIFT_INVARIANT(!c.bad, "scope build: damaged L1 ref list");
}

static SiftScopeSection
end_node_section(const SiftScopeSection *l1_sec, const NodeRec *nd)
{
	SiftScopeSection block = *l1_sec;
	SIFT_INVARIANT(sift_scope_bytes_fit(l1_sec, nd->block_off, nd->block_len), "scope build: L1 block outside pool");
	if (block.p != NULL)
		block.p += nd->block_off;
	block.len = nd->block_len;
	block.off += nd->block_off;
	return block;
}

static inline NodeRec
raw_node_at(const SiftScopeSection *ev_nodes, uint32 ev_n, const NodeRec *final_node, uint32 idx)
{
	return idx == ev_n ? *final_node : sift_sbld_node_at(ev_nodes, idx);
}

static void
load_end_node_at(EndNode *end, const SiftScopeSection *l1_sec, const SiftScopeSection *ev_nodes, uint32 ev_n,
				 const NodeRec *final_node, const StringInfoData *final_blk, uint32 idx)
{
	const NodeRec node = raw_node_at(ev_nodes, ev_n, final_node, idx);
	const NodeRec *nd = &node;
	const char *bytes;
	char	   *owned;
	end->block = idx == ev_n ? (SiftScopeSection) {.p = final_blk->data, .len = final_blk->len} :
		end_node_section(l1_sec, nd);
	bytes = sift_scope_bytes_view(&end->block, nd->d.ref_off, nd->d.ref_len, &owned);
	decode_l1_refs(bytes, nd->d.ref_len, nd->d.nrefs, end->refs);
	if (owned != NULL)
		pfree(owned);
	end->nrefs = nd->d.nrefs;
	end->valid = true;
}

static inline void
swap_end_nodes(EndNode *a, EndNode *b)
{
	EndNode		tmp = *a;
	*a = *b;
	*b = tmp;
}

static void
decode_end_block(const SiftScopeBuild *b, const SiftScopeL1Node *nd, const SiftScopeSection *block,
				 SiftScopeCubeAcc *c_all, SiftScopeMonthTable *c_months, SiftScopeDayTable *c_days, KeyExclAcc **c_excl)
{
	const SiftScopeShape l1_sh = sift_sbld_l1_shape(b);
	SiftScopeCubeAcc c;
	const char *bytes;
	char	   *owned;
	if (c_all != NULL)
	{
		bytes = sift_scope_bytes_view(block, nd->all_cube_off, nd->all_cube_len, &owned);
		SIFT_INVARIANT(sift_scube_read(bytes, nd->all_cube_len, &c),
					   "scope build: damaged L1 all cube during coalesce");
		if (owned != NULL)
			pfree(owned);
		sift_scube_merge(c_all, &c, NULL);
		sift_scube_free(&c);
	}
	for (uint32 j = 0; j < nd->nmonths; j++)
	{
		SiftScopeMonthCell cell;
		sift_scope_bytes_read(block, nd->month_dir_off + (uint64) j * sizeof(cell), sizeof(cell), &cell);
		bytes = sift_scope_bytes_view(block, cell.cube_off, cell.cube_len, &owned);
		SIFT_INVARIANT(sift_scube_read(bytes, cell.cube_len, &c),
					   "scope build: damaged L1 month cube during coalesce");
		if (owned != NULL)
			pfree(owned);
		sift_smonth_merge_cube(c_months, l1_sh, cell.month_id, &c, NULL);
		sift_scube_free(&c);
	}
	if (nd->day_len > 0)
	{
		SiftScopeDayTable tmp_days;
		SiftScopeDayTable *dtgt = c_days;
		if (nd->flags & SIFT_L1_MONTHS_FROM_DAYS)
		{
			sift_sday_init(&tmp_days);
			dtgt = &tmp_days;
		}
		bytes = sift_scope_bytes_view(block, nd->day_off, nd->day_len, &owned);
		SIFT_INVARIANT(sift_l1_days_read(bytes, nd->day_len, dtgt),
					   "scope build: damaged L1 day block during coalesce");
		if (owned != NULL)
			pfree(owned);
		if (nd->flags & SIFT_L1_MONTHS_FROM_DAYS)
		{
			if (c_months != NULL)
				sift_smonth_from_days(c_months, l1_sh, &tmp_days);
			if (c_days != NULL)
				sift_sday_merge(c_days, l1_sh, &tmp_days, NULL);
			sift_sday_free(&tmp_days);
		}
	}
	if ((b->spec.flags & SIFT_SMETA_DUAL_EXCL) && nd->excl_len > 0)
	{
		SiftScopeCubeAcc ea;
		if (*c_excl == NULL)
		{
			*c_excl = palloc0(sizeof(KeyExclAcc));
			sift_scube_init(&(*c_excl)->all, l1_sh);
		}
		bytes = sift_scope_bytes_view(block, nd->excl_off, nd->excl_len, &owned);
		SIFT_INVARIANT(sift_l1_excl_fold(bytes, nd->excl_len, c_all != NULL ? &ea : NULL,
										 &(*c_excl)->months, &(*c_excl)->days),
					   "scope build: damaged L1 excl block during coalesce");
		if (owned != NULL)
			pfree(owned);
		if (c_all != NULL)
		{
			sift_scube_merge(&(*c_excl)->all, &ea, NULL);
			sift_scube_free(&ea);
		}
	}
}

void
sift_sbld_l2_from_nodes(SiftScopeBuild *b, KeyAcc *k, const SiftScopeSection *l1_sec, const SiftScopeSection *nodes, uint32 n)
{
	for (uint32 j = 0; j < n; j++)
	{
		const NodeRec node = sift_sbld_node_at(nodes, j);
		const SiftScopeSection block = end_node_section(l1_sec, &node);
		CHECK_FOR_INTERRUPTS();
		decode_end_block(b, &node.d, &block, NULL, &k->l2_months, &k->l2_days, &k->excl);
		sift_sbld_time_cut(b, k, false);
	}
	k->l2_from_l1 = false;
}

static uint32
coalesce_end_run(const SiftScopeBuild *b, const SiftScopeSection *l1_sec,
				 const SiftScopeSection *ev_nodes, uint32 ev_n, const NodeRec *final_node, const StringInfoData *final_blk,
				 uint32 start, EndNode *cur, EndNode *next, SiftScopeL1Node *d, StringInfo blk)
{
	const uint32 raw_n = ev_n + (final_node != NULL ? 1 : 0);
	const NodeRec first_nd = raw_node_at(ev_nodes, ev_n, final_node, start);
	SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
	uint32		nrefs = 0,
				j = start;
	SiftCoalMemMode mode = SIFT_COAL_MEM_RANGE;
	int64	   *cmembers = NULL;
	uint32		ncmembers = 0,
				cmembers_cap = 0;
	char	   *bloom = NULL;
	uint32		bloom_len = 0;
	uint64		bloom_members = 0,
				mcount_sum = 0;
	SiftScopeCubeAcc c_all;
	SiftScopeMonthTable c_months;
	SiftScopeDayTable c_days;
	KeyExclAcc *c_excl = NULL;
	memset(d, 0, sizeof(*d));
	sift_scube_init(&c_all, sift_sbld_l1_shape(b));
	sift_smonth_init(&c_months);
	sift_sday_init(&c_days);
	d->flags = SIFT_L1_ALL_PURE;
	d->member_lo = first_nd.d.member_lo;
	d->member_hi = first_nd.d.member_hi;
	while (j < raw_n)
	{
		const NodeRec node = raw_node_at(ev_nodes, ev_n, final_node, j);
		const SiftScopeL1Node *nd = &node.d;
		const uint32 member_end = nd->bloom_off + nd->bloom_len;
		char	   *owned;
		const char *members = sift_scope_bytes_view(&cur->block, 0, member_end, &owned);
		memcpy(refs + nrefs, cur->refs, sizeof(SiftScopeGranRef) * cur->nrefs);
		nrefs += cur->nrefs;
		if (nd->flags & SIFT_L1_HAS_IMPURE)
			d->flags = SIFT_L1_HAS_IMPURE;
		d->member_lo = Min(d->member_lo, nd->member_lo);
		d->member_hi = Max(d->member_hi, nd->member_hi);
		mcount_sum += nd->member_count;
		sift_join_coal_fold_members(nd, members, member_end, j == start,
									&mode, &cmembers, &ncmembers, &cmembers_cap,
									&bloom, &bloom_len, &bloom_members);
		if (owned != NULL)
			pfree(owned);
		decode_end_block(b, nd, &cur->block, &c_all, &c_months, &c_days, &c_excl);
		if (j == start)
		{
			swap_end_nodes(cur, next);
			next->valid = false;
			j++;
			continue;
		}
		if (j + 1 < raw_n &&
			raw_node_at(ev_nodes, ev_n, final_node, j).part_id == raw_node_at(ev_nodes, ev_n, final_node, j + 1).part_id &&
			end_coalescible_meta(nrefs, raw_node_at(ev_nodes, ev_n, final_node, j + 1).d.nrefs))
		{
			load_end_node_at(next, l1_sec, ev_nodes, ev_n, final_node, final_blk, j + 1);
			if (refs[nrefs - 1].global_granule_idx < next->refs[0].global_granule_idx)
			{
				swap_end_nodes(cur, next);
				next->valid = false;
				j++;
				continue;
			}
		}
		j++;
		break;
	}
	sift_smonth_sort(&c_months);
	d->member_count = (uint32) Min(mcount_sum, (uint64) UINT32_MAX);
	initStringInfo(blk);
	if (mode == SIFT_COAL_MEM_EXACT)
		ncmembers = sift_i64_sort_unique(cmembers, ncmembers);
	sift_l1_encode_full(blk, d, refs, nrefs,
						mode == SIFT_COAL_MEM_EXACT ? cmembers : NULL,
						mode == SIFT_COAL_MEM_EXACT ? ncmembers : 0,
						mode == SIFT_COAL_MEM_BLOOM ? bloom : NULL,
						mode == SIFT_COAL_MEM_BLOOM ? bloom_len : 0,
						&c_all, &c_months, &c_days,
						c_excl != NULL && c_excl->all.row_count > 0 ? &c_excl->all : NULL,
						c_excl != NULL ? &c_excl->months : NULL,
						c_excl != NULL ? &c_excl->days : NULL);
	if (cmembers != NULL)
		pfree(cmembers);
	if (bloom != NULL)
		pfree(bloom);
	sift_sbld_excl_free(&c_excl);
	sift_scube_free(&c_all);
	sift_smonth_free(&c_months);
	sift_sday_free(&c_days);
	return j;
}

/* Streams coalesced L1 nodes for one key with O(1) L1 block RAM via the bounded pool coal_pool */
static void
emit_key_nodes_coalesced_pool(SiftScopeBuild *b, SiftEmitStream *st, const SiftScopeSection *l1_sec,
							  const SiftScopeSection *ev_nodes, uint32 ev_n,
							  const NodeRec *final_node, const StringInfoData *final_blk,
							  uint64 pool_limit, SiftScopeSort *remap, SiftScopePool *coal_pool,
							  uint32 *out_nnodes, uint32 *out_final, uint64 *out_member_total)
{
	const uint32 raw_n = ev_n + (final_node != NULL ? 1 : 0);
	const uint64 coal_limit = temp_file_limit == 0 ? (uint64) (MaxAllocSize / 2) - 1 :
		Min(pool_limit, (uint64) SIFT_EMIT_STREAM_POOL_CAP);
	SiftScopeSort *ordered = &b->end_work.ordered;
	SiftScopeSection sorted;
	SiftScopeSection coal_sec = {0};
	bool		have_coal = false;
	uint32		nout = 0,
				final = 0;
	uint64		mtotal = 0;
	EndNode		cur = {0},
				next = {0};

	sift_phase_visit(sift_resource_id(scope_build_windows, emit_key_nodes_coalesced_pool_visits, count));
	sift_scsort_init(ordered, CurrentMemoryContext, b->pool_budget, sizeof(CoalescedRec), coalesced_cmp, false);
	for (uint32 j = 0; j < raw_n;)
	{
		CoalescedRec item = {0};
		CoalescedRec *dst = &item;
		const NodeRec nj = raw_node_at(ev_nodes, ev_n, final_node, j);
		bool		can_coal = j + 1 < raw_n && !sift_scope_independent_slices(b->spec.flags, b->spec.time_leaf) &&
			nj.part_id == raw_node_at(ev_nodes, ev_n, final_node, j + 1).part_id &&
			end_coalescible_meta(nj.d.nrefs, raw_node_at(ev_nodes, ev_n, final_node, j + 1).d.nrefs);

		if (can_coal)
		{
			if (next.valid)
			{
				swap_end_nodes(&cur, &next);
				next.valid = false;
			}
			else
				load_end_node_at(&cur, l1_sec, ev_nodes, ev_n, final_node, final_blk, j);
			load_end_node_at(&next, l1_sec, ev_nodes, ev_n, final_node, final_blk, j + 1);
			can_coal = cur.refs[cur.nrefs - 1].global_granule_idx < next.refs[0].global_granule_idx;
		}
		else if (next.valid)
			next.valid = false;

		if (can_coal)
		{
			StringInfoData blk;

			dst->first_arrival = nj.first_arrival;
			j = coalesce_end_run(b, l1_sec, ev_nodes, ev_n, final_node, final_blk,
								 j, &cur, &next, &dst->node, &blk);
			if (!have_coal)
			{
				sift_scpool_init(coal_pool, CurrentMemoryContext, coal_limit);
				have_coal = true;
			}
			dst->block_off = coal_pool->len;
			dst->block_len = (uint32) blk.len;
			dst->src = COAL_SRC_POOL;
			sift_scpool_append(coal_pool, blk.data, (uint64) blk.len);
			pfree(blk.data);
		}
		else
		{
			dst->node = nj.d;
			dst->block_off = j == ev_n ? 0 : nj.block_off;
			dst->block_len = nj.block_len;
			dst->first_arrival = nj.first_arrival;
			dst->src = j == ev_n ? COAL_SRC_FINAL : COAL_SRC_L1POOL;
			j++;
		}
		sift_scsort_put(ordered, dst);
		nout++;
	}
	sorted = sift_scsort_finish(ordered);
	if (have_coal)
		coal_sec = sift_scpool_section(coal_pool);
	for (uint32 j = 0; j < nout; j++)
	{
		SiftKeyNodeRec nr = {0};
		CoalescedRec cn;

		sift_scope_bytes_read(&sorted, (uint64) j * sizeof(cn), sizeof(cn), &cn);
		nr.node = cn.node;
		nr.block_len = cn.block_len;
		nr.block_off = cn.block_off;
		if (cn.src == COAL_SRC_POOL)
		{
			nr.block = coal_sec.p != NULL ? coal_sec.p + cn.block_off : NULL;
			nr.sec = coal_sec.p != NULL ? NULL : &coal_sec;
		}
		else if (cn.src == COAL_SRC_FINAL)
			nr.block = final_blk->data;
		else
		{
			nr.block = l1_sec->p != NULL ? l1_sec->p + cn.block_off : NULL;
			nr.sec = l1_sec->p != NULL ? NULL : l1_sec;
		}
		sift_emit_stream_l1_node(st, &nr);
		mtotal += cn.node.member_count;
		sift_scsort_put(remap, &(SiftArrivalRange) {cn.first_arrival, final});
		final += cn.node.nrefs;
	}
	sift_scsort_close(ordered);
	*out_nnodes = nout;
	*out_final = final;
	*out_member_total = mtotal;
}

static void
emit_key_nodes_coalesced_stream(SiftScopeBuild *b, SiftEmitStream *st, const SiftScopeSection *l1_sec,
								const SiftScopeSection *ev_nodes, uint32 ev_n,
								const NodeRec *final_node, const StringInfoData *final_blk,
								uint64 pool_limit, SiftScopeSort *remap,
								uint32 *out_nnodes, uint32 *out_final, uint64 *out_member_total)
{
	MemoryContext cx = CurrentMemoryContext;
	SiftScopePool *coal_pool = palloc0(sizeof(SiftScopePool));

	PG_TRY();
	{
		emit_key_nodes_coalesced_pool(b, st, l1_sec, ev_nodes, ev_n, final_node, final_blk, pool_limit, remap, coal_pool,
									  out_nnodes, out_final, out_member_total);
		sift_scpool_close(coal_pool);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		sift_scpool_close_unwind(coal_pool);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	pfree(coal_pool);
}

static void
emit_node_direct(SiftEmitStream *st, const SiftScopeSection *l1_sec,
				 const NodeRec *nd, const char *inline_blk, SiftScopeSort *remap, uint32 *final)
{
	SiftKeyNodeRec nr = {0};

	nr.node = nd->d;
	nr.block_len = nd->block_len;
	if (inline_blk != NULL)
		nr.block = inline_blk;
	else
	{
		nr.block = l1_sec->p != NULL ? l1_sec->p + nd->block_off : NULL;
		nr.sec = l1_sec->p != NULL ? NULL : l1_sec;
		nr.block_off = nd->block_off;
	}
	sift_emit_stream_l1_node(st, &nr);
	sift_scsort_put(remap, &(SiftArrivalRange) {nd->first_arrival, *final});
	*final += nd->d.nrefs;
}

/* A cube and its tables ready for the object, where they are: the tables in order, an empty cube clean (the run's context goes with the object) */
static void
settle_tables(SiftScopeCubeAcc *c, SiftScopeMonthTable *m, SiftScopeDayTable *d, SiftScopeShape sh)
{
	if (c->row_count > 0)
		sift_scube_sort(c);
	else
	{
		sift_scube_free(c);
		sift_scube_init(c, sh);
	}
	if (m->n > 0)
		sift_smonth_sort(m);
	else if (m->e != NULL || m->ht != NULL)
		sift_smonth_free(m);
	if (d->n > 0)
		sift_sday_sort(d);
	else if (d->e != NULL || d->meas != NULL || d->ht != NULL)
		sift_sday_free(d);
}

static void
settle_key(const SiftScopeBuild *b, KeyAcc *k)
{
	const SiftScopeShape sh = b->spec.shape,
				l1_sh = sift_sbld_l1_shape(b);

	if (k->nrefs > 0)
		settle_tables(&k->l1_all, &k->l1_months, &k->l1_days, l1_sh);
	if (k->nrefs > 0 && k->l1_excl != NULL)
		settle_tables(&k->l1_excl->all, &k->l1_excl->months, &k->l1_excl->days, l1_sh);
	settle_tables(&k->l2_all, &k->l2_months, &k->l2_days, sh);
	if (k->excl != NULL)
		settle_tables(&k->excl->all, &k->excl->months, &k->excl->days, sh);
}

static void
release_key_acc(KeyAcc *k)
{
	sift_sbld_release_open_l1(k);
	sift_scube_free(&k->l2_all);
	sift_smonth_free(&k->l2_months);
	sift_sday_free(&k->l2_days);
	sift_sbld_excl_free(&k->excl);
	sift_mmap_free(&k->mmap);
	if (k->ring != NULL)
		pfree(k->ring);
	pfree(k);
}

uint64
sift_sbld_stream_room(SiftScopeBuild *b)
{
	const Size	used = sift_mem_used(&b->mem);
	const Size	room = sift_sbld_room(b, used);

	return Max((room - Min(used, room)) / SIFT_EMIT_STREAM_NPOOLS, (Size) BLCKSZ);
}

static void
update_stream_room(SiftScopeBuild *b, SiftEmitStream *st)
{
	const uint64 total = (uint64) sift_mem_used(&b->mem), room = sift_sbld_room(b, total), st_used = sift_emit_stream_mem_used(st),
				non_st = total > st_used ? total - st_used : 0;
	uint64		cap = Min(room > non_st ? room - non_st : 0, room / 2);

	if (temp_file_limit != 0 && b->spec.pool_limit > 0 && b->spec.pool_limit < cap / SIFT_EMIT_STREAM_NPOOLS)
		cap = b->spec.pool_limit * SIFT_EMIT_STREAM_NPOOLS;
	sift_emit_stream_share_room(st, cap);
}

/* The next key to lay out and its nodes: of the runs when raw is not NULL, else of the run in hand, whose nodes are in its order from *n */
static KeyAcc *
end_next_key(SiftScopeBuild *b, SiftSbldRawIter *raw, const SiftScopeSection *l1_sec, uint32 ki, uint32 *n, SiftScopeSection *nodes, uint32 *nnodes)
{
	const uint32 first = *n;

	if (raw != NULL)
		return sift_sbld_raw_next(b, raw, l1_sec, nodes, nnodes);
	if (ki == b->nactive)
		return NULL;
	while (*n < b->nnodes && b->nodes[*n].pm_ord == b->keys[ki]->ord)
		(*n)++;
	*nnodes = *n - first;
	*nodes = (SiftScopeSection) {.p = *nnodes > 0 ? (const char *) (b->nodes + first) : NULL,
		.len = (uint64) *nnodes * sizeof(NodeRec)};
	return b->keys[ki];
}

/*
 * The summary of the build streamed into out, or output when it is not NULL: the open stream in *stp and the entity months in em_pool, for the caller to close
 * them on an error
 */
static void
build_end_emit(SiftScopeBuild *b, StringInfo out, SiftScopeWrite *output, SiftEmitStream *volatile *stp, SiftScopePool *em_pool)
{
	uint32		n = 0;
	SiftSbldRawIter *raw;
	SiftEmit	em;
	SiftScopeBaseBins base_bins;
	SiftEmitStream *st;
	SiftScopeSection l1_sec;
	bool		wide = b->total_granules > SIFT_TOPK_COMPACT_GRANS;
	bool		has_time = b->spec.time_leaf >= 0;
	MemoryContext old = MemoryContextSwitchTo(b->run_cx);
	MemoryContext key_cx;
	uint64		pool_limit;
	SiftPartContribWriter out_pcw;

	sift_phase_visit(sift_resource_id(scope_build_windows, build_end_emit_visits, count));
	sift_phase_visit(sift_resource_id(scope_build_merge, build_end_emit_visits, count));
	sift_mheap_free(&b->open);
	sift_mheap_free(&b->open_small);
	sift_mheap_free(&b->l2m_heap);
	if (b->open_size != NULL) { pfree(b->open_size); b->open_size = NULL; }
	if (b->l2m_size != NULL) { pfree(b->l2m_size); b->l2m_size = NULL; }

	memset(&em, 0, sizeof(em));
	em.hdr.scope_ord = b->spec.scope_ord;
	em.map_meas = b->spec.map_meas;
	{
		uint32		bin_meas = b->spec.shape.bin_meas;

		if (b->spec.list_meas != NULL && b->spec.list_meas->n > 0)
			bin_meas &= (UINT32_C(1) << b->spec.list_meas->entry[0].avg_slot) - 1;
		sift_scope_base_bins_of(bin_meas, b->spec.bin_cut, b->spec.map_meas, &base_bins);
	}
	em.base_bins = base_bins.bin_meas != 0 ? &base_bins : NULL;
	em.list_meas = b->spec.list_meas;
	em.absorbed = b->spec.absorbed;
	em.hdr.njournals = (b->spec.flags & SIFT_SMETA_TWO_HOP) ? 3 : 1;
	em.hdr.flags = b->spec.flags;
	em.hdr.member_leaf = b->spec.member_leaf;
	em.hdr.time_leaf = b->spec.time_leaf;
	em.hdr.topk = b->spec.topk;
	sift_emit_parts(&em, b->spec.source, b->parts, b->nparts);
	em.hdr.total_granules = b->total_granules;
	em.hdr.schema_hash = b->spec.schema_hash;
	em.hdr.meta_epoch = b->spec.meta_epoch;
	memcpy(em.hdr.stamps, b->spec.stamps, sizeof(em.hdr.stamps));
	if (b->spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL))
		em.hdr.reserved[1] = (uint64) b->spec.null_filter_leaf;
	if ((b->spec.flags & SIFT_SMETA_DSETS) && b->spec.shape.ndsets >= 2 && b->spec.dset_filter_meas >= 0)
		em.hdr.dset_filter_meas_p1 = b->spec.dset_filter_meas + 1;
	if (b->nrings > 1)
	{
		SiftScopeTopKDesc d = {(uint8) b->nrings, (uint8) ((1U << b->nrings) - 1), {-1, -1, -1}};

		for (uint32 q = 1; q < b->nrings; q++)
			d.extra_leaf[q - 1] = b->spec.extra_leaf[q - 1];
		memcpy(&em.hdr.reserved[0], &d, sizeof(d));
	}

	em.l0 = output != NULL && output->len != 0 ? (SiftScopeSection) {.len = output->len} : sift_scpool_section(&b->l0pool);
	em.l0_entries_sec = sift_scpool_section(&b->entries_pool);
	em.l0_entries_untimed = !has_time; em.legacy_f2 = b->spec.legacy_f2; em.no_opt_streams = b->spec.no_opt_streams;
	em.ndims_meta = b->spec.shape.ndims; em.nrollups_meta = b->spec.shape.nrollups;
	em.l0_nentries = em.l0_entries_sec.len / sift_scope_l0_entry_bytes(em.l0_entries_untimed);
#ifdef SIFT_TESTING
	if (em.l0_nentries)
		elog(DEBUG1, "scope fanout pid=%d granules=%llu decodes=%llu runs=%llu slices=%u memberships=%llu spills=%llu scratch=%zu hash=%llu",
			 MyProcPid, (unsigned long long) b->stats.impure, (unsigned long long) b->stats.row_decodes,
			 (unsigned long long) b->stats.runs, em.l0_nentries, (unsigned long long) b->memberships,
			 (unsigned long long) b->membership_spills, b->gran_peak, (unsigned long long) b->directory_hash);
#endif

	pool_limit = temp_file_limit == 0 ? Max(b->budget, (uint64) BLCKSZ) : (b->spec.pool_limit > 0 ? Min(sift_sbld_stream_room(b), b->spec.pool_limit) : sift_sbld_stream_room(b));
	MemoryContextSwitchTo(b->out_cx);
	st = *stp = sift_emit_stream_begin(out, output, &em, pool_limit, b->run_cx);
	MemoryContextSwitchTo(b->run_cx);
	sift_emit_stream_set_budget(st, b->pool_budget);
	if (b->spec.end_peak_bytes != NULL)
		sift_emit_stream_set_peak(st, b->mcxt, b->spec.end_peak_bytes);
	/* SEC_SCOPE_L0_SLICE is already written; close l0pool & slices before per-key work */
	sift_scpool_close(&b->l0pool);
	sift_scpool_close(&b->entries_pool);
	em.l0 = (SiftScopeSection) {0};
	em.l0_entries_sec = (SiftScopeSection) {0};
	/* The entity months take no rows from the keys: written before the keys, their table is gone when a key is decoded */
	if (b->em != NULL)
	{
		SiftScopeWrite em_wr = {.append = sift_scpool_write_cb, .arg = em_pool};

		sift_scpool_init_blk(em_pool, b->run_cx, temp_file_limit == 0 ? pool_limit : Min(pool_limit, (uint64) BLCKSZ), BLCKSZ, 1);
		sift_scpool_attach_budget(em_pool, b->pool_budget);
		if (sift_em_finish(b->em, &em_wr))
		{
			sift_scpool_seal(em_pool);
			em.entity_month = sift_scpool_section(em_pool);
		}
		else
			em.hdr.flags &= ~SIFT_SMETA_ENTITY_MONTH;
		b->em = NULL;
	}
	else
		em.hdr.flags &= ~SIFT_SMETA_ENTITY_MONTH;
	sift_sbld_pcontrib_prepare(b, &out_pcw,
							   temp_file_limit == 0 ? Min(b->l1pool.limit, pool_limit) :
							   Min(b->l1pool.limit, Min(pool_limit, (uint64) BLCKSZ)));
	qsort(b->keys, b->nactive, sizeof(KeyAcc *), sift_sbld_key_ord_cmp);
	if (b->nnodes > 1)
		qsort(b->nodes, b->nnodes, sizeof(NodeRec), b->evictions > 0 ? sift_sbld_node_arrival_cmp : node_cmp);
	sift_scpool_seal(&b->l1pool);
	l1_sec = sift_scpool_section(&b->l1pool);
	update_stream_room(b, st);

	key_cx = sift_mem_allocset_exact_create(b->run_cx, "scope build end key");
	b->key_cb = (MemoryContextCallback) {.func = sift_sbld_key_reset_cb, .arg = b}; MemoryContextRegisterResetCallback(key_cx, &b->key_cb);
	if (!b->spec.partial)
		sift_progress_build_phase("summaries", b->nruns ? b->pm->nkeys : b->nactive);
	raw = b->nruns > 0 ? sift_sbld_raw_open(b) : NULL;
	for (uint32 ki = 0; ki <= b->pm->nkeys; ki++)
	{
		KeyAcc	   *k;
		SiftKeyRec	rec = {0};
		SiftScopeYearTable l2_years = {0};
		SiftKeyExcl excl_rec = {0};
		NodeRec		final_node = {0};
		SiftScopeSection ev_nodes;
		StringInfoData final_blk = {0};
		bool		has_final = false;
		uint32		ev_n,
					raw_n,
					final = 0;
		SiftScopeSort *remap = &b->end_work.remap;
		StringInfoData mm = {0},
					l2 = {0},
					slot = {0};
		MemoryContext prev_cx;

		CHECK_FOR_INTERRUPTS();
		prev_cx = MemoryContextSwitchTo(key_cx);
		k = end_next_key(b, raw, &l1_sec, ki, &n, &ev_nodes, &ev_n);
		if (k == NULL)
		{
			MemoryContextSwitchTo(prev_cx);
			break;
		}
		settle_key(b, k);
		if (k->l2_from_l1)
			sift_sbld_l2_from_nodes(b, k, &l1_sec, &ev_nodes, ev_n);
		if (k->spill.file >= 0)
			sift_sbld_unspill(b, k, &l1_sec, &ev_nodes, ev_n);
		sift_scsort_init(remap, key_cx, b->pool_budget, sizeof(SiftArrivalRange), sift_cmp_u32, false);
		if (k->nrefs > 0)
		{
			has_final = true;
			sift_sbld_encode_l1_node(b, k, &final_node, &final_blk);
			sift_sbld_fold_l1_to_l2(b, k);
			sift_sbld_release_open_l1(k);
		}
		const bool	part_local = sift_sbld_pcontrib_fold_key(b, k, &out_pcw, ki) && !b->spec.partial && !b->spec.legacy_f2 && b->end_work.time.order.n == 0;
		sift_sbld_time_cut(b, k, true);
		raw_n = ev_n + (has_final ? 1 : 0);
		sift_emit_stream_key_begin(st);
		if (b->evictions > 0 && raw_n > 1)
		{
			uint64		mtotal = 0;

			emit_key_nodes_coalesced_stream(b, st, &l1_sec, &ev_nodes, ev_n,
											has_final ? &final_node : NULL, has_final ? &final_blk : NULL,
											pool_limit, remap, &rec.nnodes, &final, &mtotal);
			rec.root.member_count = (uint32) Min(mtotal, (uint64) UINT32_MAX);
		}
		else
		{
			bool		pending = has_final;

			for (uint32 j = 0; j < ev_n; j++)
			{
				NodeRec		node = raw_node_at(&ev_nodes, ev_n, NULL, j);

				if (pending && node_cmp(&node, &final_node) >= 0)
				{
					emit_node_direct(st, &l1_sec, &final_node, final_blk.data, remap, &final);
					pending = false;
				}
				emit_node_direct(st, &l1_sec, &node, NULL, remap, &final);
			}
			if (pending)
				emit_node_direct(st, &l1_sec, &final_node, final_blk.data, remap, &final);
			rec.nnodes = raw_n;
			rec.root.member_count = (uint32) Min(k->member_total, UINT32_MAX);
		}
		if (has_final && final_blk.data != NULL)
		{
			pfree(final_blk.data);
			final_blk.data = NULL;
		}
		rec.root.scope_key = k->scope_key;
		rec.root.key_epoch = b->spec.meta_epoch;
		if (has_time)
			rec.root.flags |= SIFT_L2_NULL_TIME_KNOWN | (k->has_null_time ? SIFT_L2_HAS_NULL_TIME : 0);
		rec.root.row_count = k->l2_all.row_count;
		rec.root.time_min = k->l2_all.has_time ? k->l2_all.time_min : 0;
		rec.root.time_max = k->l2_all.has_time ? k->l2_all.time_max : 0;
		if (rec.nnodes == 1)
			rec.root.flags |= SIFT_L2_SINGLE_L1;
		if (part_local)
			rec.root.flags |= SIFT_L2_PART_LOCAL;
		else
		{
			if (k->l2_months.n > 0) rec.root.flags |= SIFT_L2_HAS_MONTHS;
			if (b->end_work.time.order.n == 0)
			{
				initStringInfo(&l2);
				sift_l2_block_opt(&l2, &rec.root, &k->l2_all, &k->l2_months, sift_emit_stream_opt(st));
				rec.l2block = l2.data; rec.l2block_len = l2.len;
			}
			if (has_time)
			{
				if (k->l2_months.n > 1) sift_syear_from_months(&l2_years, b->spec.shape, &k->l2_months);
				rec.l2_years = &l2_years; rec.l2_days = &k->l2_days;
			}
		}
		if (k->excl != NULL && k->excl->all.row_count > 0)
		{
			excl_rec.all = k->excl->all;
			excl_rec.months = k->excl->months;
			excl_rec.days = k->excl->days;
			sift_syear_from_months(&excl_rec.years, b->spec.shape, &k->excl->months);
			rec.excl = &excl_rec;
		}
		{
			bool		any = false;

			for (uint32 q = 0; q < b->nrings; q++)
				any |= k->ring[q].n > 0;
			if (any)
			{
				initStringInfo(&slot);
				sift_rings_write(k->ring, b->nrings, 0, wide, &slot, &rec.root);
				if (rec.excl != NULL)
					sift_rings_excl_masks(k->ring, b->nrings, rec.excl->ring_excl_mask);
				rec.topk = slot.data;
				rec.topk_wide = wide;
			}
			for (uint32 q = 0; q < b->nrings; q++)
				sift_topk_release(&k->ring[q]);
		}
		if (b->end_work.time.order.n > 0)
			sift_sbld_time_emit(b, st, k, &rec);
		if (sift_mmap_stored(&k->mmap, final, rec.root.nmonths))
		{
			SiftScopeSection ranges = sift_scsort_finish(remap);

			initStringInfo(&mm);
			sift_mmap_write(&k->mmap, k->narrivals, &ranges, &mm);
			rec.monthmap = mm.data;
			rec.root.monthmap_len = mm.len;
			rec.root.flags |= SIFT_L2_HAS_MONTHMAP;
		}
		if (b->spec.end_peak_bytes != NULL && ((ki & 15) == 0 || ki + 1 == b->nactive))
		{
			/* check-complexity: allow mem-alloc-hot: strided every 16 keys only when optional end_peak_bytes is set */
			uint64		cur_bytes = (uint64) MemoryContextMemAllocated(b->mcxt, true);

			if (cur_bytes > *b->spec.end_peak_bytes)
				*b->spec.end_peak_bytes = cur_bytes;
		}
		if ((ki & 15) == 0)
			update_stream_room(b, st);
		sift_emit_stream_key_finish(st, &rec);
		if (!b->spec.partial)
			sift_progress_build_unit();

		sift_scsort_close(remap);
		if (raw != NULL)
			sift_scpool_close(&b->end_work.nodes);
		if (l2.data != NULL)
			pfree(l2.data);
		else
		{
			sift_scpool_close(&b->end_work.time.block);
			b->end_work.time = (TimeRuns) {0};
		}
		if (has_time)
			sift_syear_free(&l2_years);
		if (rec.excl != NULL)
			sift_syear_free(&excl_rec.years);
		if (slot.data != NULL) pfree(slot.data);
		if (mm.data != NULL) pfree(mm.data);
		release_key_acc(k);
		MemoryContextSwitchTo(prev_cx);
		MemoryContextReset(key_cx);
		b->key_cb = (MemoryContextCallback) {.func = sift_sbld_key_reset_cb, .arg = b}; MemoryContextRegisterResetCallback(key_cx, &b->key_cb);
	}
	if (raw != NULL)
	{
		sift_sbld_raw_close(raw);
		sift_scpool_close(&b->raw[b->raw_at]);
	}
	sift_mem_delete_release(key_cx);
	sift_scpool_close(&b->l1pool);
	sift_buffile_close(&b->spills);
	if (b->nodes != NULL) { pfree(b->nodes); b->nodes = NULL; }
	pfree(b->keys);
	b->keys = NULL;
	if (b->homes.parts.n > 0)
		em.route_parts = sift_scsort_finish(&b->homes.parts);
	em.dim_desc = b->spec.dim_desc;
	em.rollup_def = b->spec.shape.rollup;
	em.pairs = b->mask == NULL && !b->spec.partial ? b->pm : NULL;
	em.dict_src = &b->dict;
	if (b->has_part_ids && (b->spec.source == NULL || b->spec.source->write_owners == NULL))
	{
		em.part_owners = b->part_ids;
		em.part_phys_first = b->part_phys_first;
	}
	if (out_pcw.inited)
		sift_pcw_finish(&out_pcw, b->spec.shape, has_time, (b->spec.flags & SIFT_SMETA_DUAL_EXCL) != 0, true, &em.part_contrib);
	SiftScopePool mp_pool = {0};

	if (b->mpost.active)
	{
		sift_scpool_init(&mp_pool, b->run_cx, b->l1pool.limit);
		sift_scpool_attach_budget(&mp_pool, b->pool_budget);
		sift_mpost_finish_source(&b->mpost, b->spec.source, b->parts, b->has_part_ids ? b->part_ids : NULL, b->nparts, &mp_pool, &em.member_postings);
	}
	MemoryContextSwitchTo(b->out_cx);
	sift_emit_stream_finish(st, &em);
	if (b->mpost.active) sift_scpool_close(&mp_pool);
	sift_pcw_close(&out_pcw);
	sift_pcw_close(&b->pcw);
	sift_scsort_close(&b->homes.parts);
	sift_mpost_close(&b->mpost);
	*stp = NULL;
	MemoryContextSwitchTo(old);
}

void
sift_sbld_emit(SiftScopeBuild *b, StringInfo out, SiftScopeWrite *output)
{
	MemoryContext cx = CurrentMemoryContext;
	SiftEmitStream *volatile st = NULL;
	SiftScopePool *em_pool = MemoryContextAllocZero(b->run_cx, sizeof(SiftScopePool));

	PG_TRY();
	{
		build_end_emit(b, out, output, &st, em_pool);
		sift_scpool_close(em_pool);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		sift_emit_stream_abort(st);
		sift_scpool_close_unwind(em_pool);
		sift_scope_build_abort(b);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
}

void
sift_scope_build_end(SiftScopeBuild *b, StringInfo out, SiftScopeBuildStats *stats)
{
	if (b->nruns == 0)
		sift_sbld_emit(b, out, b->spec.output);
	else
		sift_sbld_runs_end(b, out);
	if (b->pool_budget != NULL && b->pool_budget->live_cx == b->mcxt)
		b->pool_budget->live_cx = NULL;
	sift_mem_end(&b->mem);
	if (stats != NULL)
		*stats = b->stats;
	b->closed = true;
	MemoryContextDelete(b->mcxt);
}

static void
run_close_files(SiftScopeBuild *b, void (*close_file) (BufFile *volatile *), void (*drop_em) (SiftEntityMonthAcc *))
{
	close_file(&b->spills);
	sift_sbld_end_close(&b->end_work, &b->homes.parts, close_file);
	close_file(&b->l0pool.spill.file);
	close_file(&b->entries_pool.spill.file);
	close_file(&b->l1pool.spill.file);
	close_file(&b->raw[0].spill.file);
	close_file(&b->raw[1].spill.file);
	sift_mpost_close_files(&b->mpost, close_file);
	drop_em(b->em);
	b->em = NULL;
}
static void
build_close_files(SiftScopeBuild *b, void (*close_file) (BufFile *volatile *), void (*drop_em) (SiftEntityMonthAcc *))
{
	if (b->closed) return;
	b->closed = true;
	run_close_files(b, close_file, drop_em);
	if (b->pool_budget != NULL && b->pool_budget->live_cx == b->mcxt) b->pool_budget->live_cx = NULL;
	sift_mem_end(&b->mem);
}
void
sift_scope_build_abort(SiftScopeBuild *b)
{
	if (b == NULL || b->closed) return;
	sift_pcw_abort(&b->pcw);
	build_close_files(b, sift_buffile_close_unwind, sift_em_drop_unwind);
}
void
sift_scope_build_reset_cb(void *arg)
{
	build_close_files(arg, sift_buffile_close_unwind, sift_em_drop_unwind);
}
void
sift_scope_build_run_reset_cb(void *arg)
{
	SiftScopeBuild *b = arg;
	if (!b->closed) run_close_files(b, sift_buffile_close_unwind, sift_em_drop_unwind);
}
