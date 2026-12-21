#include "postgres.h"

#include "col/f2/derived/derived.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/tail_int.h"
#include "core/spool.h"
#include "core/u64set.h"

typedef struct ScopeChildMove
{
	uint64		part_gen;
	BlockNumber old_hdr;
	BlockNumber new_hdr;
	const SiftPart *part;
	SiftPartMove mv;
} ScopeChildMove;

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

static bool
scope_relocate_cow_tail(Relation index, const SiftDerivedLedger *previous, SiftUncommittedGuard *guard, BlockNumber *cut_out)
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

	bool		any_move = false;

	for (int i = 0; i < previous->nblocks; i++)
		if (previous->blocks[i] >= cut)
			any_move = true;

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
			continue;
		if (sift_derived_part_touches_tail(root, cut, NULL))
			any_move = true;
		{
			const ScopeCowDir *dir = sift_scope_cow_open(index, root, sift_part_section(root, SEC_SCOPE_HDR));

			for (uint32 s = 0; s < dir->n; s++)
			{
				const ScopeCowSpan *sp = &dir->spans[s];
				const SiftPart *cp;

				if (!BlockNumberIsValid(sp->header_blk) || !sift_u64set_add(&seen_child, sp->part_gen))
					continue;
				cp = sift_part_open(index, sp->header_blk, sp->part_gen, 0);
				if (cp->is_packed || cp->remote != NULL)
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
				if (nchildren == ccap)
				{
					ccap = ccap == 0 ? 16 : ccap * 2;
					children = children == NULL ?
						palloc_array(ScopeChildMove, ccap) :
						repalloc_array(children, ScopeChildMove, ccap);
				}
				children[nchildren++] = (ScopeChildMove) {
					.part_gen = sp->part_gen,
					.old_hdr = sp->header_blk,
					.new_hdr = sp->header_blk,
					.part = cp
				};
			}
		}
	}

	if (!any_move && nchildren == 0)
	{
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(cx);
		return false;
	}

	Relation	prev_meta = sift_fsm_meta_move_set(index);

	PG_TRY();
	{
		uint64		want_data = 0;
		uint32		want_meta = dir_meta + (uint32) nchildren;
		SiftExtent *to = NULL;
		int			nto = 0;

		for (int i = 0; i < nchildren; i++)
		{
			uint64		pwant = 0;

			if (sift_derived_part_touches_tail(children[i].part, cut, &pwant))
			{
				want_data += pwant;
				want_meta += 1 + (uint32) children[i].part->nextlist_pages;
			}
		}
		if (want_meta <= SIFT_FSM_META_SLAB &&
			sift_derived_tail_has_gain(hw, cut, want_data, (uint64) nchildren, dir_meta, sift_fsm_reusable_blocks(index)))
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
				bool		ledger_changed = any_move || nchildren > 0;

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

								(void) sift_f2s_write_sections(index, 0, sections, lengthof(sections),
															   new_gen, (uint32) root->hdr.nrows, &new_desc);
								r->link.derived_gen = new_gen;
							}
							sift_fsm_meta_move_set(index);
							r->part = new_desc;
							sift_derived_ledger_account_part(&next, r, true);
							ledger_changed = true;
						}
					}
				}
				if (ledger_changed)
				{
					sift_derived_ledger_write_below(index, &next, previous, guard, cut);
					{
						FullTransactionId horizon = ReadNextFullTransactionId();

						for (int i = 0; i < nchildren; i++)
							sift_fsm_release(index, children[i].mv.freed, children[i].mv.nfreed, horizon);
					}
					moved = true;
					if (cut_out != NULL)
						*cut_out = cut;
				}
			}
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
sift_scope_relocate_tail(Relation index, const SiftDerivedLedger *previous, SiftUncommittedGuard *guard)
{
	bool		any = false;
	bool		first = true;
	SiftDerivedLedger cur = *previous;
	bool		owns_cur = false;

	BlockNumber hw_before = sift_col_meta_read(index).high_water;
	BlockNumber cut_before = hw_before;
	BlockNumber hw_after = 0;
	BlockNumber cut_after = hw_before;

	/* Terminates because each continuing iteration strictly decreases high_water or cut. */
	while (hw_after < hw_before || cut_after < cut_before)
	{
		bool		has_cow = false;
		BlockNumber cur_cut = cut_before;
		bool		moved;

		if (any)
		{
			hw_before = hw_after;
			cut_before = cut_after;
		}
		for (int i = 0; i < cur.n; i++)
		{
			SiftDerivedRecord r;

			(void) sift_derived_get(&cur, i, &r);
			if (r.link.derived_gen == 0)
				continue;
			if (sift_part_section(sift_part_open_desc(index, &r.part, 0), SEC_SCOPE_COW_DIR) != NULL)
			{
				has_cow = true;
				break;
			}
		}
		if (!has_cow)
		{
			if (!any)
				any = sift_derived_move_idle_tail(index, &cur, guard);
			break;
		}
		if (first)
		{
			moved = scope_relocate_cow_tail(index, &cur, guard, &cur_cut);
			first = false;
		}
		else
		{
			SiftUncommittedGuard g2;

			sift_uncommitted_guard_init(&g2, index);
			moved = scope_relocate_cow_tail(index, &cur, &g2, &cur_cut);
			if (!moved)
				sift_uncommitted_guard_disarm(&g2);
		}
		if (!moved)
			break;
		any = true;
		(void) sift_fsm_tail_shrink(index, true);
		hw_after = sift_col_meta_read(index).high_water;
		cut_after = cur_cut;
		if (hw_after >= hw_before && cut_after >= cut_before)
			break;
		{
			SiftColMetaPageData meta = sift_col_meta_read(index);

			if (owns_cur && cur.input != NULL)
				sift_spool_close(cur.input);
			sift_derived_previous(index, &meta, &cur);
			owns_cur = true;
			if (cur.header.derived_state != SIFT_DERIVED_READY)
				break;
		}
	}
	if (owns_cur && cur.input != NULL)
		sift_spool_close(cur.input);
	return any;
}
