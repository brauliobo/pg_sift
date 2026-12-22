#include "postgres.h"

#include "col/f2/derived/derived.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/tail_int.h"
#include "core/u64set.h"

typedef struct ScopeChildMove
{
	uint64		part_gen;
	BlockNumber old_hdr;
	BlockNumber new_hdr;
	const SiftPart *part;
	SiftPartMove mv;
} ScopeChildMove;

typedef struct ScopeRootWrite
{
	Relation	index;
	SiftSecInput *sections;
	int			nsections;
	uint64		gen;
	uint32		nrows;
	SiftPartDesc *new_desc;
} ScopeRootWrite;

static void
scope_root_write_cb(void *arg)
{
	ScopeRootWrite *w = (ScopeRootWrite *) arg;

	(void) sift_f2s_write_sections(w->index, 0, w->sections, w->nsections, w->gen, w->nrows, w->new_desc);
}

static int
scope_child_cmp(const void *a, const void *b)
{
	const uint64 x = ((const ScopeChildMove *) a)->part_gen;
	const uint64 y = ((const ScopeChildMove *) b)->part_gen;

	return x < y ? -1 : x > y ? 1 : 0;
}

static BlockNumber
scope_child_new_hdr(const ScopeChildMove *children, int nchildren, uint64 part_gen)
{
	ScopeChildMove key = {.part_gen = part_gen};
	const ScopeChildMove *hit;

	if (nchildren == 0)
		return InvalidBlockNumber;
	hit = bsearch(&key, children, nchildren, sizeof(*children), scope_child_cmp);
	return hit != NULL ? hit->new_hdr : InvalidBlockNumber;
}

static void
scope_child_push(ScopeChildMove **children, int *nchildren, int *ccap, const SiftPart *part)
{
	if (*nchildren == *ccap)
	{
		*ccap = *ccap == 0 ? 16 : *ccap * 2;
		*children = *children == NULL ?
			palloc_array(ScopeChildMove, *ccap) :
			repalloc_array(*children, ScopeChildMove, *ccap);
	}
	(*children)[(*nchildren)++] = (ScopeChildMove) {
		.part_gen = part->hdr.part_gen,
		.old_hdr = part->header_blk,
		.new_hdr = part->header_blk,
		.part = part
	};
}

static bool
scope_relocate_cow_tail(Relation index, const SiftDerivedLedger *previous, SiftUncommittedGuard *guard, uint64 skip_gen_from)
{
	const BlockNumber hw = sift_col_meta_read(index).high_water;
	const uint32 dir_meta = (uint32) Max(previous->nblocks, 1);
	BlockNumber cut;
	SiftDerivedLedger next = *previous;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope tail relocate");
	MemoryContext old_cx = MemoryContextSwitchTo(cx);
	bool volatile moved = false;

	if (!sift_derived_tail_cut(index, previous, hw, &cut))
	{
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(cx);
		return false;
	}

	next.records = previous->n > 0 ? palloc_array(SiftDerivedRecord, previous->n) : NULL;
	next.input = NULL;
	for (int i = 0; i < next.n; i++)
		(void) sift_derived_get(previous, i, &next.records[i]);

	ScopeChildMove *children = NULL;
	int			nchildren = 0,
				ccap = 0;
	SiftU64Set	seen_child;

	sift_u64set_init(&seen_child, 32);
	for (int i = 0; i < next.n; i++)
	{
		const SiftDerivedRecord *r = &next.records[i];
		const SiftPart *root;
		const SiftSecDirEntry *cow_sec;

		if (r->link.derived_gen == 0)
			continue;
		root = sift_part_open_desc(index, &r->part, 0);
		cow_sec = sift_part_section(root, SEC_SCOPE_COW_DIR);
		if (cow_sec == NULL)
		{
			if (!sift_u64set_add(&seen_child, root->hdr.part_gen))
				continue;
			if (root->is_packed || root->remote != NULL ||
				(skip_gen_from != 0 && root->hdr.part_gen >= skip_gen_from))
			{
				BlockNumber chi = sift_derived_part_hi_block(root);

				if (chi > cut)
				{
					if (chi >= hw)
					{
						MemoryContextSwitchTo(old_cx);
						MemoryContextDelete(cx);
						return false;
					}
					cut = chi;
				}
				continue;
			}
			if (!sift_derived_part_touches_tail(root, cut, NULL))
				continue;
			scope_child_push(&children, &nchildren, &ccap, root);
			continue;
		}
		if (root->is_packed || root->remote != NULL)
		{
			BlockNumber rhi = sift_derived_part_hi_block(root);

			if (rhi > cut)
			{
				if (rhi >= hw)
				{
					MemoryContextSwitchTo(old_cx);
					MemoryContextDelete(cx);
					return false;
				}
				cut = rhi;
			}
			continue;
		}
		{
			const ScopeCowDir *dir = sift_scope_cow_open(index, root, sift_part_section(root, SEC_SCOPE_HDR));

			for (uint32 s = 0; s < dir->n; s++)
			{
				const ScopeCowSpan *sp = &dir->spans[s];
				const SiftPart *cp;

				if (!BlockNumberIsValid(sp->header_blk) || !sift_u64set_add(&seen_child, sp->part_gen))
					continue;
				cp = sift_part_open(index, sp->header_blk, sp->part_gen, 0);
				if (cp->is_packed || cp->remote != NULL ||
					(skip_gen_from != 0 && cp->hdr.part_gen >= skip_gen_from))
				{
					BlockNumber chi = sift_derived_part_hi_block(cp);

					if (chi > cut)
					{
						if (chi >= hw)
						{
							MemoryContextSwitchTo(old_cx);
							MemoryContextDelete(cx);
							return false;
						}
						cut = chi;
					}
					continue;
				}
				if (!sift_derived_part_touches_tail(cp, cut, NULL))
					continue;
				scope_child_push(&children, &nchildren, &ccap, cp);
			}
		}
	}

	if (cut >= hw || hw - cut < SIFT_TAIL_SHRINK_MIN_BLOCKS)
	{
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(cx);
		return false;
	}

	bool		any_move = false;

	if (skip_gen_from == 0)
	{
		for (int i = 0; i < previous->nblocks; i++)
			if (previous->blocks[i] >= cut)
				any_move = true;
	}

	Relation	prev_meta = sift_fsm_meta_move_set(index);

	PG_TRY();
	{
		uint64		want_data = 0;
		uint32		want_meta = dir_meta + 1;
		int			kept = 0;
		int			nchild_moves;
		SiftExtent *to = NULL;
		int			nto = 0;

		for (int i = 0; i < nchildren; i++)
		{
			uint64		pwant = 0;

			if (sift_derived_part_touches_tail(children[i].part, cut, &pwant))
			{
				children[kept++] = children[i];
				want_data += pwant;
				want_meta += 1 + (uint32) children[i].part->nextlist_pages;
			}
		}
		nchildren = kept;
		nchild_moves = kept;
		if (nchild_moves > 1)
			qsort(children, nchild_moves, sizeof(*children), scope_child_cmp);
		for (int i = 0; i < next.n; i++)
		{
			const SiftDerivedRecord *r = &next.records[i];
			const SiftPart *root;
			const ScopeCowDir *dir;
			uint64		rpwant = 0;
			bool		child_moved = false;

			if (r->link.derived_gen == 0)
				continue;
			root = sift_part_open_desc(index, &r->part, 0);
			if (sift_part_section(root, SEC_SCOPE_COW_DIR) == NULL ||
				!sift_derived_part_touches_tail(root, cut, &rpwant))
				continue;
			any_move = true;
			dir = sift_scope_cow_open(index, root, sift_part_section(root, SEC_SCOPE_HDR));
			for (uint32 s = 0; s < dir->n; s++)
				if (BlockNumberIsValid(scope_child_new_hdr(children, nchild_moves, dir->spans[s].part_gen)))
				{
					child_moved = true;
					break;
				}
			if (!child_moved && sift_u64set_add(&seen_child, root->hdr.part_gen))
			{
				scope_child_push(&children, &nchildren, &ccap, root);
				want_data += rpwant;
				want_meta += 1 + (uint32) root->nextlist_pages;
			}
		}
		if ((any_move || nchildren > 0) && want_meta <= SIFT_FSM_META_SLAB)
		{
			if (want_data > 0)
			{
				const int	max = (int) Min(want_data, (uint64) SIFT_TAIL_MAX_PIECES);

				to = palloc_array(SiftExtent, max);
				nto = sift_fsm_alloc_below(index, want_data, cut, false, to, max);
				if (nto > 0)
					sift_uncommitted_guard_track_extents(guard, to, nto);
			}
			if ((want_data == 0 || nto > 0) && sift_fsm_move_meta_below(index, cut, want_meta))
			{
				int			to_at = 0;
				uint32		to_used = 0;

				for (int i = 0; i < nchildren; i++)
				{
					const SiftPart *cp = children[i].part;
					const uint64 pwant = sift_tail_blocks_from(cp->extents, cp->hdr.total_extents, cut);
					int			pnto = 0;
					SiftExtent *pto = sift_derived_tail_take_extents(to, nto, &to_at, &to_used, pwant, &pnto);

					children[i].mv = sift_part_move_tail_guarded(index, cp, cut, pto, pnto, guard);
					children[i].new_hdr = children[i].mv.header_blk;
				}
				if (nchildren > 1)
					qsort(children, nchildren, sizeof(*children), scope_child_cmp);

				for (int i = 0; i < next.n; i++)
				{
					SiftDerivedRecord *r = &next.records[i];
					const SiftPart *root;
					const SiftSecDirEntry *hdr_sec;
					const SiftSecDirEntry *cow_sec;
					BlockNumber moved_hdr;

					if (r->link.derived_gen == 0)
						continue;
					moved_hdr = scope_child_new_hdr(children, nchildren, r->part.part_gen);
					if (BlockNumberIsValid(moved_hdr))
						r->part.header_blk = moved_hdr;
					root = sift_part_open_desc(index, &r->part, 0);
					cow_sec = sift_part_section(root, SEC_SCOPE_COW_DIR);
					if (cow_sec == NULL)
						continue;
					hdr_sec = sift_part_section(root, SEC_SCOPE_HDR);
					{
						const ScopeCowDir *old_dir = sift_scope_cow_open(index, root, hdr_sec);
						const uint64 dir_size = sift_scope_cow_size(old_dir->n);
						ScopeCowDir *new_dir = palloc(dir_size);
						bool		changed = false;

						memcpy(new_dir, old_dir, dir_size);
						for (uint32 s = 0; s < new_dir->n; s++)
						{
							BlockNumber nh = scope_child_new_hdr(children, nchildren, new_dir->spans[s].part_gen);

							if (BlockNumberIsValid(nh) && new_dir->spans[s].header_blk != nh)
							{
								new_dir->spans[s].header_blk = nh;
								changed = true;
							}
						}
						if (changed || sift_derived_part_touches_tail(root, cut, NULL))
						{
							SiftSecInput sections[2] = {
								{.tag = SEC_SCOPE_HDR, .flags = SIFT_SEC_FLAG_REQUIRED},
								{.tag = SEC_SCOPE_COW_DIR, .flags = SIFT_SEC_FLAG_REQUIRED}
							};
							uint64		hdr_len = 0;
							SiftPartDesc new_desc = {0};

							sections[0].data = sift_part_read_section(index, root, SEC_SCOPE_HDR, &hdr_len);
							sections[0].len = hdr_len;
							sections[1].data = sift_scope_cow_encode(new_dir, &sections[1].len);
							sift_derived_ledger_account_part(&next, r, false);
							sift_fsm_meta_move_set(prev_meta);
							{
								const uint64 new_gen = sift_manifest_new_gen(index, 1);
								uint64		rwant = 0;
								ScopeRootWrite rw = {
									.index = index,
									.sections = sections,
									.nsections = lengthof(sections),
									.gen = new_gen,
									.nrows = (uint32) root->hdr.nrows,
									.new_desc = &new_desc
								};

								if (sift_derived_part_touches_tail(root, cut, NULL))
									rwant = Max(sift_tail_blocks_from(root->extents, root->hdr.total_extents, 0),
												(sections[0].len + sections[1].len + BLCKSZ - 1) / BLCKSZ);
								(void) sift_tail_write_below_cut(index, rwant, cut, guard, scope_root_write_cb, &rw);
								sift_uncommitted_guard_track_part(guard, &new_desc, 0);
								r->link.derived_gen = new_gen;
							}
							sift_fsm_meta_move_set(index);
							r->part = new_desc;
							sift_derived_ledger_account_part(&next, r, true);
						}
					}
				}
				sift_derived_ledger_write_below(index, &next, previous, guard, cut);
				{
					FullTransactionId horizon = ReadNextFullTransactionId();

					for (int i = 0; i < nchildren; i++)
						sift_fsm_release(index, children[i].mv.freed, children[i].mv.nfreed, horizon);
				}
				moved = true;
			}
			else if (nto > 0)
				sift_uncommitted_guard_abort_quiet(guard);
		}
	}
	PG_CATCH();
	{
		sift_fsm_meta_move_set(prev_meta);
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(cx);
		PG_RE_THROW();
	}
	PG_END_TRY();
	sift_fsm_meta_move_set(prev_meta);
	MemoryContextSwitchTo(old_cx);
	MemoryContextDelete(cx);
	return moved;
}

bool
sift_scope_relocate_tail(Relation index, const SiftDerivedLedger *previous, SiftUncommittedGuard *guard, uint64 skip_gen_from)
{
	for (int i = 0; i < previous->n; i++)
	{
		SiftDerivedRecord r;

		(void) sift_derived_get(previous, i, &r);
		if (r.link.derived_gen == 0)
			continue;
		if (sift_part_section(sift_part_open_desc(index, &r.part, 0), SEC_SCOPE_COW_DIR) != NULL)
			return scope_relocate_cow_tail(index, previous, guard, skip_gen_from);
	}
	return sift_derived_move_idle_tail(index, previous, guard, skip_gen_from);
}
