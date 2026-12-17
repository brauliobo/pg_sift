/*
 * col/f2/cube/build.c - builds the scope summary in one pass over the granules of the entity parts.
 *
 * Plain CREATE INDEX calls sift_scope_build_on_granule for every granule the part writer finishes, while its arrays and its pre-aggregate cube
 * are in cache; CREATE INDEX CONCURRENTLY calls sift_scope_build_pass2 over the parts already written, where a granule is read from its zone
 * map and its cube only. A granule of one member is answered by merging its cube into the cube of each key that owns the member: no row is
 * read. A granule of several members is decoded for the member, time and cube leaves only and cut into one thin cube for each key.
 *
 * What a key accumulates is bounded: one open level-1 node (at most SIFT_SCOPE_L1_CAP granules), the running level-2 cube and a ring of
 * SIFT_SCOPE_TOPK_CAP rows. When the accumulators of all keys pass the memory budget the key with the largest open node is flushed (a heap
 * finds it without a scan); when the flushed nodes' month cubes of level 2 are what holds the memory, the least recently touched keys write
 * theirs to a temporary file and read them back when the object is laid out. When the run still reaches its budget after eviction, between
 * two granules or two keys of one, the keys go out as a run (build_int.h), so the build holds no more keys than its budget takes.
 */
/* check-memory: allow-allocs the arrays follow the keys and the level-1 nodes of one run, which the budget bounds, and the parts of one build */
#include "core/host.h"
#include "core/bounds.h"
#include "storage/fd.h"
#include "core/cmp.h"
#include "core/granule_rows.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "col/f2/cube/build_int.h"

/* Cap per-L1 distinct members so high-cardinality scopes stay O(1) and fall back to [member_lo, member_hi]. */
#define L1_MEMBERS_CAP		4096

SiftScopeBuild *
sift_scope_build_begin(const SiftScopeBuildSpec *spec, SiftScopePairMap *pm)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "scope summary build");
	SiftScopeBuild *b = MemoryContextAllocZero(cx, sizeof(*b));

	SIFT_INVARIANT(spec->ntopk_rings <= SIFT_SCOPE_TOPK_RINGS_CAP && (spec->ntopk_rings <= 1 || spec->time_leaf >= 0),
				   "scope build: %u rings with time leaf %d", spec->ntopk_rings, spec->time_leaf);
	for (uint32 r = 1; r < Max(spec->ntopk_rings, 1); r++)
		SIFT_INVARIANT(spec->extra_leaf[r - 1] >= 0, "scope build: ring %u has no order leaf", r);
	b->mcxt = cx;
	b->out_cx = MemoryContextGetParent(cx);
	b->spec = *spec;
	SIFT_INVARIANT(spec->output == NULL || spec->output->len == 0, "scope build: the output is not empty");
	b->multi_part_ids = spec->multi_part_ids;
	if (spec->source != NULL)
	{
		b->total_granules = spec->source->granules;
		b->has_part_ids = spec->source->write_owners != NULL;
		b->multi_part_ids |= spec->source->multi_part_ids;
	}
	b->pm = pm;
	b->nrings = Max(spec->ntopk_rings, 1);
	for (uint32 r = 0; r < b->nrings; r++)
		b->depth[r] = sift_scope_ring_depth(spec, pm->nkeys, r);
	SIFT_INVARIANT(!(spec->flags & SIFT_SMETA_CLUSTERED_11) || !(spec->flags & SIFT_SMETA_CLUSTERED_PP), "scope build: both clusterings");
	SIFT_INVARIANT(!(spec->flags & SIFT_SMETA_MULTISET) || !(spec->flags & SIFT_SMETA_CLUSTERED), "scope build: a multiset scope is not clustered");
	SIFT_INVARIANT(!(spec->flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) || spec->null_filter_leaf >= 0, "scope build: a null filter on leaf %d", spec->null_filter_leaf);
	b->spec.flags = b->nrings > 1 ? b->spec.flags | SIFT_SMETA_MULTI_TOPK : b->spec.flags & ~SIFT_SMETA_MULTI_TOPK;
	b->budget = spec->mem_budget > 0 ? spec->mem_budget : SIFT_SCOPE_BUILD_MEM_DEF;
	sift_mem_init_sub(&b->mem, "scope_build", cx, false, b->budget);
	b->reset_cb.func = sift_scope_build_reset_cb;
	b->reset_cb.arg = b;
	MemoryContextRegisterResetCallback(cx, &b->reset_cb);
	sift_sdict_init(&b->dict, cx);
	b->gran_cx = sift_mem_allocset_exact_create(cx, "scope summary build granule");
	b->run_cx = sift_mem_allocset_exact_create(cx, "scope summary build run");
	b->acc_cx = sift_mem_allocset_exact_create(cx, "scope summary build keys");
	b->acc_limit = b->acc_room = b->budget / 2;
	sift_sbld_state_begin(b);
	return b;
}

uint32
sift_scope_build_add_part_owned(SiftScopeBuild *b, uint64 part_gen, uint32 ngranules, uint64 part_id)
{
	uint32		base = b->total_granules;
	IN_BUILD(b);

	sift_phase_visit(sift_resource_id(scope_refresh_part_local, add_part_owned_visits, count));
	if (b->nparts == b->cap_parts)
	{
		b->cap_parts = b->cap_parts == 0 ? 16 : b->cap_parts * 2;
		b->parts = b->parts == NULL ? MemoryContextAlloc(b->mcxt, sizeof(*b->parts) * b->cap_parts) : repalloc(b->parts, sizeof(*b->parts) * b->cap_parts);
		b->part_ids = b->part_ids == NULL ? MemoryContextAllocZero(b->mcxt, sizeof(*b->part_ids) * b->cap_parts) : repalloc(b->part_ids, sizeof(*b->part_ids) * b->cap_parts);
		b->part_phys_first = b->part_phys_first == NULL ? MemoryContextAllocZero(b->mcxt, sizeof(*b->part_phys_first) * b->cap_parts) : repalloc(b->part_phys_first, sizeof(*b->part_phys_first) * b->cap_parts);
	}
	b->parts[b->nparts] = (SiftScopePartMapEntry) {part_gen, base, ngranules};
	b->part_phys_first[b->nparts] = 0;
	b->part_ids[b->nparts++] = part_id;
	sift_sbld_note_part_id(b, part_id);
	b->total_granules += ngranules;
	OUT_BUILD();
	return base;
}

uint32
sift_scope_build_add_part(SiftScopeBuild *b, uint64 part_gen, uint32 ngranules)
{
	return sift_scope_build_add_part_owned(b, part_gen, ngranules, 0);
}

void
sift_scope_build_set_last_phys_first(SiftScopeBuild *b, uint32 phys_first)
{
	if (b->nparts > 0 && b->part_phys_first != NULL)
		b->part_phys_first[b->nparts - 1] = phys_first;
}

void
sift_scope_build_ring_order(SiftScopeBuild *b, const SiftTopKOrder *order)
{
	b->ring_order = order;
}

const uint32 *
sift_scope_dict_map(SiftScopeBuild *b, uint32 n, const char *const *strs)
{
	uint32	   *map = MemoryContextAlloc(b->mcxt, sizeof(uint32) * Max(n, 1));

	for (uint32 i = 0; i < n; i++)
		map[i] = sift_sdict_intern(&b->dict, strs[i], strlen(strs[i]));
	return map;
}

void
sift_scope_build_seed_dict(SiftScopeBuild *b, const SiftScopeMeta *old)
{
	char	   *owned = NULL;
	SiftScopeMeta flat = *old;
	const SiftScopeMeta *src = old;

	if (old->dict.p == NULL && old->dict.len <= SIFT_SCOPE_POOL_INLINE)
	{
		flat.dict.p = sift_scope_bytes_view(&old->dict, 0, old->dict.len, &owned);
		src = &flat;
	}
	for (uint32 code = 0;; code++)
	{
		char	   *str_owned = NULL;
		uint32		len;
		const char *str = sift_scope_dict_get(src, code, &len, &str_owned);

		if (str == NULL)
			break;
		SIFT_INVARIANT(sift_sdict_intern(&b->dict, str, len) == code, "scope summary: a damaged dictionary");
		if (str_owned != NULL)
			pfree(str_owned);
	}
	if (owned != NULL)
		pfree(owned);
	sift_scope_build_seed_strs(b, b->spec.append_dict, b->spec.append_dict_len, b->spec.append_dict_n);
}

void
sift_scope_build_seed_strs(SiftScopeBuild *b, const char *const *strs, const uint32 *lens, uint32 n)
{
	for (uint32 i = 0; i < n; i++)
		(void) sift_sdict_intern(&b->dict, strs[i], lens != NULL ? lens[i] : (uint32) strlen(strs[i]));
}

void
sift_scope_build_set_mask(SiftScopeBuild *b, const SiftScopeGranMask *mask)
{
	b->mask = mask;
}

/* The key takes the granule: always, unless sharding or a mask limits the granules of each key */
static bool
key_takes(const SiftScopeBuild *b, uint32 ord, uint32 gidx)
{
	uint32		lo,
				hi;

	if (!sift_sbld_key_in_shard(b, ord))
		return false;
	if (b->mask == NULL || (gidx >= b->mask->all_lo && gidx < b->mask->all_hi))
		return true;
	lo = b->mask->off[ord];
	hi = b->mask->off[ord + 1];
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (b->mask->gidx[mid] == gidx)
			return true;
		if (b->mask->gidx[mid] < gidx)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

/* ---------------------------------------------------------------------------
 * 1. Level-1 nodes
 * ------------------------------------------------------------------------- */

static void
member_note(KeyAcc *k, int64 member, bool coded)
{
	if (k->nrefs == 0 && k->mcount == 0)
		k->mlo = k->mhi = member;
	k->mlo = Min(k->mlo, member);
	k->mhi = Max(k->mhi, member);
	if (k->mcount == 0 || member != k->last_member)
		k->mcount++;
	k->last_member = member;
	if (coded)
	{
		if (k->nmembers > 0 && k->members[k->nmembers - 1] == member)
			return;
		if (k->nmembers == k->capmembers)
		{
			if (k->capmembers >= L1_MEMBERS_CAP)
			{
				k->nmembers = sift_i64_sort_unique(k->members, k->nmembers);
				if (k->nmembers > (L1_MEMBERS_CAP * 3) / 4)
				{
					pfree(k->members);
					k->members = NULL;
					k->nmembers = 0;
					k->capmembers = 0;
					k->members_unknown = true;
					return;
				}
			}
			else
			{
				k->capmembers = k->capmembers == 0 ? 64 : Min(k->capmembers * 2, L1_MEMBERS_CAP);
				k->members = k->members == NULL ? palloc(k->capmembers * sizeof(int64)) : repalloc(k->members, k->capmembers * sizeof(int64));
			}
		}
		k->members[k->nmembers++] = member;
	}
}
static void
node_append(SiftScopeBuild *b, const NodeRec *n)
{
	if (b->nnodes == b->capnodes)
	{
		b->capnodes = b->capnodes == 0 ? 64 : b->capnodes * 2;
		/* check-memory: allow L1 node directory may exceed 1 GiB at large key/granule scale */
		b->nodes = b->nodes == NULL ? MemoryContextAllocHuge(CurrentMemoryContext, (Size) b->capnodes * sizeof(NodeRec)) : repalloc_huge(b->nodes, (Size) b->capnodes * sizeof(NodeRec));
	}
	b->nodes[b->nnodes++] = *n;
}
static bool has_time(const SiftScopeBuild *b)
{
	return b->spec.time_leaf >= 0;
}

static bool roll_day_to_month(const SiftScopeBuild *b)
{
	return has_time(b) && (sift_sbld_l1_meas_only(b) ||
						   (b->spec.shape.ndims == 0 && b->spec.shape.nrollups == 0 && b->spec.shape.ndsets == 0));
}

void
sift_sbld_encode_l1_node(SiftScopeBuild *b, KeyAcc *k, NodeRec *n, StringInfo blk)
{
	SiftScopeL1Node *d = &n->d;
	bool		has_members = !k->members_unknown;
	bool		excl = k->l1_excl != NULL && k->l1_excl->all.row_count > 0;

	memset(n, 0, sizeof(*n));
	initStringInfo(blk);
	d->flags = k->impure ? SIFT_L1_HAS_IMPURE : SIFT_L1_ALL_PURE;
	d->member_lo = k->mlo;
	d->member_hi = k->mhi;
	d->member_count = k->mcount;
	if (has_members && k->nmembers > 0)
		k->nmembers = sift_i64_sort_unique(k->members, k->nmembers);
	sift_sbld_l1_materialize(b, k);
	if (roll_day_to_month(b) && k->l1_days.n > 0)
		sift_smonth_from_days(&k->l1_months, sift_sbld_l1_shape(b), &k->l1_days);
	if (excl && sift_sbld_l1_meas_only(b) && k->l1_excl->days.n > 0)
		sift_smonth_from_days(&k->l1_excl->months, sift_sbld_l1_shape(b), &k->l1_excl->days);
	sift_smonth_sort(&k->l1_months);
	sift_l1_encode(blk, d, k->refs, k->nrefs, has_members ? k->members : NULL, has_members ? k->nmembers : 0, &k->l1_all, &k->l1_months, &k->l1_days,
				   excl ? &k->l1_excl->all : NULL, excl ? &k->l1_excl->months : NULL, excl ? &k->l1_excl->days : NULL);
	k->has_null_time |= b->spec.time_leaf >= 0 && !sift_scope_months_cover(&k->l1_months, d->row_count);
	n->block_len = blk->len;
	n->pm_ord = k->ord;
	n->first_arrival = k->first_arrival;
	n->part_id = k->open_part_id;
	b->stats.l1_flushes++;
	k->member_total += d->member_count;
}

static void
open_node_reset(SiftScopeBuild *b, KeyAcc *k, bool release)
{
	k->first_arrival = k->narrivals;
	k->nrefs = 0;
	k->impure = false;
	k->mcount = 0;
	k->nmembers = 0;
	k->members_unknown = false;
	if (!release)
	{
		sift_scube_clear(&k->l1_all);
		sift_smonth_clear(&k->l1_months);
		sift_sday_clear(&k->l1_days);
		k->l1_rows.len = 0;
		if (k->l1_excl != NULL)
		{
			sift_scube_clear(&k->l1_excl->all);
			sift_smonth_clear(&k->l1_excl->months);
			sift_sday_clear(&k->l1_excl->days);
		}
		return;
	}
	sift_sbld_release_open_l1(k);
	sift_scube_init_group(&k->l1_all, sift_sbld_l1_shape(b));
}

void
sift_sbld_release_open_l1(KeyAcc *k)
{
	sift_scube_free(&k->l1_all);
	sift_smonth_free(&k->l1_months);
	sift_sday_free(&k->l1_days);
	sift_sbld_excl_free(&k->l1_excl);
	if (k->l1_rows.data != NULL)
		pfree(k->l1_rows.data);
	memset(&k->l1_rows, 0, sizeof(k->l1_rows));
	if (k->members != NULL)
		pfree(k->members);
	k->members = NULL;
	k->nmembers = k->capmembers = 0;
	k->nrefs = 0;
}

/*
 * Writes the open node of a key to the level-1 pool and folds its cubes into the key's running level-2 cubes. release: the arrays of the open
 * node go back to the allocator (an eviction wants the bytes back; a full node is followed by another that fills the same arrays)
 */
void
sift_sbld_fold_l1_to_l2(SiftScopeBuild *b, KeyAcc *k)
{
	const bool	excl = k->l1_excl != NULL && k->l1_excl->all.row_count > 0;
	const bool	l1_meas = sift_sbld_l1_meas_only(b);

	if (excl)
		sift_sbld_ensure_excl(b, k);
	if (!l1_meas)
	{
		sift_scube_merge(&k->l2_all, &k->l1_all, NULL);
		if (excl)
			sift_scube_merge(&k->excl->all, &k->l1_excl->all, NULL);
	}
	if (k->l2_from_l1)
		return;
	if (!l1_meas)
		sift_smonth_merge(&k->l2_months, b->spec.shape, &k->l1_months, NULL);
	sift_sday_merge(&k->l2_days, b->spec.shape, &k->l1_days, NULL);
	if (excl)
	{
		if (!l1_meas)
			sift_smonth_merge(&k->excl->months, b->spec.shape, &k->l1_excl->months, NULL);
		sift_sday_merge(&k->excl->days, b->spec.shape, &k->l1_excl->days, NULL);
	}
}

void
sift_sbld_flush_l1(SiftScopeBuild *b, KeyAcc *k, bool release)
{
	NodeRec		n;
	StringInfoData blk;

	if (k->nrefs == 0)
		return;
	sift_sbld_encode_l1_node(b, k, &n, &blk);
	sift_sbld_fold_l1_to_l2(b, k);
	open_node_reset(b, k, release || (Size) MemoryContextMemAllocated(b->acc_cx, true) > b->acc_limit / 2);
	n.block_off = b->l1pool.len;
	sift_scpool_append(&b->l1pool, blk.data, blk.len);
	pfree(blk.data);
	node_append(b, &n);
}

/* ---------------------------------------------------------------------------
 * 2. A granule
 * ------------------------------------------------------------------------- */

static void ref_append(KeyAcc *k, uint32 gidx, uint32 slice_id)
{
	if (k->nrefs == 0)
		k->first_arrival = k->narrivals;
	k->refs[k->nrefs++] = (SiftScopeGranRef) {gidx, slice_id};
	if (slice_id != SIFT_SCOPE_PURE_GRANULE)
		k->impure = true;
	k->narrivals++;
}

static void close_ref(SiftScopeBuild *b, KeyAcc *k)
{
	if (k->nrefs == SIFT_SCOPE_L1_CAP)
		sift_sbld_flush_l1(b, k, b->open_live > b->acc_room / 2);
	sift_sbld_account(b, k);
}

static void
tail_offer(SiftScopeBuild *b, KeyAcc *k, uint32 ring, const SiftScopeTail *t, uint32 nt, uint32 gidx, bool excl)
{
	if (b->spec.flags & SIFT_SMETA_MULTISET)
		return;
	for (uint32 i = 0; i < nt; i++)
		sift_topk_offer_excl(&k->ring[ring], t[i].time, gidx, t[i].row_ord, excl);
}

/* The zone of the order leaf of a ring in a granule: ring 0 is the time leaf */
static const SiftScopeZone *
ring_zone(const SiftScopeGranHead *h, uint32 ring)
{
	return ring == 0 ? &h->time : &h->extra_topk[ring - 1];
}

static inline bool
em_want(const SiftScopeBuild *b, uint32 gidx)
{
	return sift_em_live(b->em) && (b->mask == NULL || (gidx >= b->mask->all_lo && gidx < b->mask->all_hi));
}

/* The entity months of a pure granule (gc NULL: not read yet) */
static void
em_fold_granule(SiftScopeBuild *b, const SiftScopeGranSource *src, uint32 gidx, const SiftScopeGranHead *h, const SiftScopeGranCube *gc, uint8 is_excl)
{
	bool		by_rows;

	SRC_CALL(b, by_rows = sift_em_fold_granule(b->em, src, gidx, h, gc, has_time(b), is_excl));
	b->stats.row_decodes += by_rows;
	b->stats.cube_reads += !by_rows && gc == NULL;
}

/* The entity months of a multi-entity granule that no key cuts */
static void
em_fold_rows(SiftScopeBuild *b, const SiftScopeGranSource *src, uint32 gidx)
{
	const bool	dual = (b->spec.flags & SIFT_SMETA_DUAL_EXCL) != 0;
	const bool	filt = (b->spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0;
	bool		by_rows;

	SRC_CALL(b, by_rows = sift_em_fold_rows(b->em, src, gidx, filt, dual));
	b->stats.row_decodes += by_rows;
}

static void
key_ensure_l1_excl(SiftScopeBuild *b, KeyAcc *k)
{
	if (k->l1_excl == NULL)
	{
		k->l1_excl = MemoryContextAllocZero(b->excl_cx, sizeof(KeyExclAcc));
		sift_scube_init_group(&k->l1_excl->all, sift_sbld_l1_shape(b));
		sift_smonth_init(&k->l1_excl->months);
		sift_sday_init(&k->l1_excl->days);
	}
}

static uint32
store_slice(SiftScopeBuild *b, uint32 gidx, const SiftScopeCubeAcc *cube)
{
	StringInfoData sb;
	SiftScopeWrite *out = b->spec.output;
	const bool	direct = out != NULL && out->append != NULL;
	const Size	entry_bytes = sift_scope_l0_entry_bytes(!has_time(b));
	uint64		off = direct ? out->len : b->l0pool.len;
	uint64		id = b->spec.slice_base + b->entries_pool.len / entry_bytes;
	SiftScopeL0SliceEntry e = {gidx, (uint32) cube->row_count, 0, 0,
		cube->has_time ? cube->time_min : 0, cube->has_time ? cube->time_max : 0};

	if (id >= SIFT_SCOPE_INLINE_SCAN)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("too many level-0 scope slices"),
						errhint("Use fewer keys per member or cluster the scope.")));
	initStringInfo(&sb);
	sift_scube_write(&sb, cube);
	e.cube_off = (uint32) off;
	e.cube_len = sb.len;
	if (direct)
		sift_scope_write(out, sb.data, sb.len);
	else
		sift_scpool_append(&b->l0pool, sb.data, sb.len);
	pfree(sb.data);
#ifdef SIFT_TESTING
	b->directory_hash = hash_bytes_extended((const unsigned char *) &e, sizeof(e), b->directory_hash);
#endif
	sift_scpool_append(&b->entries_pool, &e, entry_bytes);
	return (uint32) id;
}

static bool
first_owner(const SiftScopePairMap *pm, int64 member, SiftScopeOwners *owners, uint32 *first)
{
	*owners = sift_spm_owners(pm, member);
	return sift_spm_next(owners, first);
}

/* A granule that belongs wholly to the keys of a member: its cube merges into each, no row is read */
static void
granule_whole(SiftScopeBuild *b, const SiftScopeGranSource *src, uint32 gidx, const SiftScopeGranHead *h, SiftScopeOwners owners, uint32 ord, bool all_excl)
{
	SiftScopeGranCube gc;
	SiftScopeCubeAcc remapped;
	const SiftScopeCubeAcc *stored = NULL;
	SiftScopeTail tail[SIFT_SCOPE_TOPK_RINGS_CAP][SIFT_SCOPE_TOPK_CAP];
	uint32		nt[SIFT_SCOPE_TOPK_RINGS_CAP] = {0};
	bool		tail_read[SIFT_SCOPE_TOPK_RINGS_CAP] = {false},
				cube_read = false;
	bool		single = h->member.has_min_max && h->member.nnull == 0 && h->member.min == h->member.max;

	memset(&gc, 0, sizeof(gc));
	do
	{
		KeyAcc	   *k;
		uint32		slice = all_excl ? SIFT_SCOPE_INLINE_SCAN : SIFT_SCOPE_PURE_GRANULE;

		if (!key_takes(b, ord, gidx))
			continue;
		if (!cube_read)
		{
			SRC_CALL(b, src->cube(src->arg, gidx, &gc));
			b->stats.cube_reads++;
			cube_read = true;
			if (b->spec.store_l0 && !all_excl)
			{
				stored = gc.all;
				if (gc.map != NULL)
				{
					MemoryContext old = MemoryContextSwitchTo(b->gran_cx);

					sift_scube_init(&remapped, gc.all->shape);
					sift_scube_merge(&remapped, gc.all, gc.map);
					stored = &remapped;
					MemoryContextSwitchTo(old);
				}
			}
			if (single && em_want(b, gidx) && sift_sbld_em_in_shard(b, h->member.min))
				em_fold_granule(b, src, gidx, h, &gc, all_excl ? 1 : 0);
		}
		sift_sbld_cut_if_full(b);
		k = sift_sbld_key_acc(b, ord);
		sift_sbld_part_switch(b, k);
		sift_sbld_fold_gran_cube(b, k, &gc, all_excl);
		if (single)
			member_note(k, h->member.min, !k->members_unknown);
		else
		{
			k->mlo = k->nrefs == 0 ? h->member.min : Min(k->mlo, h->member.min);
			k->mhi = k->nrefs == 0 ? h->member.max : Max(k->mhi, h->member.max);
			k->mcount += Max(h->member_distinct, 1);
			k->members_unknown = true;
		}
		if (!all_excl || !(b->spec.flags & SIFT_SMETA_NULL_FILTERED))
			for (uint32 r = 0; r < b->nrings; r++)
			{
				const SiftScopeZone *z = ring_zone(h, r);

				if (!has_time(b) || !z->has_min_max || !sift_topk_wants(&k->ring[r], z->max))
					continue;
				if (!tail_read[r])
				{
					SRC_CALL(b, nt[r] = src->tail_ring(src->arg, gidx, r, SIFT_SCOPE_TOPK_CAP, tail[r]));
					tail_read[r] = true;
					b->stats.tail_reads++;
				}
				tail_offer(b, k, r, tail[r], nt[r], gidx, all_excl);
			}
		if (stored != NULL)
			slice = store_slice(b, gidx, stored);
		ref_append(k, gidx, slice);
		close_ref(b, k);
	} while (sift_spm_next(&owners, &ord));
	if (single && !cube_read && em_want(b, gidx) && sift_sbld_em_in_shard(b, h->member.min))
		em_fold_granule(b, src, gidx, h, NULL, all_excl ? 1 : 0);
	if (stored == &remapped)
		sift_scube_free(&remapped);
}

static uint32
member_rows(SiftMemberships *m, uint32 *sel)
{
	const uint64 group = m->head >> 31;
	uint32		n = 0;

	sift_phase_visit(sift_resource_id(scope_cube_cut, member_rows_visits, count));
	do
	{
		sel[n++] = m->head & INT32_MAX;
		sift_sbld_member_next(m);
	} while (m->head >> 31 == group && n < SIFT_GRANULE_ROWS);
	return n;
}

static void
offer_run_topk(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows, uint32 gidx, const SiftMemberRun *rn, bool excl)
{
	if (!has_time(b) || (b->spec.flags & SIFT_SMETA_MULTISET))
		return;
	for (uint32 r = rn->start; r < (uint32) rn->start + rn->len; r++)
	{
		if ((rows->time_null == NULL || !rows->time_null[r]) && sift_topk_wants(&k->ring[0], rows->time[r]))
			sift_topk_offer_excl(&k->ring[0], rows->time[r], gidx, r, excl);
		for (uint32 q = 1; q < b->nrings; q++)
			if ((rows->want_extra >> (q - 1) & 1) && (rows->extra_null[q - 1] == NULL || !rows->extra_null[q - 1][r]) &&
				sift_topk_wants(&k->ring[q], rows->extra[q - 1][r]))
				sift_topk_offer_excl(&k->ring[q], rows->extra[q - 1][r], gidx, r, excl);
	}
}

static void
fold_member_cube(SiftScopeBuild *b, KeyAcc *k, SiftMemberFold *mf, bool excl, SiftScopeCubeAcc *thin)
{
	SiftScopeGranCube gc = {
		.all = excl ? &mf->excl_all : &mf->all,
		.months = (excl ? mf->excl_months.n : mf->months.n) > 0 ? (excl ? &mf->excl_months : &mf->months) : NULL,
		.days = (excl ? mf->excl_days.n : mf->days.n) > 0 ? (excl ? &mf->excl_days : &mf->days) : NULL,
	};

	if (thin != NULL)
		sift_scube_merge(thin, &mf->all, NULL);
	sift_sbld_fold_gran_cube(b, k, &gc, excl);
}

static void
cut_apply_excl_run(SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows, const SiftScopeDictMap *map,
				   uint32 gidx, const SiftMemberRun *rn, SiftMemberFold *folds, uint32 *seen, uint32 gen, bool dual)
{
	if (folds != NULL)
	{
		if (seen[rn->uid] != gen)
		{
			SiftMemberFold *mf = &folds[rn->uid];

			seen[rn->uid] = gen;
			fold_member_cube(b, k, mf, true, NULL);
			if (dual && !(b->spec.flags & SIFT_SMETA_NULL_FILTERED))
				member_note(k, mf->member, !k->members_unknown);
		}
		if (dual && !(b->spec.flags & SIFT_SMETA_NULL_FILTERED))
			offer_run_topk(b, k, rows, gidx, rn, true);
		return;
	}
	sift_sbld_cut_excl_rows(b, k, rows, map, rn->start, rn->len);
	if (dual && !(b->spec.flags & SIFT_SMETA_NULL_FILTERED))
	{
		member_note(k, rows->member[rn->start], !k->members_unknown);
		offer_run_topk(b, k, rows, gidx, rn, true);
	}
}

/* A granule of several members: runs folded per member once, then merged into each owner key */
static bool
granule_cut(SiftScopeBuild *b, const SiftScopeGranSource *src, uint32 gidx, const SiftScopeGranHead *h, uint32 skip_ord)
{
	SiftScopeRows rows;
	const SiftScopeDictMap *map = NULL;
	SiftMemberships mset = {.cx = b->gran_cx, .head = UINT64_MAX, .no_uid = b->budget < 512 * 1024};
	SiftMemberFold *folds = NULL;
	uint32	   *sel = NULL;
	uint32	   *seen = NULL;
	uint32		seen_gen = 0;
	uint32		first_ord = UINT32_MAX;
	bool		one_key = true;
	bool		dual = (b->spec.flags & SIFT_SMETA_DUAL_EXCL) != 0,
				want_em = em_want(b, gidx);
	bool		fold_members;

	sift_phase_visit(sift_resource_id(scope_cube_cut, granule_cut_visits, count));
	if (b->spec.key_shard_n > 1 && h->member.has_min_max && h->member.nnull == 0 && h->member.min == h->member.max &&
		!(want_em && sift_sbld_em_in_shard(b, h->member.min)))
	{
		SiftScopeOwners chk = sift_spm_owners(b->pm, h->member.min);
		uint32		o;
		bool		need = false;

		while (!need && sift_spm_next(&chk, &o))
			need = (o != skip_ord && sift_sbld_key_in_shard(b, o));
		if (!need)
			return false;
	}
	memset(&rows, 0, sizeof(rows));
	rows.want_filter = b->spec.row_filter || (b->spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0;
	for (uint32 r = 1; r < b->nrings; r++)
		if (!(b->spec.flags & SIFT_SMETA_MULTISET) && h->extra_topk[r - 1].has_min_max)
			rows.want_extra |= 1U << (r - 1);
	SRC_CALL(b, src->rows(src->arg, gidx, &rows, &map));
	want_em = want_em && sift_em_live(b->em);
	if (rows.n == 0)
		return false;
	b->stats.row_decodes++;
	if (sift_sbld_mpost_want(b, gidx) && !(b->spec.flags & SIFT_SMETA_CLUSTERED_PP) && !(h->member.has_min_max && h->member.nnull == 0 && h->member.min == h->member.max))
		sift_mpost_note_rows(&b->mpost, b->cur_part_id, gidx, rows.member, rows.member_null, rows.n, h);
	for (uint32 r = !want_em && rows.has_first_owners && rows.first_owners_pm == b->pm ? rows.first_owned_row : 0; r < rows.n;)
	{
		int64		m;
		bool		excl = rows.excluded != NULL && rows.excluded[r];
		uint32		start = r,
					len = 1;
		SiftScopeOwners owners;
		uint32		ord;
		uint32		run_idx = UINT32_MAX;

		if (rows.member_null != NULL && rows.member_null[r])
		{
			r++;
			continue;
		}
		if (excl && !dual)
		{
			r++;
			continue;
		}
		m = rows.member[r];
		while (r + len < rows.n &&
			   (rows.member_null == NULL || !rows.member_null[r + len]) &&
			   ((rows.excluded != NULL && rows.excluded[r + len]) == excl) &&
			   rows.member[r + len] == m)
			len++;
		if (want_em && sift_sbld_em_in_shard(b, m))
			for (uint32 j = start; j < start + len; j++)
				sift_em_add_row_map(b->em, m, &rows, j, map, excl ? 1 : 0);
		owners = rows.has_first_owners && rows.first_owners_pm == b->pm && start == rows.first_owned_row
			? (SiftScopeOwners) {b->pm, rows.first_owners_pos, rows.first_owners_end} : sift_spm_owners(b->pm, m);
		while (sift_spm_next(&owners, &ord))
			if (ord != skip_ord && key_takes(b, ord, gidx))
			{
				if (mset.no_uid)
					for (uint32 j = start; j < start + len; j++)
						sift_sbld_member_put(&mset, ord, j, excl);
				else
				{
					if (run_idx == UINT32_MAX)
						run_idx = sift_sbld_run_put(&mset, start, len, sift_sbld_run_uid(&mset, m), excl);
					sift_sbld_member_put(&mset, ord, run_idx, excl);
				}
				if (first_ord == UINT32_MAX) first_ord = ord;
				else if (ord != first_ord) one_key = false;
			}
		r += len;
	}
	if (mset.total == 0)
		return true;
	sift_sbld_member_sort(&mset);
#ifdef SIFT_TESTING
	b->memberships += mset.row_total;
	b->membership_spills += mset.file != NULL;
	if (mset.file != NULL)
		sift_f2_scope_opt_stats.membership_spills++;
#endif
	sel = mset.items != NULL ? (uint32 *) mset.items : MemoryContextAlloc(b->gran_cx, sizeof(uint32) * SIFT_GRANULE_ROWS);
	b->gran_peak = Max(b->gran_peak, Max(mset.peak, MemoryContextMemAllocated(b->gran_cx, true)) + sizeof(mset));
	fold_members = mset.nuniq > 0 && (uint64) mset.nuniq <= 64 && rows.n >= mset.nuniq * 2 &&
		b->budget >= 512 * 1024 &&
		(Size) mset.nuniq * (65536 + (Size) (b->spec.shape.ndims + b->spec.shape.nrollups + b->spec.shape.nmeas) * 65536 * (b->spec.time_leaf >= 0 ? 8 : 1)) <= b->budget / 4;
	if (fold_members)
	{
		folds = sift_sbld_fold_members(b, &rows, map, mset.runs, mset.nruns, mset.nuniq);
		seen = MemoryContextAllocZero(b->gran_cx, sizeof(uint32) * mset.nuniq);
	}
	while (mset.head != UINT64_MAX)
	{
		uint32		ord = mset.head >> 32, slice = SIFT_SCOPE_PURE_GRANULE, nkey_inc = 0;
		KeyAcc	   *k;
		SiftScopeCubeAcc thin;
		bool		stored, independent;

		sift_sbld_cut_if_full(b);
		k = sift_sbld_key_acc(b, ord);
		sift_sbld_part_switch(b, k);
		if (mset.head >> 31 == (uint64) ord * 2)
		{
			uint32		gen = fold_members ? ++seen_gen : 0;

			while (mset.head >> 31 == (uint64) ord * 2)
			{
				uint32		nruns = member_rows(&mset, sel);

				key_ensure_l1_excl(b, k);
				for (uint32 i = 0; i < nruns; i++)
				{
					SiftMemberRun tmp = {(uint16) sel[i], 1, 1, UINT16_MAX};
					cut_apply_excl_run(b, k, &rows, map, gidx, mset.runs != NULL ? &mset.runs[sel[i]] : &tmp, folds, seen, gen, dual);
				}
			}
		}
		if (mset.head >> 32 != ord)
		{
			ref_append(k, gidx, SIFT_SCOPE_INLINE_SCAN);
			close_ref(b, k);
			continue;
		}
		uint32		nruns = member_rows(&mset, sel);
		uint32		gen = fold_members ? ++seen_gen : 0;

		for (uint32 i = 0; i < nruns; i++)
			nkey_inc += mset.runs != NULL ? mset.runs[sel[i]].len : 1;
		stored = (b->spec.store_l0 && (one_key || nkey_inc == h->nrows)) ||
			mset.head >> 32 == ord ||
			(nkey_inc != h->nrows && nkey_inc >= sift_scope_min_slice_rows(h->nrows));
		independent = stored && sift_scope_independent_slices(b->spec.flags, b->spec.time_leaf);
		if (independent)
			sift_sbld_flush_l1(b, k, false);
		sift_scube_init(&thin, b->spec.shape);
		for (;;)
		{
			for (uint32 i = 0; i < nruns; i++)
			{
				SiftMemberRun tmp = {(uint16) sel[i], 1, 0, UINT16_MAX};
				const SiftMemberRun *rn = mset.runs != NULL ? &mset.runs[sel[i]] : &tmp;
				if (fold_members)
				{
					if (seen[rn->uid] != gen)
					{
						SiftMemberFold *mf = &folds[rn->uid];

						seen[rn->uid] = gen;
						fold_member_cube(b, k, mf, false, stored ? &thin : NULL);
						member_note(k, mf->member, !k->members_unknown);
					}
					offer_run_topk(b, k, &rows, gidx, rn, false);
				}
				else
				{
					uint32		rids[SIFT_GRANULE_ROWS];

					for (uint32 j = 0; j < rn->len; j++)
						rids[j] = rn->start + j;
					if (stored)
						sift_scube_add_rows(&thin, &rows, rids, rn->len, map, b->spec.bin_cut);
					sift_sbld_l1_push_rows(b, k, &rows, rids, rn->len, map);
					member_note(k, rows.member[rn->start], !k->members_unknown);
					offer_run_topk(b, k, &rows, gidx, rn, false);
				}
			}
			if (mset.head >> 32 != ord)
				break;
			nruns = member_rows(&mset, sel);
			for (uint32 i = 0; i < nruns; i++)
				nkey_inc += mset.runs != NULL ? mset.runs[sel[i]].len : 1;
		}
		if (stored)
			slice = store_slice(b, gidx, &thin);
		else if (nkey_inc != h->nrows)
			slice = SIFT_SCOPE_INLINE_SCAN;
		ref_append(k, gidx, slice);
		if (independent)
			sift_sbld_flush_l1(b, k, false);
		close_ref(b, k);
		sift_scube_free(&thin);
	}
	if (folds != NULL)
		sift_sbld_free_member_folds(folds, mset.nuniq);
	pfree(sel);
	if (mset.runs != NULL) pfree(mset.runs);
	if (mset.file != NULL) BufFileClose(mset.file);
	return true;
}

/* The rows of a granule the scope holds: all of them, or with a null filter those whose filter leaf is NULL */
static uint32
live_rows(const SiftScopeBuild *b, const SiftScopeGranHead *h)
{
	if (!(b->spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)))
		return h->nrows;
	SIFT_INVARIANT(h->has_filter_zone, "scope build: a granule of a null filtered scope has the zone of its filter leaf");
	return h->filter.nnull;
}

static uint64
part_gen_of(const SiftScopeBuild *b, uint32 gidx)
{
	uint32		lo = 0,
				hi = b->nparts;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		const SiftScopePartMapEntry *p = &b->parts[mid];

		if (p->base_granule_idx + p->ngranules <= gidx)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < b->nparts ? b->parts[lo].part_gen : 0;
}

static void
note_homes(SiftScopeBuild *b, const SiftScopeGranSource *src, uint32 gidx, const SiftScopeGranHead *h)
{
	sift_homes_runs(&b->homes, src, gidx, h, b->caller);
	sift_homes_keep_part(&b->homes, b->spec.source != NULL ? b->spec.source->active_gen : part_gen_of(b, gidx));
}
void
sift_scope_build_on_granule(SiftScopeBuild *b, const SiftScopeGranSource *src, uint32 gidx)
{
	SiftScopeGranHead h;
	SiftScopeOwners owners;
	uint32		first;
	bool		dual = (b->spec.flags & SIFT_SMETA_DUAL_EXCL) != 0;
	uint32		nlive;
	IN_BUILD(b);

	CHECK_FOR_INTERRUPTS();
	memset(&h, 0, sizeof(h));
	MemoryContextReset(b->gran_cx);
	b->in_granule = true;
	b->cur_part_id = b->has_part_ids ? (b->spec.source != NULL && b->spec.source->write_owners != NULL ? b->spec.source->active_part_id : sift_scope_part_id_in(b->parts, b->part_ids, b->nparts, gidx)) : 0;
	sift_em_set_part(b->em, b->cur_part_id);
	SRC_CALL(b, src->head(src->arg, gidx, &h));
	b->stats.granules++;
	if (h.nrows > 0 && (b->spec.flags & SIFT_SMETA_CLUSTERED_PP))
		note_homes(b, src, gidx, &h);
	if (sift_sbld_mpost_want(b, gidx) && ((b->spec.flags & SIFT_SMETA_CLUSTERED_PP) || (h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max)))
		sift_mpost_note_granule(&b->mpost, b->cur_part_id, gidx, &h, NULL, (b->spec.flags & SIFT_SMETA_CLUSTERED_PP) ? &b->homes : NULL, b->caller);
	nlive = live_rows(b, &h);
	if (h.nrows == 0 || (nlive == 0 && !dual))
		b->stats.skipped++;
	else if (nlive == 0 && dual)
	{
		if (h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max &&
			first_owner(b->pm, h.member.min, &owners, &first))
			granule_whole(b, src, gidx, &h, owners, first, true);
		else
			granule_cut(b, src, gidx, &h, UINT32_MAX);
		b->stats.skipped++;
	}
	else if (b->spec.row_filter || nlive < h.nrows)
	{
		if (granule_cut(b, src, gidx, &h, UINT32_MAX))
			b->stats.impure++;
		else
			b->stats.skipped++;
	}
	else if (h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max)
	{
		if (first_owner(b->pm, h.member.min, &owners, &first))
		{
			b->stats.pure++;
			granule_whole(b, src, gidx, &h, owners, first, false);
		}
		else
		{
			if (em_want(b, gidx) && sift_sbld_em_in_shard(b, h.member.min))
				em_fold_granule(b, src, gidx, &h, NULL, 0);
			b->stats.skipped++;
		}
	}
	else if ((b->spec.flags & SIFT_SMETA_CLUSTERED) && h.has_key_zone && h.key.nnull == 0 && h.key.min == h.key.max)
	{
		int32		ord = h.key.min == SIFT_SCOPE_UNASSIGNED_KEY ? -1 : sift_spm_key_ordinal(b->pm, h.key.min);
		uint32		o = (uint32) ord;
		uint32		fit;

		if (b->spec.flags & SIFT_SMETA_CLUSTERED_11)
			sift_homes_runs(&b->homes, src, gidx, &h, b->caller);
		fit = sift_homes_fit(&b->homes, b->pm, o);

		if (ord >= 0 && !(fit & SIFT_HOMES_LACK))
		{
			b->stats.pure++;
			granule_whole(b, src, gidx, &h, (SiftScopeOwners) {0}, o, false);
		}
		if (fit != 0)
		{
			b->stats.impure++;
			granule_cut(b, src, gidx, &h, (fit & SIFT_HOMES_LACK) ? UINT32_MAX : o);
		}
		else
		{
			if (ord < 0)
				b->stats.skipped++;
			if (em_want(b, gidx))
				em_fold_rows(b, src, gidx);
		}
	}
	else if (h.member.has_min_max && !sift_spm_range_hits(b->pm, h.member.min, h.member.max))
	{
		if (sift_sbld_mpost_want(b, gidx) && !(b->spec.flags & SIFT_SMETA_CLUSTERED_PP))
			sift_mpost_note_granule(&b->mpost, b->cur_part_id, gidx, &h, src, NULL, b->caller);
		b->stats.skipped++;
		if (em_want(b, gidx))
			em_fold_rows(b, src, gidx);
	}
	else
	{
		b->stats.impure++;
		granule_cut(b, src, gidx, &h, UINT32_MAX);
	}
	b->run_granules++;
	b->in_granule = false;
	sift_sbld_enforce_budget(b);
	OUT_BUILD();
}

#include "core/progress.h"
void sift_scope_build_pass2(SiftScopeBuild *b, const SiftScopeGranSource *src)
{
	for (uint32 g = 0; g < b->total_granules; g++) {
		SiftScopeGranHead h = {0}; src->head(src->arg, g, &h);
		sift_scope_build_on_granule(b, src, g); sift_progress_build_rows(h.nrows);
	}
}
void sift_scope_build_pass_list(SiftScopeBuild *b, const SiftScopeGranSource *src, const uint32 *gidx, uint32 n)
{
	for (uint32 i = 0; i < n; i++) {
		SIFT_INVARIANT(gidx[i] < b->total_granules && (i == 0 || gidx[i - 1] < gidx[i]), "scope build: a granule list that is not ascending or out of the parts");
		SiftScopeGranHead h = {0}; src->head(src->arg, gidx[i], &h);
		sift_scope_build_on_granule(b, src, gidx[i]); sift_progress_build_rows(h.nrows);
	}
}
