#include "core/host.h"

#include "miscadmin.h"
#include "core/compat.h"

#include "core/damage.h"
#include "core/f2/fsm/int.h"
#include "core/sift.h"

typedef struct ReleaseOwner
{
	union
	{
		SiftExtent *extents;
		const BlockNumber *blocks;
	};
	bool		single_blocks;
	int		   *count;
} ReleaseOwner;

static SiftExtent
owned_extent(ReleaseOwner owner, int i)
{
	return owner.single_blocks ? (SiftExtent) {owner.blocks[i], 1} : owner.extents[i];
}

static void
check_owner(FsmCtx *c, ReleaseOwner owner)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		buf = sift_fsm_share_root(c->rel);

	PG_TRY();
	{
		SiftExtent *ext;

		if (owner.single_blocks)
		{
			ext = palloc_array(SiftExtent, *owner.count);
			for (int i = 0; i < *owner.count; i++)
				ext[i] = owned_extent(owner, i);
		}
		else
			ext = owner.extents;
		sift_fsm_release_guard(c->rel, BufferGetPage(buf), ext, *owner.count);
		if (owner.single_blocks)
			pfree(ext);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(buf);
}

static bool
release_batch(FsmCtx *c, SiftXlog *x, ReleaseOwner owner)
{
	Relation	rel = c->rel;
	int			i = *owner.count - 1;
	uint32		off = 0;
	Page		root;

	*x = sift_xlog_start(rel);
	root = sift_xlog_register(x, sift_fsm_lock_root(rel), 0);
	for (; i >= 0 && x->n < MAX_GENERIC_XLOG_PAGES; i--, off = 0)
	{
		SiftExtent	ext = owned_extent(owner, i);

		if (sift_fsm_slab_contains_in(rel, root, x, ext.start))
		{
			for (; off < ext.nblocks && sift_fsm_slab_can_put(rel, root, x, ext.start + off); off++)
				sift_fsm_slab_put(rel, x, root, ext.start + off);
		}
		else
		{
			while (off < ext.nblocks && x->n < MAX_GENERIC_XLOG_PAGES)
			{
				int			cls = sift_fsm_class_floor(ext.nblocks - off);
				SiftFsmExtent part = {.start = ext.start + off,.nblocks = SIFT_FSM_CLASS_BLOCKS(cls)};

				if (sift_fsm_push_class_in(c, x, root, cls, &part, 1) == 0)
					break;
				off += part.nblocks;
			}
		}
		if (off < ext.nblocks)
			break;
	}
	if (i + 1 == *owner.count && off == 0)
	{
		sift_fsm_xlog_abort_own(c, x);
		return false;
	}
	sift_fsm_root_seal(root);
	sift_xlog_finish(x);
	if (off > 0)
	{
		Assert(!owner.single_blocks);
		owner.extents[i].start += off;
		owner.extents[i].nblocks -= off;
	}
	*owner.count = i + 1;
	sift_xlog_release(x);
	return true;
}

static pg_noinline void
release_owned(FsmCtx *c, SiftXlog *x, ReleaseOwner owner, uint32 holdoff)
{
	PG_TRY();
	{
		check_owner(c, owner);
		while (*owner.count > 0)
		{
			CHECK_FOR_INTERRUPTS();
			if (!release_batch(c, x, owner))
			{
				sift_fsm_grow_meta(c);
				if (!release_batch(c, x, owner))
					SIFT_CORRUPT(c->rel, "The allocator could not return an unpublished run after growing its reserve.");
			}
			if (*owner.count > 0)
				SIFT_POINT("sift-fsm-release-unpublished-batch");
		}
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, c->buf0);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

static void
release_unpublished(Relation rel, ReleaseOwner owner)
{
	if (*owner.count > 0)
	{
		uint32		holdoff = InterruptHoldoffCount;
		FsmCtx		c = sift_fsm_ctx_open(rel);
		SiftXlog	x = {0};

		release_owned(&c, &x, owner, holdoff);
		sift_fsm_ctx_close(&c);
	}
}

void
sift_fsm_release_unpublished(Relation rel, SiftExtent *ext, int *n)
{
	release_unpublished(rel, (ReleaseOwner) {.extents = ext,.count = n});
}

void
sift_fsm_release_unpublished_blocks(Relation rel, const BlockNumber *blocks, int *n)
{
	release_unpublished(rel, (ReleaseOwner) {.blocks = blocks,.single_blocks = true,.count = n});
}


static void
release_unpublished_quiet(Relation rel, ReleaseOwner owner)
{
	if (rel == NULL || *owner.count <= 0)
		return;
	HOLD_INTERRUPTS();
	SIFT_PG_TRY_QUIET();
	{
		release_unpublished(rel, owner);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		sift_fsm_note_orphans(&rel->rd_locator);
	}
	SIFT_PG_END_TRY_QUIET();
	RESUME_INTERRUPTS();
}

void
sift_fsm_release_unpublished_quiet(Relation rel, SiftExtent *ext, int *n)
{
	release_unpublished_quiet(rel, (ReleaseOwner) {.extents = ext,.count = n});
}

void
sift_fsm_release_unpublished_blocks_quiet(Relation rel, const BlockNumber *blocks, int *n)
{
	release_unpublished_quiet(rel, (ReleaseOwner) {.blocks = blocks,.single_blocks = true,.count = n});
}
