/*
 * col/f2/cube/assemble.c - the second half of a refresh (refresh.c decides what goes): builds the nodes that go again, joins them with the nodes
 * that stay, and writes the new object.
 *
 * A key of the plans keeps every level-1 node of the old object that the plan does not drop, as bytes. The granules of the dropped nodes, and of
 * the members that came in, are built again by the same build as the first one over a pair map of those keys alone, limited to the granules of
 * their masks. The key's root is the sum of the cubes of its nodes (old and new), its month map the old one and the new one with the ordinals of
 * the granules moved to where their nodes now are, and its ring the entries of the old ring that are not on a dropped granule with the entries of
 * the new one, as far down as both are complete (a ring that is not full says so: SIFT_L2_TOPK_PARTIAL, and the read goes on in the month map).
 * Every other key is copied as bytes (the join of the nodes is join.c's). A level-0 slice is named by exactly one node, so the slices that die are those of the dropped nodes; their
 * bytes leave the pool and their numbers stay, until the dead are more than the live: then the slices are numbered again and the refs of every
 * node that has one follow.
 */
/* check-memory: allow-allocs the arrays follow the keys, level-1 nodes and slices of one summary, which the refresh holds by design */
#include "core/host.h"
#include "storage/fd.h"

#include "core/cmp.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/mpost.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/cube/probe.h"
#include "col/f2/cube/wire.h"

static int
u32_cmp(const void *a, const void *b)
{
	return sift_cmp_u32(a, b);
}

void
sift_plan_drops_ex(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec,
				   const SiftScopePairMap *pm, const SiftScopeDirty *dirty,
				   const SiftScopeGranSource *src, const SiftScopeGranRange *retired, uint32 nretired,
				   SiftKeyPlan *p, uint64 *sub_granules, SiftRefreshJob *job)
{
	uint32		cap = 0;
	uint64		exact_grans = 0, after_part_grans = 0;

	p->drop = NULL; p->dead_slices = NULL; p->ndrop = p->ndead = 0;
	if (p->old == NULL) return;
	sift_plan_key_repair(old, spec, pm, dirty, src, retired, nretired, p, sub_granules, &exact_grans, &after_part_grans);
	for (uint32 i = 0; i < p->old->l1_count; i++)
	{
		const SiftScopeL1Node *nd = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
		const uint64 mask = p->dirty_refs != NULL ? p->dirty_refs[i] : 0;
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];

		if (!p->dirty_node[i] && mask == 0) continue;
		sift_scope_node_refs(old, nd, refs);
		if (p->ndrop + nd->nrefs > cap)
		{
			cap = Max(cap * 2, p->ndrop + nd->nrefs);
			p->drop = p->drop == NULL ? palloc(sizeof(uint32) * cap) : repalloc(p->drop, sizeof(uint32) * cap);
			p->dead_slices = p->dead_slices == NULL ? palloc(sizeof(uint32) * cap) : repalloc(p->dead_slices, sizeof(uint32) * cap);
		}
		for (uint32 q = 0; q < nd->nrefs; q++)
		{
			if (!p->dirty_node[i] && !(mask & (UINT64_C(1) << q))) continue;
			p->drop[p->ndrop++] = refs[q].global_granule_idx;
			if (SIFT_SCOPE_REF_SLICED(refs[q].slice_id))
				p->dead_slices[p->ndead++] = refs[q].slice_id;
		}
	}
	if (p->ndrop > 0) qsort(p->drop, p->ndrop, sizeof(uint32), u32_cmp);
#ifdef SIFT_TESTING
	if (job != NULL)
	{
		job->exact_posting_hit_granules += exact_grans;
		job->granules_after_part_expand += after_part_grans;
		job->granules_after_key_expand += p->ndrop;
	}
#else
	(void) job; (void) after_part_grans;
#endif
}

static bool
join_key_stream(SiftEmitStream *st, const SiftRefreshJob *job, const SiftScopeMeta *fresh, const SiftKeyPlan *plan,
				uint32 o_ord, const SiftScopeL2Root *froot, bool wide, SiftJoinRefFn ref_fn, void *ref_arg)
{
	const SiftJoinSrc src[2] = {
		{
			.meta = job->old, .root = plan->old, .root_ord = o_ord,
			.dirty_node = plan->dirty_node, .dirty_refs = plan->dirty_refs, .patched_nodes = plan->patched_nodes,
			.kept_cube = plan->kept_cube, .kept_months = plan->kept_months, .kept_days = plan->kept_days, .kept_excl = plan->kept_excl,
			.drop = plan->drop, .ndrop = plan->ndrop
		},
		{.meta = fresh, .root = froot, .root_ord = UINT32_MAX}
	};

	uint32		depth[SIFT_SCOPE_TOPK_RINGS_CAP];

	for (uint32 r = 0; r < job->old->ntopk_rings; r++)
		depth[r] = sift_scope_ring_depth(&job->spec, job->sub->nkeys, r);
	return sift_join_key_stream(st, &job->spec, plan->key, src, 2, depth, job->old->ntopk_rings, wide, false, ref_fn, ref_arg);
}

typedef struct SliceRank
{
	const uint32 *rank;
	uint32		base;
	uint32		live_old;
} SliceRank;

static SiftScopeGranRef
ranked_ref(void *arg, SiftScopeGranRef ref)
{
	const SliceRank *r = arg;

	if (SIFT_SCOPE_REF_SLICED(ref.slice_id))
		ref.slice_id = ref.slice_id < r->base ? r->rank[ref.slice_id] : r->live_old + (ref.slice_id - r->base);
	return ref;
}

#define EM_AFFECTED_CAP			4096U
#define EM_UNMAPPED_SCAN_MAX	1024U

static inline bool
bit_test(const uint64 *bits, uint32 g)
{
	return (bits[g >> 6] & (UINT64CONST(1) << (g & 63))) != 0;
}

static inline void
bit_set(uint64 *bits, uint32 g)
{
	bits[g >> 6] |= UINT64CONST(1) << (g & 63);
}

static bool
i64_in_sorted(const int64 *v, uint32 n, int64 x)
{
	uint32		pos = sift_i64_lower_bound(v, n, x);

	return pos < n && v[pos] == x;
}

static void
i64_push(int64 **arr, uint32 *n, uint32 *cap, int64 v)
{
	if (*n == *cap)
	{
		*cap = *cap == 0 ? 64 : *cap * 2;
		*arr = *arr == NULL ? palloc(sizeof(int64) * (*cap)) : repalloc(*arr, sizeof(int64) * (*cap));
	}
	(*arr)[(*n)++] = v;
}

static uint32
i64_dedup(int64 *arr, uint32 n)
{
	uint32		u = 0;

	if (n <= 1)
		return n;
	qsort(arr, n, sizeof(int64), sift_cmp_i64);
	for (uint32 i = 0; i < n; i++)
		if (u == 0 || arr[u - 1] != arr[i])
			arr[u++] = arr[i];
	return u;
}

static void
em_collect_section_ents(const SiftScopeSection *sec, int64 **arr, uint32 *n, uint32 *cap)
{
	SiftScopeEntityMonthHeader hdr;
	SiftScopeEntityMonthEntry buf[64];
	int64		prev = 0;
	bool		have = false;

	if (sec->len < sizeof(hdr))
		return;
	sift_scope_bytes_read(sec, sec->len - sizeof(hdr), sizeof(hdr), &hdr);
	if (hdr.magic != SIFT_ENT_MONTH_MAGIC || hdr.nentries == 0)
		return;
	for (uint32 pos = 0; pos < hdr.nentries;)
	{
		uint32		take = Min((uint32) 64, hdr.nentries - pos);

		sift_scope_bytes_read(sec, hdr.entries_off + (uint64) pos * sizeof(buf[0]),
							  (uint64) take * sizeof(buf[0]), buf);
		for (uint32 i = 0; i < take; i++)
		{
			if (!have || buf[i].entity_id != prev)
			{
				i64_push(arr, n, cap, buf[i].entity_id);
				prev = buf[i].entity_id;
				have = true;
			}
		}
		pos += take;
	}
}

/* The members whose pairs the refresh changes, ascending: the pairs of the job are not theirs in the old object */
void
sift_refresh_job_changed(SiftRefreshJob *job, const SiftScopeDirty *dirty, uint32 ndirty)
{
	int64	   *v = NULL;
	uint32		n = 0,
				cap = 0;

	for (uint32 d = 0; d < ndirty; d++)
		for (uint32 i = 0; i < dirty[d].nmembers; i++)
			i64_push(&v, &n, &cap, dirty[d].members[i]);
	job->changed = v;
	job->nchanged = i64_dedup(v, n);
}

static void
i64_push_all(int64 **arr, uint32 *n, uint32 *cap, const int64 *v, uint32 nv, bool skip_unassigned)
{
	for (uint32 j = 0; j < nv; j++)
		if (!skip_unassigned || v[j] != SIFT_SCOPE_UNASSIGNED_KEY)
			i64_push(arr, n, cap, v[j]);
}

/* Appends the keys whose nodes in the old object hold the rows of e: its old pairs or route, or the pairs of the job when the old object records
 * neither and the refresh does not change the pairs of e; returns how many */
static uint32
em_old_keys(const SiftRefreshJob *job, int64 e, int64 **keys, uint32 *nkeys, uint32 *cap)
{
	const SiftScopeMeta *old = job->old;
	const uint32 before = *nkeys;
	int64		kbuf[32];

	if (old->pair_ckpt_v2.len > 0 || old->member_keys.len > 0)
	{
		uint32		nk = sift_scope_member_keys(old, e, kbuf, lengthof(kbuf));
		int64	   *big = nk > lengthof(kbuf) ? palloc(sizeof(int64) * nk) : kbuf;

		if (big != kbuf)
			(void) sift_scope_member_keys(old, e, big, nk);
		i64_push_all(keys, nkeys, cap, big, nk, false);
		if (big != kbuf)
			pfree(big);
	}
	if (old->ent_route.len > 0)
	{
		uint32		nh = 0;

		if (sift_scope_ent_route(old, e, kbuf, lengthof(kbuf), &nh) != SIFT_ROUTE_NONE && nh > 0)
		{
			int64	   *big = nh > lengthof(kbuf) ? palloc(sizeof(int64) * nh) : kbuf;

			if (big != kbuf)
				(void) sift_scope_ent_route(old, e, big, nh, &nh);
			i64_push_all(keys, nkeys, cap, big, nh, true);
			if (big != kbuf)
				pfree(big);
		}
	}
	if (old->pair_ckpt_v2.len == 0 && old->member_keys.len == 0 && old->ent_route.len == 0 && job->pairs != NULL && !i64_in_sorted(job->changed, job->nchanged, e))
	{
		SiftScopeOwners it = sift_spm_owners(job->pairs, e);
		uint32		ord;

		while (sift_spm_next(&it, &ord))
			i64_push(keys, nkeys, cap, sift_spm_key_of(job->pairs, ord));
	}
	return *nkeys - before;
}

/* Every entity of the old entity months that no key of the old object holds, and every member whose pairs change: a retired part may have held
 * rows of them that no level-1 node names */
static void
em_collect_unmapped_ents(const SiftRefreshJob *job, int64 **ents, uint32 *n, uint32 *cap)
{
	int64	   *old_ents = NULL,
			   *keys = NULL;
	uint32		nold = 0,
				cap_old = 0,
				nkeys = 0,
				cap_keys = 0;

	i64_push_all(ents, n, cap, job->changed, job->nchanged, false);
	em_collect_section_ents(&job->old->entity_month, &old_ents, &nold, &cap_old);
	for (uint32 i = 0; i < nold; i++)
	{
		nkeys = 0;
		if (em_old_keys(job, old_ents[i], &keys, &nkeys, &cap_keys) == 0)
			i64_push(ents, n, cap, old_ents[i]);
	}
	if (old_ents != NULL)
		pfree(old_ents);
	if (keys != NULL)
		pfree(keys);
}

/* Collects sorted unique entity_ids that may have rows in retired parts or have rows in newly added compacted parts */
static bool
em_collect_affected_ents(const SiftRefreshJob *job, const SiftScopeMeta *fresh, uint64 added_grans, int64 **out, uint32 *nout)
{
	const SiftScopeMeta *old = job->old;
	int64	   *ents = NULL;
	uint32		n = 0,
				cap = 0;

	if (added_grans > 0 && fresh->entity_month.len > 0)
		em_collect_section_ents(&fresh->entity_month, &ents, &n, &cap);
	em_collect_unmapped_ents(job, &ents, &n, &cap);
	for (uint32 p = 0; p < job->nplans; p++)
	{
		const SiftKeyPlan *pl = &job->plans[p];

		if (pl->old == NULL || pl->dirty_node == NULL)
			continue;
		for (uint32 i = 0; i < pl->old->l1_count; i++)
		{
			const SiftScopeL1Node *nd;

			if (!pl->dirty_node[i])
				continue;
			nd = sift_scope_node_at(old, pl->old->l1_first + i, &(SiftScopeL1Node) {0});
			if (!(nd->flags & SIFT_L1_HAS_BLOOM) && nd->bloom_len > 0)
			{
				const uint64 boff = (nd->flags & SIFT_L1_REL_OFF) != 0 ? sift_scope_l1_base(old, nd) + nd->bloom_off : (uint64) nd->bloom_off;
				const uint32 nm = nd->bloom_len / sizeof(int64);
				int64	   *buf = palloc(sizeof(int64) * Max(nm, 1));

				sift_scope_bytes_read(&old->l1, boff, (uint64) nm * sizeof(int64), buf);
				i64_push_all(&ents, &n, &cap, buf, nm, false);
				pfree(buf);
			}
			else if (nd->member_count > 0)
			{
				if (job->sub == NULL)
				{
					if (ents != NULL)
						pfree(ents);
					*out = NULL;
					*nout = 0;
					return false;
				}
				sift_pck2_collect_node_ents(old, nd, job->sub, &ents, &n, &cap);
			}
		}
	}
	*nout = i64_dedup(ents, n);
	*out = ents;
	return true;
}

/* Marks only still-live old granules (< job->all_lo) that may contain an entity in affected[0..naffected) */
static bool
em_mark_affected_granules(const SiftRefreshJob *job, const SiftScopeGranSource *src,
						  const int64 *affected, uint32 naffected, uint64 live_old_grans, uint64 *scan_bits)
{
	const SiftScopeMeta *old = job->old;
	const uint64 nwords = ((uint64) job->all_lo + 63) / 64;
	uint64	   *live_bits = palloc0(sizeof(uint64) * Max(nwords, (uint64) 1));
	int64	   *keys = NULL,
			   *unmapped = NULL;
	uint32		nkeys = 0,
				cap_keys = 0,
				nunmapped = 0,
				cap_unmapped = 0;

	for (uint32 p = 0; p < job->nparts; p++)
	{
		const SiftScopePartMapEntry *pe = &job->parts[p];

		if (pe->part_gen == 0 || pe->base_granule_idx >= job->all_lo)
			continue;
		for (uint32 g = pe->base_granule_idx; g < pe->base_granule_idx + pe->ngranules && g < job->all_lo; g++)
			bit_set(live_bits, g);
	}
	for (uint32 i = 0; i < naffected; i++)
		if (em_old_keys(job, affected[i], &keys, &nkeys, &cap_keys) == 0)
			i64_push(&unmapped, &nunmapped, &cap_unmapped, affected[i]);
	nkeys = i64_dedup(keys, nkeys);
	for (uint32 k = 0; k < nkeys; k++)
	{
		SiftScopeL2Root rbuf;
		const SiftScopeL2Root *r = sift_scope_l2_find(old, keys[k], &rbuf);

		if (r == NULL)
			continue;
		for (uint32 i = 0; i < r->l1_count; i++)
		{
			const SiftScopeL1Node *nd = sift_scope_node_at(old, r->l1_first + i, &(SiftScopeL1Node) {0});
			SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];

			if (!sift_scope_node_hits_any(old, nd, affected, naffected))
				continue;
			SIFT_INVARIANT(nd->nrefs <= SIFT_SCOPE_L1_CAP, "scope refresh em: node of %u refs", nd->nrefs);
			sift_scope_node_refs(old, nd, refs);
			for (uint32 q = 0; q < nd->nrefs; q++)
			{
				uint32		g = refs[q].global_granule_idx;

				if (g < job->all_lo && bit_test(live_bits, g))
				{
					if (job->part_ids != NULL && job->ndirty_part_ids > 0)
					{
						uint64		pid = sift_scope_part_id_in(job->parts, job->part_ids, job->nparts, g);

						if (pid != 0 && !sift_u64_in_sorted(job->dirty_part_ids, job->ndirty_part_ids, pid))
						{
							if (keys != NULL) pfree(keys);
							if (unmapped != NULL) pfree(unmapped);
							pfree(live_bits);
							return false;
						}
					}
					bit_set(scan_bits, g);
				}
			}
		}
	}
	if (keys != NULL)
		pfree(keys);
	if (nunmapped > 0)
	{
		if (live_old_grans > EM_UNMAPPED_SCAN_MAX)
		{
			pfree(unmapped);
			pfree(live_bits);
			return false;
		}
		for (uint32 g = 0; g < job->all_lo; g++)
		{
			SiftScopeGranHead h = {0};

			if (!bit_test(live_bits, g) || bit_test(scan_bits, g))
				continue;
			src->head(src->arg, g, &h);
			if (h.nrows > 0 && (!h.member.has_min_max || sift_set_meets_i64(unmapped, nunmapped, h.member.min, h.member.max)))
				bit_set(scan_bits, g);
		}
		pfree(unmapped);
	}
	pfree(live_bits);
	return true;
}

/* A granule of one member folded whole: without the rows its cube must tell the months of all of them, else false */
static bool
em_fold_whole(SiftEntityMonthAcc *acc, const SiftScopeGranSource *src, uint32 g, const SiftScopeGranHead *h, bool has_time, uint8 is_excl)
{
	SiftScopeGranCube gc = {0};

	if (src->rows != NULL)
	{
		(void) sift_em_fold_granule(acc, src, g, h, NULL, has_time, is_excl);
		return true;
	}
	if (has_time && h->time.nnull > 0 && h->time.nnull < h->nrows)
		return false;
	src->cube(src->arg, g, &gc);
	if (has_time && h->time.nnull == 0 && (gc.months == NULL || gc.months->n == 0))
		return false;
	(void) sift_em_fold_granule(acc, src, g, h, &gc, has_time, is_excl);
	return true;
}

static bool
rebuild_affected_em(const SiftRefreshJob *job, const SiftScopeGranSource *src,
					const int64 *affected, uint32 naffected, const uint64 *scan_bits,
					uint64 pool_inline, SiftScopePool *out_pool)
{
	const SiftScopeBuildSpec *spec = &job->spec;
	const bool	has_time = spec->time_leaf >= 0;
	const bool	dual = (spec->flags & SIFT_SMETA_DUAL_EXCL) != 0;
	const bool	filt = (spec->flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0;
	MemoryContext em_cx = sift_mem_allocset_create(CurrentMemoryContext, "scope refresh em");
	MemoryContext gcx = sift_mem_allocset_create(em_cx, "scope refresh em gran");
	Size		budget = spec->mem_budget > 0 ? (Size) spec->mem_budget / 4 : (Size) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1);
	SiftEntityMonthAcc *acc = sift_em_begin(em_cx, spec->shape, spec->bin_cut, Max(budget, (Size) (64 * 1024)), 0);
	SiftScopeWrite wr = {.append = sift_scpool_write_cb, .arg = out_pool, .read = sift_scpool_read};
	const uint64 nwords = ((uint64) job->all_lo + 63) / 64;
	bool		ok;

	for (uint64 w = 0; w < nwords; w++)
	{
		uint64		bits = scan_bits[w];

		while (bits != 0)
		{
			uint32		g = (uint32) (w * 64 + (uint64) __builtin_ctzll(bits));
			SiftScopeGranHead h = {0};
			MemoryContext prev_cx = MemoryContextSwitchTo(gcx);

			bits &= bits - 1;
			CHECK_FOR_INTERRUPTS();
			if (job->part_ids != NULL)
				sift_em_set_part(acc, sift_scope_part_id_in(job->parts, job->part_ids, job->nparts, g));
			src->head(src->arg, g, &h);
			if (h.nrows > 0)
			{
				const bool	single_mem = h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max;
				const bool	all_live = !filt || (h.has_filter_zone && h.filter.nnull == h.nrows);
				const bool	all_excl = filt && h.has_filter_zone && h.filter.nnull == 0;
				bool		handled = false;

				if (single_mem && affected != NULL && !i64_in_sorted(affected, naffected, h.member.min))
					handled = true;
				else if (single_mem && !spec->row_filter && src->cube != NULL && (all_live || (dual && all_excl)))
				{
					handled = em_fold_whole(acc, src, g, &h, has_time, all_excl ? 1 : 0);
#ifdef SIFT_TESTING
					if (handled)
						((SiftRefreshJob *) job)->em_repair_rows += h.nrows;
#endif
				}
				if (!handled && (!all_excl || dual) && src->rows == NULL)
				{
					MemoryContextSwitchTo(prev_cx);
					sift_em_drop(acc);
					MemoryContextDelete(em_cx);
					return false;
				}
				if (!handled && (!all_excl || dual))
				{
					SiftScopeRows rows = {.want_filter = filt || spec->row_filter};
					const SiftScopeDictMap *map = NULL;

					src->rows(src->arg, g, &rows, &map);
#ifdef SIFT_TESTING
					((SiftRefreshJob *) job)->em_repair_rows += rows.n;
#endif
					for (uint32 r = 0; r < rows.n; r++)
					{
						bool		excl = rows.excluded != NULL && rows.excluded[r];

						if (rows.member_null != NULL && rows.member_null[r])
							continue;
						if (excl && !dual)
							continue;
						if (affected != NULL && !i64_in_sorted(affected, naffected, rows.member[r]))
							continue;
						sift_em_add_row_map(acc, rows.member[r], &rows, r, map, excl ? 1 : 0);
					}
				}
			}
			MemoryContextSwitchTo(prev_cx);
			MemoryContextReset(gcx);
		}
	}
	sift_scpool_init(out_pool, CurrentMemoryContext, pool_inline);
	ok = sift_em_finish(acc, &wr);
	if (!ok)
		sift_scpool_close(out_pool);
	MemoryContextDelete(em_cx);
	return ok;
}

static bool
refresh_part_local_em(const SiftRefreshJob *job, const SiftScopeMeta *fresh, const SiftScopeGranSource *src,
					  uint64 added_grans, uint64 pool_inline, SiftScopePool *out_pool, bool repair_all)
{
	const uint64 nwords = ((uint64) job->all_lo + 63) / 64;
	uint64	   *scan_bits = palloc0(sizeof(uint64) * Max(nwords, (uint64) 1));
	bool		any_live_dirty = false, have_rebuilt = false;
	SiftScopePool rebuilt_pool = {0};
	SiftScopeSection extras[2];
	uint32		nextras = 0;
	SiftScopeWrite em_wr;

	for (uint32 p = 0; p < job->nparts; p++)
	{
		const SiftScopePartMapEntry *pe = &job->parts[p];

		if (pe->part_gen == 0 || pe->base_granule_idx >= job->all_lo ||
			(!repair_all && (job->part_ids[p] == 0 ||
							 !sift_u64_in_sorted(job->dirty_part_ids, job->ndirty_part_ids, job->part_ids[p]))))
			continue;
		for (uint32 g = pe->base_granule_idx; g < pe->base_granule_idx + pe->ngranules && g < job->all_lo; g++, any_live_dirty = true)
			bit_set(scan_bits, g);
	}
	if (any_live_dirty)
	{
		have_rebuilt = rebuild_affected_em(job, src, NULL, 0, scan_bits, pool_inline, &rebuilt_pool);
		if (!have_rebuilt) { pfree(scan_bits); return false; }
		if (rebuilt_pool.len > 0 && nextras < 2)
			extras[nextras++] = sift_scpool_section(&rebuilt_pool);
	}
	pfree(scan_bits);
	if (added_grans > 0 && fresh->entity_month.len > 0 && nextras < 2)
		extras[nextras++] = fresh->entity_month;
	sift_scpool_init(out_pool, CurrentMemoryContext, pool_inline);
	out_pool->borrow_source = job->spec.output != NULL ? job->spec.output->borrow_source : NULL;
	em_wr = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = out_pool, .read = sift_scpool_read, .borrow = sift_scpool_borrow};
	if (repair_all)
		sift_em_merge_sections(extras, nextras, &em_wr);
	else
		sift_em_merge_filtered_parts(&job->old->entity_month, NULL, 0, job->dirty_part_ids, job->ndirty_part_ids, extras, nextras, &em_wr);
	if (have_rebuilt)
		sift_scpool_close(&rebuilt_pool);
	return true;
}

static bool
refresh_partial_em(const SiftRefreshJob *job, const SiftScopeMeta *fresh, const SiftScopeGranSource *src,
				   uint64 live_old_grans, uint64 added_grans, uint64 pool_inline, SiftScopePool *out_pool)
{
	const SiftScopeMeta *old = job->old;
	int64	   *affected = NULL;
	uint32		naffected = 0;
	uint32		old_entries = sift_em_nentries(&old->entity_month);
	SiftScopePool rebuilt_pool = {0};
	bool		have_rebuilt = false;
	SiftScopeSection extras[2];
	uint32		nextras = 0;
	SiftScopeWrite em_wr;

	if (job->part_ids != NULL && job->ndirty_part_ids > 0 && sift_em_has_parts(&old->entity_month))
		return refresh_part_local_em(job, fresh, src, added_grans, pool_inline, out_pool, false);

	if (!em_collect_affected_ents(job, fresh, added_grans, &affected, &naffected))
		return false;

	if (naffected > EM_AFFECTED_CAP ||
		(live_old_grans > 256 && old_entries > 0 && (uint64) naffected * 4 > old_entries))
	{
		if (affected != NULL)
			pfree(affected);
		return false;
	}
	if (naffected > 0)
	{
		const uint64 nwords = ((uint64) job->all_lo + 63) / 64;
		uint64	   *scan_bits = palloc0(sizeof(uint64) * Max(nwords, (uint64) 1));
		bool		ok;

		ok = em_mark_affected_granules(job, src, affected, naffected, live_old_grans, scan_bits);
		if (ok)
			have_rebuilt = rebuild_affected_em(job, src, affected, naffected, scan_bits, pool_inline, &rebuilt_pool);
		pfree(scan_bits);
		if (!ok || !have_rebuilt)
		{
			if (have_rebuilt)
				sift_scpool_close(&rebuilt_pool);
			pfree(affected);
			return false;
		}
		if (rebuilt_pool.len > 0 && nextras < 2)
			extras[nextras++] = sift_scpool_section(&rebuilt_pool);
	}
	if (added_grans > 0 && fresh->entity_month.len > 0 && nextras < 2)
		extras[nextras++] = fresh->entity_month;
	sift_scpool_init(out_pool, CurrentMemoryContext, pool_inline);
	out_pool->borrow_source = job->spec.output != NULL ? job->spec.output->borrow_source : NULL;
	em_wr = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = out_pool, .read = sift_scpool_read, .borrow = sift_scpool_borrow};
	sift_em_merge_filtered(&old->entity_month, affected, naffected, extras, nextras, &em_wr);
	if (have_rebuilt)
		sift_scpool_close(&rebuilt_pool);
	if (affected != NULL)
		pfree(affected);
	return true;
}

void
sift_refresh_run(const SiftRefreshJob *job, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats)
{
	const SiftScopeMeta *old = job->old;
	uint32		nl0 = old->hdr.nl0_slices,
				base,
				tomb = 0,
				ik = 0,
				ip = 0,
				live_old;
	uint64		live_granules = 0;
	bool	   *dead = palloc0(Max(nl0, 1));
	bool		renumber,
				wide = job->total_granules > SIFT_TOPK_COMPACT_GRANS;
	uint32	   *rank = palloc(sizeof(uint32) * Max(nl0, 1)),
			   *off = palloc0(sizeof(uint32) * (job->sub->nkeys + 1)),
			   *mgidx;
	uint64		total_mask = 0;
	const SiftKeyPlan **by_ord = palloc0(sizeof(*by_ord) * Max(job->sub->nkeys, 1));
	SiftScopeBuildSpec bs = job->spec;
	SiftScopeBuild *b;
	SiftScopePool scratch_pool;
	SiftScopeWrite scratch_out;
	bool		own_scratch = bs.scratch == NULL;
	SiftScopePool pool;
	SiftScopeMeta fresh;
	SiftScopeGranMask mask;
	SiftEmitStream *st;
	MemoryContext key_cx;
	SiftScopePool entries_pool;
	uint32		nentries = 0;
	SiftEmit	em;
	uint64		pool_inline = job->spec.pool_limit != 0 ? job->spec.pool_limit :
		sift_scope_inline_pool_cap((uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1));

	SIFT_INVARIANT(Max(job->spec.ntopk_rings, 1) == old->ntopk_rings, "scope refresh: %u rings against the %u of the object", job->spec.ntopk_rings, old->ntopk_rings);
	SIFT_INVARIANT((job->spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) == (old->hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) &&
				   ((job->spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) == 0 || job->spec.null_filter_leaf == sift_scope_null_filter_leaf(old)),
				   "scope refresh: the null filter of the spec is not the object's");
	for (uint32 i = 0; i < job->nparts; i++)
		if (job->parts[i].part_gen != 0)
			live_granules += job->parts[i].ngranules;
	for (uint32 i = 0; i < nl0; i++)
		dead[i] = sift_scope_slice_at(old, i, &(SiftScopeL0SliceEntry) {0})->cube_len == 0;
	for (uint32 p = 0; p < job->nplans; p++)
		for (uint32 i = 0; i < job->plans[p].ndead; i++)
			dead[job->plans[p].dead_slices[i]] = true;
	for (base = nl0; base > 0 && dead[base - 1]; base--)
		;
	for (uint32 i = 0, live = 0; i < base; i++)
	{
		tomb += dead[i];
		rank[i] = live;
		live += !dead[i];
	}
	live_old = base - tomb;
	renumber = tomb > live_old;
	if (!renumber)
	{
		pfree(rank);
		rank = NULL;
	}

	for (uint32 p = 0; p < job->nplans; p++)
	{
		int32		ord = sift_spm_key_ordinal(job->sub, job->plans[p].key);

		if (ord >= 0)
			by_ord[ord] = &job->plans[p];
	}
	for (uint32 o = 0; o < job->sub->nkeys; o++)
	{
		uint32		nm = by_ord[o] == NULL ? 0 : by_ord[o]->nmask;

		total_mask += nm;
		if (total_mask > UINT32_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope refresh granule mask exceeds %u entries", UINT32_MAX),
							errhint("Run a full summary rebuild or reduce dirty keys per refresh.")));
		off[o + 1] = (uint32) total_mask;
	}
	/* check-memory: allow refresh granule mask follows dirty keys and their granules */
	mgidx = MemoryContextAllocHuge(CurrentMemoryContext, sizeof(uint32) * Max(total_mask, (uint64) 1));
	for (uint32 o = 0; o < job->sub->nkeys; o++)
		if (by_ord[o] != NULL && by_ord[o]->nmask > 0)
			memcpy(mgidx + off[o], by_ord[o]->mask, sizeof(uint32) * by_ord[o]->nmask);
	mask = (SiftScopeGranMask) {off, mgidx, job->all_lo, job->all_hi};

	bs.slice_base = base;
	bs.flags |= old->hdr.flags & SIFT_SMETA_L1_MEAS_ONLY;
	if (job->nretired_gens == 0 && job->all_lo == job->all_hi)
		bs.flags &= ~SIFT_SMETA_ENTITY_MONTH;
	else if (old->hdr.flags & SIFT_SMETA_ENTITY_MONTH)
		bs.flags |= SIFT_SMETA_ENTITY_MONTH;
	else
		bs.flags &= ~SIFT_SMETA_ENTITY_MONTH;
	if (own_scratch)
	{
		sift_scpool_init(&scratch_pool, CurrentMemoryContext, pool_inline);
		scratch_out = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = &scratch_pool, .read = sift_scpool_read};
		bs.output = &scratch_out;
	}
	else
		bs.output = job->spec.scratch;
	b = sift_scope_build_begin(&bs, job->sub);
	sift_scope_build_seed_dict(b, old);
	for (uint32 i = 0; i < job->nparts; i++)
	{
		sift_scope_build_add_part_owned(b, job->parts[i].part_gen, job->parts[i].ngranules,
										job->part_ids != NULL ? job->part_ids[i] : 0);
		if (job->part_phys_first != NULL)
			sift_scope_build_set_last_phys_first(b, job->part_phys_first[i]);
	}
	sift_scope_build_set_mask(b, &mask);
	sift_scope_build_pass_list(b, src, job->pass, job->npass);
	sift_scope_build_end(b, NULL, stats);
	if (stats != NULL)
		stats->granules += job->sub_granules;
	pfree(off);
	pfree(mgidx);
	pfree(by_ord);
	const SiftScopeSection rebuilt = {.len = bs.output->len, .read = bs.output->read, .arg = bs.output->arg};
	SIFT_INVARIANT(sift_scope_meta_open_range(&fresh, &rebuilt, 0), "scope refresh: the rebuilt nodes do not open");

	sift_scpool_init(&pool, CurrentMemoryContext, pool_inline);
	sift_scpool_init_entries(&entries_pool, CurrentMemoryContext);
	pool.borrow_source = job->spec.output == NULL ? NULL : job->spec.output->borrow_source;
	for (uint32 i = 0; i < base; i++)
	{
		SiftScopeL0SliceEntry e = *sift_scope_slice_at(old, i, &(SiftScopeL0SliceEntry) {0});

		if (dead[i] && renumber)
			continue;
		if (dead[i])
			e = (SiftScopeL0SliceEntry) {0};
		else
		{
			const uint64 off = sift_scope_l0_cube_off(old, i, &e);

			if (!sift_scpool_borrow(&pool, &old->l0, off, e.cube_len))
				sift_scpool_append_section(&pool, &old->l0, off, e.cube_len);
		}
		e.cube_off = (uint32) (pool.len - e.cube_len);
		sift_scpool_append(&entries_pool, &e, sizeof(e));
		nentries++;
	}
	pfree(dead);
	for (uint32 i = 0; i < fresh.hdr.nl0_slices; i++)
	{
		SiftScopeL0SliceEntry e = *sift_scope_slice_at(&fresh, i, &(SiftScopeL0SliceEntry) {0});

		sift_scpool_append_section(&pool, &fresh.l0, sift_scope_l0_cube_off(&fresh, i, &e), e.cube_len);
		e.cube_off = (uint32) (pool.len - e.cube_len);
		sift_scpool_append(&entries_pool, &e, sizeof(e));
		nentries++;
	}

	memset(&em, 0, sizeof(em));
	em.hdr = old->hdr;
	em.hdr.flags = (em.hdr.flags & ~SIFT_SMETA_DICT64) | (fresh.hdr.flags & SIFT_SMETA_DICT64);
	em.pairs = job->pairs;
	em.map_meas = &old->map_meas;
	em.base_bins = old->has_base_bins ? &old->base_bins : NULL;
	em.list_meas = &old->list_meas;
	em.hdr.meta_epoch = job->spec.meta_epoch;
	em.hdr.schema_hash = job->spec.schema_hash;
	em.hdr.nparts = job->nparts;
	em.hdr.total_granules = job->total_granules;
	em.hdr.max_part_gen = job->max_part_gen;
	memcpy(em.hdr.stamps, job->spec.stamps, sizeof(em.hdr.stamps));
	em.parts = job->parts;
	em.part_owners = job->part_ids;
	em.part_phys_first = job->part_phys_first;
	em.l0 = sift_scpool_section(&pool);
	em.l0_entries = NULL;
	em.l0_entries_sec = sift_scpool_section(&entries_pool);
	em.l0_nentries = nentries;
	em.dict = fresh.dict;
	em.dim_desc = old->dim_desc;
	em.ndims_meta = old->ndims_meta;
	em.rollup_def = old->rollup_def;
	em.nrollups_meta = old->nrollups_meta;
	if (old->ent_route.len != 0 || fresh.ent_route.len != 0)
	{
		em.route_merge = true;
		em.route_a = old->ent_route;
		em.route_b = fresh.ent_route;
		em.retired_gens = job->retired_gens;
		em.nretired_gens = job->nretired_gens;
		em.route_max_gen = job->max_part_gen;
	}

	em.legacy_f2 = job->spec.legacy_f2;
	st = sift_emit_stream_begin(out, job->spec.output, &em, pool_inline, CurrentMemoryContext);
	if (!em.legacy_f2 && (old->dset_streams.len > 0 || old->lazy_groups.len > 0) &&
		old->hdr.nkeys > 0 && job->nplans * 4 < old->hdr.nkeys)
		sift_opt_writers_seed(sift_emit_stream_opt(st), old);
	/* SEC_SCOPE_L0_SLICE is already emitted; release L0 pools before per-key work */
	sift_scpool_close(&pool);
	sift_scpool_close(&entries_pool);
	em.l0 = (SiftScopeSection) {0};
	em.l0_entries = NULL;
	em.l0_entries_sec = (SiftScopeSection) {0};

	SiftPartContribWriter pcw = {0};
	const bool	track_pcontrib = job->part_ids != NULL &&
		(old->hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 &&
		sift_shape_needs_pcontrib(job->spec.shape) &&
		sift_part_ids_has_multi(job->part_ids, job->nparts);
	uint32		out_ord = 0;

	if (track_pcontrib)
		sift_pcw_init(&pcw, CurrentMemoryContext, pool_inline);
	key_cx = sift_mem_allocset_create(CurrentMemoryContext, "scope refresh key");
	while (ik < old->hdr.nkeys || ip < job->nplans)
	{
		const SiftScopeL2Root *o = ik < old->hdr.nkeys ? sift_scope_root_at(old, ik, &(SiftScopeL2Root) {0}) : NULL;
		const SiftKeyPlan *pl = ip < job->nplans ? &job->plans[ip] : NULL;
		MemoryContext prev_cx = MemoryContextSwitchTo(key_cx);
		SliceRank	sr = {rank, base, live_old};
		SiftJoinRefFn ref_fn = renumber ? ranked_ref : NULL;

		CHECK_FOR_INTERRUPTS();
		if (pl == NULL || (o != NULL && o->scope_key < pl->key))
		{
			sift_join_rec_copy_stream(st, old, ik, o, ref_fn, &sr);
			if (track_pcontrib)
				sift_pcw_copy_key_filtered(&pcw, out_ord, old, o, ik, NULL, 0);
			out_ord++;
			ik++;
		}
		else
		{
			const SiftScopeL2Root *f = sift_scope_l2_find(&fresh, pl->key, &(SiftScopeL2Root) {0});
			const bool	same = o != NULL && o->scope_key == pl->key;
			const uint32 o_ord = ik;

			if (same)
				ik++;
			ip++;
			if (same && f == NULL && pl->ndrop == 0)
			{
				sift_join_rec_copy_stream(st, old, o_ord, o, ref_fn, &sr);
				if (track_pcontrib)
					sift_pcw_copy_key_filtered(&pcw, out_ord, old, o, o_ord, NULL, 0);
				out_ord++;
			}
			else if (join_key_stream(st, job, &fresh, pl, same ? o_ord : UINT32_MAX, f, wide, ref_fn, &sr))
			{
				if (track_pcontrib)
				{
					if (same)
					{
						sift_pcw_copy_key_filtered(&pcw, out_ord, old, o, o_ord, pl->rebuilt_parts, pl->nrebuilt_parts);
						for (uint32 pi = 0; pi < pl->npatched_pcontrib; pi++)
							sift_pcw_add_bytes(&pcw, out_ord, pl->patched_pcontrib[pi].part_id,
											   pl->patched_pcontrib[pi].bytes, pl->patched_pcontrib[pi].len);
					}
					if (f != NULL)
						sift_pcw_copy_key_filtered(&pcw, out_ord, &fresh, f, sift_scope_root_ordinal(&fresh, f), NULL, 0);
				}
				out_ord++;
			}
		}
		MemoryContextSwitchTo(prev_cx);
		MemoryContextReset(key_cx);
	}
	if (track_pcontrib)
		sift_pcw_finish(&pcw, job->spec.shape, job->spec.time_leaf >= 0, (old->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0, true, &em.part_contrib);
	MemoryContextDelete(key_cx);
	if (rank != NULL)
		pfree(rank);

	{
		SiftScopePool em_pool = {0};
		bool		have_em_pool = false;

		if (old->hdr.flags & SIFT_SMETA_ENTITY_MONTH)
		{
			const uint64 added_grans = (uint64) (job->all_hi - job->all_lo);

			if (sift_em_has_unowned(&old->entity_month))
			{
				have_em_pool = (added_grans == 0 || (fresh.hdr.flags & SIFT_SMETA_ENTITY_MONTH)) &&
					refresh_part_local_em(job, &fresh, src, added_grans, pool_inline, &em_pool, true);
				if (have_em_pool) em.entity_month = sift_scpool_section(&em_pool);
				else em.hdr.flags &= ~SIFT_SMETA_ENTITY_MONTH;
			}
			else if (job->nretired_gens == 0 && added_grans == 0)
				em.entity_month = old->entity_month;
			else if (job->nretired_gens == 0 && (fresh.hdr.flags & SIFT_SMETA_ENTITY_MONTH))
			{
				if (fresh.entity_month.len > 0 && old->entity_month.len > 0)
				{
					const SiftScopeSection em_secs[2] = {old->entity_month, fresh.entity_month};
					SiftScopeWrite em_wr;

					sift_scpool_init(&em_pool, CurrentMemoryContext, pool_inline);
					em_pool.borrow_source = job->spec.output != NULL ? job->spec.output->borrow_source : NULL;
					have_em_pool = true;
					em_wr = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = &em_pool, .read = sift_scpool_read, .borrow = sift_scpool_borrow};
					sift_em_merge_sections(em_secs, 2, &em_wr);
					em.entity_month = sift_scpool_section(&em_pool);
				}
				else if (fresh.entity_month.len > 0)
					em.entity_month = fresh.entity_month;
				else
					em.entity_month = old->entity_month;
			}
			else if (live_granules == added_grans && (fresh.hdr.flags & SIFT_SMETA_ENTITY_MONTH))
				em.entity_month = fresh.entity_month;
			else if (live_granules > added_grans &&
					 (added_grans == 0 || (fresh.hdr.flags & SIFT_SMETA_ENTITY_MONTH)))
			{
				have_em_pool = refresh_partial_em(job, &fresh, src, live_granules - added_grans, added_grans, pool_inline, &em_pool);
				if (have_em_pool)
					em.entity_month = sift_scpool_section(&em_pool);
				else
					em.hdr.flags &= ~SIFT_SMETA_ENTITY_MONTH;
			}
			else
				em.hdr.flags &= ~SIFT_SMETA_ENTITY_MONTH;
		}
		SiftScopePool mp_pool = {0};

		sift_scpool_init(&mp_pool, CurrentMemoryContext, pool_inline);
		if (!sift_mpost_refresh_merge(old, &fresh, job, &mp_pool, &em.member_postings))
			SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: malformed member postings section"));
		sift_emit_stream_finish(st, &em);
		sift_scpool_close(&mp_pool);
		if (track_pcontrib)
			sift_pcw_close(&pcw);
		if (have_em_pool)
			sift_scpool_close(&em_pool);
	}
	sift_scope_meta_close(&fresh);
	if (own_scratch)
		sift_scpool_close(&scratch_pool);
}
