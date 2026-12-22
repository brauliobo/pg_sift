/*
 * col/f2/cube/row_delta.c - The repair of a key that only lost rows: the rows the source no longer counts leave the cubes,
 * nodes and partition contributions the summary keeps, and the level-0 slices of their granules are written again.
 */
/* check-memory: allow-allocs holds one key's taken rows, slices and partition states, bounded by its granule refs */
#include "core/host.h"

#include "core/bounds.h"
#include "core/cmp.h"
#include "core/memtrack.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/part_contrib.h"

/* The rows of a partition (0: of the key) the refresh takes out, and the rows of their members' granules that stay */
typedef struct DeltaPart
{
	uint64		part_id;
	SiftKeySubState taken;
	SiftKeySubState live;
} DeltaPart;

typedef struct Delta
{
	const SiftScopeBuildSpec *spec;
	const SiftScopePairMap *pm;
	int64		key;
	bool		dsets;			/* the cubes keep distinct sets: the rows that stay are read too */
	SiftScopeShape shape;
	bool		has_time;
	DeltaPart  *parts;			/* [0]: the key */
	uint32		nparts,
				cap;
	uint64	   *rows;			/* granule << 16 | row of every taken row */
	uint32		nrows,
				nrows_cap;
	uint64	   *moved;			/* granule << 16 | row of the taken rows of the granule read last that the source still counts */
	uint32		nmoved,
				nmoved_cap;
	SiftSliceSwap *slices;
	uint32		nslices,
				nslices_cap;
	uint64	   *sub_granules;
} Delta;

/* What a read of a granule folds its rows of the key into */
typedef struct Fold
{
	SiftKeySubState *into[3];
	uint32		ninto;
	SiftScopeCubeAcc *slice;
	bool		note_rows;		/* the rows it reads leave the key */
	SiftKeySubState *give;		/* the rows it reads of those taken from dl->rows[taken_from] on: they move, with these values */
	uint32		taken_from;
} Fold;

static bool
u32_has(const uint32 *v, uint32 n, uint32 x)
{
	return n > 0 && bsearch(&x, v, n, sizeof(uint32), sift_cmp_u32) != NULL;
}

static DeltaPart *
delta_part(Delta *dl, uint64 part_id)
{
	sift_phase_visit(sift_resource_id(scope_refresh_absorb, delta_part_visits, count));
	for (uint32 i = 0; i < dl->nparts; i++)
		if (dl->parts[i].part_id == part_id)
			return &dl->parts[i];
	if (dl->nparts == dl->cap)
		dl->parts = sift_scope_grow_array(dl->parts, &dl->cap, sizeof(*dl->parts), "scope taken partitions");
	dl->parts[dl->nparts].part_id = part_id;
	sift_scope_sub_state_init(&dl->parts[dl->nparts].taken, dl->shape, dl->has_time, false, false);
	sift_scope_sub_state_init(&dl->parts[dl->nparts].live, dl->shape, dl->has_time, false, false);
	return &dl->parts[dl->nparts++];
}

static const SiftScopeCubeAcc *
cube_of(const SiftKeySubState *st, int32 month)
{
	return month == SIFT_SCOPE_NO_MONTH ? &st->all : sift_smonth_find(&st->months, month);
}

static bool
dset_has(const SiftScopeCubeAcc *c, uint32 d, int64 id)
{
	uint32		n = 0;
	const int64 *ids = c != NULL && c->dset[d] != NULL ? sift_scube_dset_ids(c, d, &n) : NULL;

	return ids != NULL && sift_i64_has(ids, n, id);
}

/* A taken id leaves a distinct set when no row that stays in the granules of its member holds it */
static bool
delta_gone(const void *arg, uint32 d, int64 id, int32 month, uint64 part_id)
{
	const Delta *dl = arg;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, delta_gone_visits, count));
	for (uint32 i = 0; i < dl->nparts; i++)
		if (dl->parts[i].part_id == part_id)
			return dset_has(cube_of(&dl->parts[i].taken, month), d, id) && !dset_has(cube_of(&dl->parts[i].live, month), d, id);
	return false;
}

static void
note_row(uint64 **rows, uint32 *n, uint32 *cap, uint64 row)
{
	if (*n == *cap)
		*rows = sift_scope_grow_array(*rows, cap, sizeof(**rows), "scope taken rows");
	(*rows)[(*n)++] = row;
}

/* The rows of the key in the granule of ref that src counts, into what f names */
static void
fold_granule(Delta *dl, const SiftScopeGranSource *src, SiftScopeGranRef ref, const Fold *f)
{
	MemoryContext caller_cx = CurrentMemoryContext;
	MemoryContext gran_cx = sift_mem_allocset_exact_create(caller_cx, "scope take rows granule");
	const bool	pure = ref.slice_id == SIFT_SCOPE_PURE_GRANULE;
	SiftScopeRows rows = {0};
	const SiftScopeDictMap *map = NULL;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, fold_granule_visits, count));
	MemoryContextSwitchTo(gran_cx);
	src->rows(src->arg, ref.global_granule_idx, &rows, &map);
	MemoryContextSwitchTo(caller_cx);
	(*dl->sub_granules)++;
	for (uint32 r = 0; r < rows.n; r++)
	{
		if ((rows.excluded != NULL && rows.excluded[r]) || (rows.member_null != NULL && rows.member_null[r]) ||
			(!pure && !sift_spm_owns_key(dl->pm, rows.member[r], dl->key)))
			continue;
		for (uint32 i = 0; i < f->ninto; i++)
			sift_scope_fold_row(f->into[i], &rows, r, map, dl->spec->bin_cut, false);
		if (f->slice != NULL)
			sift_scube_add_row(f->slice, &rows, r, map, dl->spec->bin_cut);
		if (f->give != NULL && sift_u64_has(dl->rows + f->taken_from, dl->nrows - f->taken_from, (uint64) ref.global_granule_idx << 16 | r))
		{
			sift_scope_fold_row(f->give, &rows, r, map, dl->spec->bin_cut, false);
			note_row(&dl->moved, &dl->nmoved, &dl->nmoved_cap, (uint64) ref.global_granule_idx << 16 | r);
		}
		if (f->note_rows)
			note_row(&dl->rows, &dl->nrows, &dl->nrows_cap, (uint64) ref.global_granule_idx << 16 | r);
	}
	MemoryContextDelete(gran_cx);
}

/* The slice of ref with the rows it keeps; false when it keeps none */
static bool
swap_slice(Delta *dl, SiftScopeGranRef ref, SiftScopeCubeAcc *cube)
{
	StringInfoData sb;
	const bool	keeps = cube->row_count > 0;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, swap_slice_visits, count));
	if (keeps)
	{
		initStringInfo(&sb);
		sift_scube_write(&sb, cube);
		if (dl->nslices == dl->nslices_cap)
			dl->slices = sift_scope_grow_array(dl->slices, &dl->nslices_cap, sizeof(*dl->slices), "scope swapped slices");
		dl->slices[dl->nslices++] = (SiftSliceSwap) {
			.slice_id = ref.slice_id,
			.entry = {ref.global_granule_idx, (uint32) cube->row_count, 0, (uint32) sb.len,
					  cube->has_time ? cube->time_min : 0, cube->has_time ? cube->time_max : 0},
			.bytes = sb.data
		};
	}
	sift_scube_free(cube);
	return keeps;
}

static bool
loss_is_exact(const SiftScopeSubLoss *l)
{
	return (l->groups | l->float_groups | l->dsets) == 0;
}

static void
delta_free(Delta *dl, bool keep)
{
	sift_phase_visit(sift_resource_id(scope_refresh_absorb, delta_free_visits, count));
	for (uint32 i = 0; i < dl->nparts; i++)
	{
		sift_scope_sub_state_free(&dl->parts[i].taken);
		sift_scope_sub_state_free(&dl->parts[i].live);
	}
	if (dl->parts != NULL)
		pfree(dl->parts);
	if (dl->moved != NULL)
		pfree(dl->moved);
	if (keep)
		return;
	for (uint32 i = 0; i < dl->nslices; i++)
		pfree(dl->slices[i].bytes);
	if (dl->slices != NULL)
		pfree(dl->slices);
	if (dl->rows != NULL)
		pfree(dl->rows);
}

/* The taken rows from dl->rows[from] on that moved stay in the key: they leave no row out of it */
static void
keep_moved(Delta *dl, uint32 from)
{
	uint32		w = from;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, keep_moved_visits, count));
	for (uint32 i = from; i < dl->nrows; i++)
		if (!sift_u64_has(dl->moved, dl->nmoved, dl->rows[i]))
			dl->rows[w++] = dl->rows[i];
	dl->nrows = w;
	dl->nmoved = 0;
}

/* Node nd plus the rows its refs move and less their taken rows (adding first keeps a bound a moved row widens) into patched, the slices of
 * those refs again, the rows that stay into the live states */
static bool
take_node(Delta *dl, const SiftScopeMeta *old, const SiftScopeL1Node *nd, const SiftScopeGranSource *src,
		  const uint32 *taken, uint32 ntaken, const uint32 *live, uint32 nlive, SiftKeySubState *l2,
		  struct SiftPartSubCtx *psub, SiftKeyNodeRec *patched, uint32 *found, SiftScopeSubLoss loss[4], bool time_lost[4])
{
	SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
	SiftKeySubState grans[SIFT_SCOPE_L1_CAP],
				gives[SIFT_SCOPE_L1_CAP];
	const uint64 pid = psub != NULL ? sift_scope_node_part_id(old, nd) : 0;
	uint32		ng = 0;
	bool		ok = true,
				widened = false;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, take_node_visits, count));
	sift_scope_node_refs(old, nd, refs);
	for (uint32 q = 0; q < nd->nrefs && ok; q++)
	{
		const bool	is_taken = u32_has(taken, ntaken, refs[q].global_granule_idx);
		const bool	sliced = is_taken && SIFT_SCOPE_REF_SLICED(refs[q].slice_id);
		const bool	reads_live = dl->dsets && (is_taken || u32_has(live, nlive, refs[q].global_granule_idx));
		const bool	moves = is_taken && dl->spec->moves;
		const uint32 from = dl->nrows;
		DeltaPart  *part;
		SiftScopeCubeAcc slice;

		if (!is_taken && !reads_live)
			continue;
		part = psub != NULL ? delta_part(dl, pid) : NULL;
		if (is_taken)
		{
			const Fold	f = {{&grans[ng], &dl->parts[0].taken, part != NULL ? &part->taken : NULL}, part != NULL ? 3 : 2, NULL, true, NULL, 0};

			sift_scope_sub_state_init(&grans[ng], l2->shape, l2->has_time, false, false);
			sift_scope_sub_state_init(&gives[ng], l2->shape, l2->has_time, false, false);
			fold_granule(dl, dl->spec->taken_src, refs[q], &f);
			ng++;
			(*found)++;
		}
		if (sliced)
			sift_scube_init(&slice, dl->spec->shape);
		if (reads_live || sliced || moves)
		{
			const Fold	f = {{&dl->parts[0].live, part != NULL ? &part->live : NULL}, !reads_live ? 0 : part != NULL ? 2 : 1,
				sliced ? &slice : NULL, false, moves ? &gives[ng - 1] : NULL, from};

			fold_granule(dl, src, refs[q], &f);
			if (moves)
				keep_moved(dl, from);
		}
		if (sliced)
			ok = swap_slice(dl, refs[q], &slice);
	}
	if (ok && ng > 0)
		ok = sift_scope_patch_node(old, nd, 0, grans, ng, gives, NULL, l2->l1_sh, l2->has_time, false, patched, &widened) && !widened;
	if (ok && psub != NULL && ng > 0)
		ok = sift_psub_add_many(psub, pid, gives, ng) && sift_psub_sub_many(psub, pid, grans, ng);
	for (uint32 g = 0; g < ng; g++)
	{
		if (ok)
			sift_scope_add_gran_into(l2, &gives[g]);
		ok = ok && sift_scope_sub_gran_into(l2, &grans[g], &loss[0], &time_lost[0], &loss[1], &time_lost[1],
											&loss[2], &time_lost[2], &loss[3], &time_lost[3], true);
		sift_scope_sub_state_free(&grans[g]);
		sift_scope_sub_state_free(&gives[g]);
	}
	return ok;
}

/* The repaired root of the key is what the plan keeps of it */
void
sift_scope_keep_l2(SiftKeyPlan *p, SiftKeySubState *l2)
{
	sift_phase_visit(sift_resource_id(scope_refresh_absorb, scope_keep_l2_visits, count));
	p->kept_cube = palloc(sizeof(*p->kept_cube));
	*p->kept_cube = l2->all;
	p->kept_excl = l2->excl;
	if (l2->has_time)
	{
		p->kept_months = palloc(sizeof(*p->kept_months));
		*p->kept_months = l2->months;
		p->kept_days = palloc(sizeof(*p->kept_days));
		*p->kept_days = l2->days;
		return;
	}
	sift_smonth_free(&l2->months);
	sift_sday_free(&l2->days);
}

bool
sift_scope_take_rows(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, const SiftScopePairMap *pm,
					 const SiftScopeDirty *d, const SiftScopeGranSource *src, const uint32 *taken, uint32 ntaken,
					 const uint32 *live, uint32 nlive, SiftKeyPlan *p, SiftRefreshJob *job)
{
	SiftKeySubState l2;
	SiftScopeSubLoss loss[4] = {{0}};
	bool		time_lost[4] = {false};
	SiftKeyNodeRec *patched;
	struct SiftPartSubCtx *psub;
	Delta		dl = {.spec = spec, .pm = pm, .key = p->key, .sub_granules = &job->sub_granules};
	const SiftDsetGone gone = {delta_gone, &dl};
	uint32		found = 0;
	bool		ok = true;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, scope_take_rows_visits, count));
	if (!d->rows_only || spec->taken_src == NULL || p->old == NULL || (old->hdr.flags & (SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_ENTITY_MONTH)) != 0 ||
		!sift_scope_load_l2_state(old, p->old, p->old_ord, &l2))
		return false;
	psub = sift_psub_begin(old, p, p->old_ord, &l2);
	dl.shape = l2.shape;
	dl.has_time = l2.has_time;
	dl.dsets = l2.shape.ndsets > 0;
	(void) delta_part(&dl, 0);
	patched = palloc0(sizeof(SiftKeyNodeRec) * p->old->l1_count);
	for (uint32 i = 0; i < p->old->l1_count && ok; i++)
		ok = take_node(&dl, old, sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0}), src, taken, ntaken,
					   live, nlive, &l2, psub, &patched[i], &found, loss, time_lost);
	ok = ok && found == ntaken;
	if (ok)
		sift_scope_sub_dsets_exact(&l2, &gone, 0, &loss[0], &loss[1], &loss[3]);
	ok = ok && loss_is_exact(&loss[0]) && loss_is_exact(&loss[1]) &&
		sift_scope_repair_l2_from_l1(old, p, patched, &l2, &loss[0], time_lost[0], &loss[1], time_lost[1],
									 &loss[2], time_lost[2], &loss[3], time_lost[3]) &&
		sift_psub_finish(psub, &gone, &l2, p);
	sift_psub_free(psub);
	delta_free(&dl, ok);
	if (!ok)
	{
		sift_scope_sub_state_free(&l2);
		for (uint32 i = 0; i < p->old->l1_count; i++)
			if (patched[i].block != NULL)
				pfree((void *) patched[i].block);
		pfree(patched);
		return false;
	}
	sift_scope_keep_l2(p, &l2);
	p->patched_nodes = patched;
	sift_sort_u64(dl.rows, dl.nrows);
	p->taken = dl.rows;
	p->ntaken = dl.nrows;
	p->slices = dl.slices;
	p->nslices = dl.nslices;
	p->mask = palloc(sizeof(uint32));
#ifdef SIFT_TESTING
	job->exact_posting_hit_granules += ntaken;
#endif
	return true;
}

static bool
put_slice_swap(Delta *dl, uint32 slice_id, uint32 gidx, SiftScopeCubeAcc *cube)
{
	StringInfoData sb;

	initStringInfo(&sb);
	sift_scube_write(&sb, cube);
	if (dl->nslices == dl->nslices_cap)
		dl->slices = sift_scope_grow_array(dl->slices, &dl->nslices_cap, sizeof(*dl->slices), "scope membership slices");
	dl->slices[dl->nslices++] = (SiftSliceSwap) {
		.slice_id = slice_id,
		.entry = {gidx, (uint32) cube->row_count, 0, (uint32) sb.len,
				  cube->has_time ? cube->time_min : 0, cube->has_time ? cube->time_max : 0},
		.bytes = sb.data
	};
	return true;
}

static bool
patch_mem_node(Delta *dl, const SiftScopeMeta *old, const SiftScopeL1Node *nd, const SiftScopeDirty *d,
			   const SiftScopeGranSource *src, const uint32 *hits, uint32 nhits,
			   SiftKeySubState *l2, struct SiftPartSubCtx *psub, SiftKeyNodeRec *patched,
			   uint32 *found, SiftScopeSubLoss loss[4], bool time_lost[4], uint32 *next_new_sid)
{
	SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
	SiftKeySubState grans[SIFT_SCOPE_L1_CAP];
	uint32		ng = 0;
	bool		widened = false,
				ok = true;
	const uint64 pid = psub != NULL ? sift_scope_node_part_id(old, nd) : 0;

	/* Nodes with exact member lists (<= 32 members) stay on the standard path so the list stays exact. */
	if (!(nd->flags & SIFT_L1_HAS_BLOOM) && nd->bloom_len > 0)
		return false;
	sift_scope_node_refs(old, nd, refs);
	for (uint32 q = 0; q < nd->nrefs && ok; q++)
	{
		const uint32 gidx = refs[q].global_granule_idx;
		const bool	was_pure = refs[q].slice_id == SIFT_SCOPE_PURE_GRANULE;
		const bool	was_sliced = SIFT_SCOPE_REF_SLICED(refs[q].slice_id);
		MemoryContext caller_cx;
		MemoryContext gran_cx;
		SiftScopeRows rows = {0};
		const SiftScopeDictMap *map = NULL;
		SiftScopeCubeAcc slice;
		uint32		live_rows = 0,
					rem_rows = 0;

		if (!u32_has(hits, nhits, gidx))
			continue;
		sift_scope_sub_state_init(&grans[ng], l2->shape, l2->has_time, false, false);
		sift_scube_init(&slice, dl->spec->shape);
		caller_cx = CurrentMemoryContext;
		gran_cx = sift_mem_allocset_exact_create(caller_cx, "scope mem patch granule");
		MemoryContextSwitchTo(gran_cx);
		src->rows(src->arg, gidx, &rows, &map);
		MemoryContextSwitchTo(caller_cx);
		(*dl->sub_granules)++;
		for (uint32 r = 0; r < rows.n; r++)
		{
			int64		mem;
			bool		now_owned;

			if ((rows.excluded != NULL && rows.excluded[r]) || (rows.member_null != NULL && rows.member_null[r]))
				continue;
			mem = rows.member[r];
			now_owned = sift_spm_owns_key(dl->pm, mem, dl->key);
			if (now_owned)
			{
				sift_scube_add_row(&slice, &rows, r, map, dl->spec->bin_cut);
				live_rows++;
			}
			else if (was_pure || sift_i64_has(d->members, d->nmembers, mem))
			{
				sift_scope_fold_row(&grans[ng], &rows, r, map, dl->spec->bin_cut, false);
				note_row(&dl->rows, &dl->nrows, &dl->nrows_cap, (uint64) gidx << 16 | r);
				rem_rows++;
			}
		}
		MemoryContextDelete(gran_cx);
		if (live_rows == 0)
			ok = false;
		else if (rem_rows > 0 && live_rows < rows.n)
		{
			const uint32 min_slice = sift_scope_min_slice_rows(rows.n);

			if (live_rows >= min_slice)
			{
				uint32		sid = was_sliced ? refs[q].slice_id : (*next_new_sid)++;

				put_slice_swap(dl, sid, gidx, &slice);
				refs[q].slice_id = sid;
			}
			else if (!was_sliced)
				refs[q].slice_id = SIFT_SCOPE_INLINE_SCAN;
			else
				ok = false;
		}
		sift_scube_free(&slice);
		if (rem_rows > 0)
			ng++;
		else
			sift_scope_sub_state_free(&grans[ng]);
		(*found)++;
	}
	if (ok && ng > 0)
		ok = sift_scope_patch_node(old, nd, 0, grans, ng, NULL, refs, l2->l1_sh, l2->has_time, false, patched, &widened) && !widened;
	if (ok && psub != NULL && ng > 0)
		ok = sift_psub_sub_many(psub, pid, grans, ng);
	for (uint32 g = 0; g < ng; g++)
	{
		ok = ok && sift_scope_sub_gran_into(l2, &grans[g], &loss[0], &time_lost[0], &loss[1], &time_lost[1],
											&loss[2], &time_lost[2], &loss[3], &time_lost[3], true);
		sift_scope_sub_state_free(&grans[g]);
	}
	return ok;
}

bool
sift_scope_patch_membership(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, const SiftScopePairMap *pm,
							const SiftScopeDirty *d, const SiftScopeGranSource *src,
							const uint32 *hits, uint32 nhits, SiftKeyPlan *p, SiftRefreshJob *job)
{
	SiftKeySubState l2;
	SiftScopeSubLoss loss[4] = {{0}};
	bool		time_lost[4] = {false};
	SiftKeyNodeRec *patched;
	struct SiftPartSubCtx *psub;
	Delta		dl = {.spec = spec, .pm = pm, .key = p->key, .sub_granules = &job->sub_granules};
	const SiftDsetGone gone = sift_dset_gone_dirty(d);
	uint32		found = 0;
	uint32		next_new_sid = old->hdr.nl0_slices + job->new_l0_slices;
	bool		ok = true;

	if (d == NULL || d->rows_only || d->nmembers == 0 || nhits == 0 || p->old == NULL ||
		src == NULL || src->rows == NULL ||
		(old->hdr.flags & (SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_MULTISET)) != 0)
		return false;
	/* Only handle pure membership removals here; additions or mixed edits use the standard path. */
	for (uint32 m = 0; m < d->nmembers; m++)
		if (sift_spm_owns_key(pm, d->members[m], p->key))
			return false;
	if (!sift_scope_load_l2_state(old, p->old, p->old_ord, &l2))
		return false;
	psub = sift_psub_begin(old, p, p->old_ord, &l2);
	dl.shape = l2.shape;
	dl.has_time = l2.has_time;
	patched = palloc0(sizeof(SiftKeyNodeRec) * p->old->l1_count);
	for (uint32 i = 0; i < p->old->l1_count && ok; i++)
		ok = patch_mem_node(&dl, old, sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0}),
							d, src, hits, nhits, &l2, psub, &patched[i], &found, loss, time_lost, &next_new_sid);
	ok = ok && found == nhits;
	if (ok)
		sift_scope_sub_dsets_exact(&l2, &gone, 0, &loss[0], &loss[1], &loss[3]);
	ok = ok && loss_is_exact(&loss[0]) && loss_is_exact(&loss[1]) &&
		sift_scope_repair_l2_from_l1(old, p, patched, &l2, &loss[0], time_lost[0], &loss[1], time_lost[1],
									 &loss[2], time_lost[2], &loss[3], time_lost[3]) &&
		sift_psub_finish(psub, &gone, &l2, p);
	sift_psub_free(psub);
	delta_free(&dl, ok);
	if (!ok)
	{
		sift_scope_sub_state_free(&l2);
		for (uint32 i = 0; i < p->old->l1_count; i++)
			if (patched[i].block != NULL)
				pfree((void *) patched[i].block);
		pfree(patched);
		return false;
	}
	job->new_l0_slices = next_new_sid - old->hdr.nl0_slices;
	sift_scope_keep_l2(p, &l2);
	p->patched_nodes = patched;
	sift_sort_u64(dl.rows, dl.nrows);
	p->taken = dl.rows;
	p->ntaken = dl.nrows;
	p->slices = dl.slices;
	p->nslices = dl.nslices;
	p->mask = palloc(sizeof(uint32));
#ifdef SIFT_TESTING
	job->exact_posting_hit_granules += nhits;
#endif
	return true;
}

void
sift_scope_free_taken(SiftKeyPlan *p)
{
	sift_phase_visit(sift_resource_id(scope_refresh_absorb, scope_free_taken_visits, count));
	for (uint32 i = 0; i < p->nslices; i++)
		pfree(p->slices[i].bytes);
	if (p->slices != NULL)
		pfree(p->slices);
	if (p->taken != NULL)
		pfree(p->taken);
}

const SiftSliceSwap **
sift_scope_slice_swaps(const SiftKeyPlan *plans, uint32 nplans, uint32 nl0)
{
	const SiftSliceSwap **swap = palloc0(sizeof(*swap) * Max(nl0, 1));

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, scope_slice_swaps_visits, count));
	for (uint32 p = 0; p < nplans; p++)
		for (uint32 i = 0; i < plans[p].nslices; i++)
			if (plans[p].slices[i].slice_id < nl0)
				swap[plans[p].slices[i].slice_id] = &plans[p].slices[i];
	return swap;
}
