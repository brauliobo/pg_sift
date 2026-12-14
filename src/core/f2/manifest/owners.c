#include "core/host.h"
#include "core/bounds.h"
#include "core/limits.h"

#include "miscadmin.h"
#include "executor/instrument.h"
#include "storage/buffile.h"

#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/retire.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/batch.h"
#include "core/f2/manifest/owners.h"
#include "core/page_io.h"

SiftOwnerStats sift_owner_stats;

#define OWNER_MAGIC UINT32_C(0x504F574E)
#define OWNER_LEAVES 32
#define OWNER_FANOUT 256
#define OWNER_RUN 256

typedef struct OwnerRef
{
	BlockNumber blk;
	uint32		reserved;
	uint64		gen;
} OwnerRef;

typedef struct OwnerNode
{
	uint32		magic;
	uint16		layout;
	uint8		level;
	uint8		reserved;
	uint32		crc;
	uint32		prefix;
	union
	{
		OwnerRef child[OWNER_FANOUT];
		uint64		slots[OWNER_LEAVES][SIFT_PACKED_MAX_SLOTS];
	};
} OwnerNode;

StaticAssertDecl(offsetof(OwnerNode, crc) == SIFT_PAGE_CRC_OFF && offsetof(OwnerNode, child) == 16, "owner page header");
StaticAssertDecl(sizeof(OwnerRef) == 16 && sizeof(OwnerNode) == 4112, "owner page layout");

typedef struct OwnerEdit
{
	BlockNumber blk;
	uint16		slot;
	bool		add;
	uint64		gen;
} OwnerEdit;

typedef struct OwnerChanges
{
	OwnerEdit	input[OWNER_RUN];
	BufFile    *runs[2];
	uint64		total;
	uint64		pos;
	OwnerEdit	next;
	int			used;
	uint16		run_size;
	bool		rehome;
} OwnerChanges;

typedef struct OwnerWrite
{
	Relation	rel;
	Change	   *ch;
	BlkVec	   *created;
	OwnerNode	nodes[SIFT_OWNER_HEIGHT + 1];
	PGAlignedBlock image;
} OwnerWrite;

#define OWNER_SCRATCH (sizeof(OwnerWrite) + sizeof(OwnerChanges) + sizeof(SiftRetire) + 2 * BLCKSZ + 256)
StaticAssertDecl(BLCKSZ != 8192 || OWNER_SCRATCH <= 64 * 1024, "owner path, sort input, retirement windows and allocation journal");

void
sift_manifest_require_owners(Relation rel)
{
	if (!(sift_col_meta_read(rel).common.compat_flags & SIFT_COMPAT_PACK_OWNERS))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("sift relation \"%s\" has no packed ownership directory", RelationGetRelationName(rel)),
						errhint("%s", rel->rd_rel->relkind == RELKIND_INDEX ?
								"Rebuild the index with REINDEX before replacing packed parts." :
								"Rewrite the table with VACUUM FULL before replacing packed parts.")));
}

static int
edit_cmp(const void *a, const void *b)
{
	const OwnerEdit *x = a, *y = b;

	return x->blk == y->blk ? (int) x->slot - (int) y->slot : (x->blk < y->blk ? -1 : 1);
}

static void
flush_run(OwnerChanges *s)
{
	sift_phase_visit(sift_resource_id(core_manifest_ownership, flush_run_visits, count));
	int			n = s->used;
	int			k = ((s->total - n) / s->run_size) & 1;

	qsort(s->input, n, sizeof(OwnerEdit), edit_cmp);
	if (s->runs[k] == NULL)
		s->runs[k] = BufFileCreateTemp(false);
	BufFileWrite(s->runs[k], s->input, n * sizeof(OwnerEdit));
	sift_owner_stats.spill_written += n * sizeof(OwnerEdit);
	s->used = 0;
}

static void
append_edit(Change *ch, OwnerEdit edit)
{
	sift_phase_visit(sift_resource_id(core_manifest_ownership, append_edit_visits, count));
	OwnerChanges *s = ch->owners;

	if (s == NULL)
	{
		s = ch->owners = palloc0(sizeof(*s));
		s->run_size = sift_limit(owner_run, OWNER_RUN);
	}
	if (s->used == s->run_size)
		flush_run(s);
	s->input[s->used++] = edit;
	s->total++;
}

void
sift_mf_owner_change(Change *ch, const SiftPartDesc *before, const SiftPartDesc *after)
{
	bool		was = before->flags & SIFT_PART_FLAG_PACKED_SLOT;
	bool		now = after != NULL && (after->flags & SIFT_PART_FLAG_PACKED_SLOT);

	if (was && now && before->part_gen == after->part_gen && before->header_blk == after->header_blk &&
		SIFT_PART_PACK_SLOT(before->flags) == SIFT_PART_PACK_SLOT(after->flags))
		return;
	if (was)
		append_edit(ch, (OwnerEdit) {before->header_blk, SIFT_PART_PACK_SLOT(before->flags), false, before->part_gen});
	if (now)
		append_edit(ch, (OwnerEdit) {after->header_blk, SIFT_PART_PACK_SLOT(after->flags), true, after->part_gen});
}

void
sift_mf_batch_owners(Change *ch)
{
	sift_phase_visit(sift_resource_id(core_manifest_publish, mf_batch_owners_visits, count));
	OwnerEdit	edit = {0};
	uint64		left = sift_manifest_batch_packed_rewind(ch->batch);

	while (sift_manifest_batch_packed_next(ch->batch, &edit.blk, &edit.slot, &edit.gen))
	{
		append_edit(ch, edit);
		left--;
	}
	SIFT_INVARIANT(left == 0, "manifest batch packed slot stream length mismatch");
}

static void
merge_pair(BufFile **in, BufFile *out, uint64 left, uint64 right)
{
	sift_phase_visit(sift_resource_id(core_manifest_ownership, merge_pair_visits, count));
	uint64		n[2] = {left, right};
	OwnerEdit	head[2];

	sift_owner_stats.spill_read += (left + right) * sizeof(OwnerEdit);
	sift_owner_stats.spill_written += (left + right) * sizeof(OwnerEdit);

	for (int i = 0; i < 2; i++)
		if (n[i])
			BufFileReadExact(in[i], &head[i], sizeof(OwnerEdit));
	while (n[0] || n[1])
	{
		int			i = n[0] == 0 || (n[1] && edit_cmp(head, head + 1) > 0);

		BufFileWrite(out, &head[i], sizeof(OwnerEdit));
		if (--n[i])
			BufFileReadExact(in[i], &head[i], sizeof(OwnerEdit));
	}
}

static void
sort_edits(OwnerChanges *s)
{
	sift_phase_visit(sift_resource_id(core_manifest_ownership, sort_edits_visits, count));
	if (s->total <= s->run_size)
	{
		qsort(s->input, s->total, sizeof(OwnerEdit), edit_cmp);
		return;
	}
	flush_run(s);
	for (uint64 width = s->run_size; width < s->total; width *= 2)
	{
		BufFile    *out[2] = {NULL, NULL};
		int			k = 0;

		for (int i = 0; i < 2; i++)
			if (BufFileSeek(s->runs[i], 0, 0, SEEK_SET))
				ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not rewind packed ownership run: %m")));
		for (uint64 start = 0; start < s->total; start += width * 2)
		{
			uint64		left = Min(s->total - start, width);

			CHECK_FOR_INTERRUPTS();
			if (out[k] == NULL)
				out[k] = BufFileCreateTemp(false);
			merge_pair(s->runs, out[k], left, Min(s->total - start - left, width));
			k ^= 1;
		}
		for (int i = 0; i < 2; i++)
		{
			BufFileClose(s->runs[i]);
			s->runs[i] = out[i];
		}
	}
	if (BufFileSeek(s->runs[0], 0, 0, SEEK_SET))
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not rewind packed ownership run: %m")));
}

static void
advance(OwnerChanges *s)
{
	sift_phase_visit(sift_resource_id(core_manifest_ownership, advance_visits, count));
	if (s->pos == s->total)
		s->next.blk = InvalidBlockNumber;
	else if (s->runs[0])
	{
		BufFileReadExact(s->runs[0], &s->next, sizeof(OwnerEdit));
		sift_owner_stats.spill_read += sizeof(OwnerEdit);
	}
	else
		s->next = s->input[s->pos];
	s->pos++;
}

static uint32
prefix_of(BlockNumber blk, int level)
{
	return level == SIFT_OWNER_HEIGHT ? 0 : blk & (UINT32_MAX << (5 + 8 * level));
}

static Size
node_size(int level)
{
	return level == SIFT_OWNER_HEIGHT ? offsetof(OwnerNode, child) + 8 * sizeof(OwnerRef) : sizeof(OwnerNode);
}

static Size
entry_size(int level)
{
	return level ? sizeof(OwnerRef) : SIFT_PACKED_MAX_SLOTS * sizeof(uint64);
}

static void
read_node(Relation rel, OwnerRef ref, int level, uint32 prefix, OwnerNode *node, Page image)
{
	Page		page = sift_mf_read_image(rel, ref.blk, SIFT_PT_PACK_OWNERS, OWNER_MAGIC, ref.gen, 0, image);
	Size		used = SiftPageGetUsed(page);

	if (ref.gen == 0 || ref.reserved || used <= offsetof(OwnerNode, child) || used > node_size(level) ||
		(used - offsetof(OwnerNode, child)) % entry_size(level) != 0)
		SIFT_CORRUPT(rel, "Invalid packed owner reference at block %u.", ref.blk);
	memcpy(node, SiftPageGetData(page), used);
	memset((char *) node + used, 0, node_size(level) - used);
	if (node->layout != SIFT_OWNER_LAYOUT || node->reserved || node->level != level || node->prefix != prefix)
		SIFT_CORRUPT(rel, "Invalid packed owner node at block %u.", ref.blk);
}

static void
apply_page(OwnerWrite *w, uint64 *gens)
{
	sift_phase_visit(sift_resource_id(core_manifest_ownership, apply_page_visits, count));
	OwnerChanges *s = w->ch->owners;
	BlockNumber blk = s->next.blk;
	Page		page = sift_mf_read_image(w->rel, blk, SIFT_PT_PACKED_PART, SIFT_PACKED_MAGIC, 0, 0, w->image.data);
	const SiftPackedPageData *pp = (const SiftPackedPageData *) SiftPageGetData(page);
	bool		adding = s->next.add;
	bool		live = false;

	sift_owner_stats.probes++;
	if (SiftPageGetUsed(page) < sizeof(*pp) || pp->version != SIFT_PACKED_VERSION || pp->nslots == 0 ||
		pp->nslots > SIFT_PACKED_MAX_SLOTS || pp->used_end != SiftPageGetUsed(page) || pp->reserved)
		SIFT_CORRUPT(w->rel, "Invalid packed page at block %u.", blk);
	for (int i = 0; i < SIFT_PACKED_MAX_SLOTS; i++)
	{
		sift_owner_stats.checks++;
		if (i < pp->nslots && (pp->slots[i].part_gen == 0 || pp->slots[i].off < sizeof(*pp) ||
			MAXALIGN(pp->slots[i].off) != pp->slots[i].off || pp->slots[i].off + pp->slots[i].len > pp->used_end))
			SIFT_CORRUPT(w->rel, "Invalid descriptor of packed block %u slot %d.", blk, i);
		if (gens[i] && (adding || i >= pp->nslots || gens[i] != pp->slots[i].part_gen))
			SIFT_CORRUPT(w->rel, "Unexpected owner of packed block %u slot %d.", blk, i);
		if (s->next.blk == blk && s->next.slot == i)
		{
			if (adding != s->next.add || i >= pp->nslots || pp->slots[i].part_gen != s->next.gen ||
				s->next.gen == 0 || (!adding && gens[i] != s->next.gen))
				SIFT_CORRUPT(w->rel, "Wrong generation for packed block %u slot %d.", blk, i);
			gens[i] = adding ? s->next.gen : 0;
			advance(s);
		}
		live |= gens[i] != 0;
	}
	if (s->next.blk == blk)
		SIFT_CORRUPT(w->rel, "Invalid or duplicate slot change for packed block %u.", blk);
	if (!live)
	{
		w->ch->retire->packed++;
		sift_mf_retire(w->rel, w->ch, w->created, (SiftExtent) {blk, 1}, false);
	}
}

static OwnerRef
rewrite_node(OwnerWrite *w, OwnerRef old, int level)
{
	sift_phase_visit(sift_resource_id(core_manifest_ownership, rewrite_node_visits, count));
	OwnerChanges *s = w->ch->owners;
	uint32		prefix = prefix_of(s->next.blk, level);
	OwnerNode  *node = &w->nodes[level];
	Page		img = w->image.data;
	OwnerRef	ref = {0};
	uint64		wal;

	if (old.blk != 0)
	{
		read_node(w->rel, old, level, prefix, node, img);
		sift_owner_stats.reads++;
		sift_mf_retire(w->rel, w->ch, w->created, (SiftExtent) {old.blk, 1}, true);
	}
	else
	{
		memset(node, 0, node_size(level));
		node->magic = OWNER_MAGIC;
		node->layout = SIFT_OWNER_LAYOUT;
		node->level = level;
		node->prefix = prefix;
	}
	do
	{
		if (level > 0)
		{
			int			idx = (s->next.blk >> (5 + 8 * (level - 1))) & 255;

			node->child[idx] = rewrite_node(w, node->child[idx], level - 1);
		}
		else if (s->rehome)
			advance(s);
		else
			apply_page(w, node->slots[s->next.blk % OWNER_LEAVES]);
	} while (s->next.blk != InvalidBlockNumber && prefix_of(s->next.blk, level) == prefix);
	static const uint64 empty[SIFT_PACKED_MAX_SLOTS] = {0};
	Size		step = entry_size(level);
	Size		used = node_size(level);

	while (used > offsetof(OwnerNode, child) && memcmp((char *) node + used - step, empty, step) == 0)
		used -= step;
	if (used == offsetof(OwnerNode, child))
		return ref;
	ref.blk = sift_mf_stage_block(w->rel, w->created, true);
	ref.gen = sift_manifest_new_gen(w->rel, 1);
	sift_page_init_part(img, SIFT_PT_PACK_OWNERS, ref.gen, 0);
	memcpy(SiftPageGetData(img), node, used);
	SiftPageSetUsed(img, used);
	sift_page_seal(img);
	wal = pgWalUsage.wal_bytes;
	sift_mf_write_image(w->rel, ref.blk, img);
	sift_owner_stats.node_wal += pgWalUsage.wal_bytes - wal;
	sift_owner_stats.writes++;
	return ref;
}

static OwnerRef
owner_ref(SiftOwnerRoot root)
{
	return (OwnerRef) {.blk = root.blk == InvalidBlockNumber ? 0 : root.blk,.gen = root.gen};
}

static bool
prepare_owners(Relation rel, Tree *t, Change *ch, BlkVec *created)
{
	sift_phase_visit(sift_resource_id(core_manifest_ownership, prepare_owners_visits, count));
	Buffer		buf;
	const SiftColMetaPageData *meta;
	OwnerWrite *w;
	OwnerRef	ref;

	buf = sift_col_meta_lock(rel, BUFFER_LOCK_SHARE);
	meta = SIFT_COL_META(BufferGetPage(buf));
	if (meta->manifest_version != t->meta.manifest_version || meta->partdir_root_blk != t->meta.partdir_root_blk)
	{
		UnlockReleaseBuffer(buf);
		for (int i = 0; i < 2; i++)
			if (ch->owners->runs[i])
				BufFileClose(ch->owners->runs[i]);
		return false;
	}
	if (!(meta->common.compat_flags & SIFT_COMPAT_PACK_OWNERS))
	{
		UnlockReleaseBuffer(buf);
		sift_manifest_require_owners(rel);
		pg_unreachable();
	}
	ch->old_owners = *SIFT_OWNER_ROOT(meta);
	UnlockReleaseBuffer(buf);
	sort_edits(ch->owners);
	advance(ch->owners);
	sift_owner_stats.peak = Max(sift_owner_stats.peak, OWNER_SCRATCH);
	w = palloc0(sizeof(*w));
	w->rel = rel;
	w->ch = ch;
	w->created = created;
	ref = rewrite_node(w, owner_ref(ch->old_owners), SIFT_OWNER_HEIGHT);
	pfree(w);
	if (ch->owners->runs[0])
		BufFileClose(ch->owners->runs[0]);
	ch->new_owners = ch->old_owners;
	ch->new_owners.blk = ref.blk ? ref.blk : InvalidBlockNumber;
	ch->new_owners.gen = ref.gen;
	return true;
}

bool
sift_mf_prepare_owners(Relation rel, Tree *t, Change *ch, BlkVec *created)
{
	SiftStructRead read;
	bool		matched;

	/* Without the epoch registry the exclusive publish lock alone pins the current root. */
	if (!sift_struct_epoch_attach())
		return prepare_owners(rel, t, ch, created);
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		matched = prepare_owners(rel, t, ch, created);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return matched;
}

typedef struct OwnerWalk
{
	Relation	rel;
	void		(*visit) (void *, BlockNumber);
	void	   *arg;
	SiftOwnerVisit slots;
	uint64		seek;
	BlockNumber cut;
	int			moved;
	uint32		leaf;
	Page		image;
} OwnerWalk;

static bool
walk_node(OwnerWalk *walk, OwnerRef ref, int level, uint32 prefix)
{
	sift_phase_visit(sift_resource_id(core_manifest_ownership, walk_node_visits, count));
	OwnerNode	node;

	CHECK_FOR_INTERRUPTS();
	read_node(walk->rel, ref, level, prefix, &node, walk->image);
	if (walk->visit)
		walk->visit(walk->arg, ref.blk);
	if (level == 0)
	{
		if (walk->slots)
		{
			for (int i = 0; i < OWNER_LEAVES; i++)
				walk->slots(walk->arg, prefix + i, node.slots[i]);
			return false;
		}
		walk->leaf = prefix;
		walk->moved = ref.blk >= walk->cut;
		return walk->visit == NULL;
	}
	int			shift = 5 + 8 * (level - 1);
	int			n = level == SIFT_OWNER_HEIGHT ? 8 : OWNER_FANOUT;

	for (int i = 0; i < n; i++)
	{
		uint32		key = prefix | ((uint32) i << shift);

		if (node.child[i].blk && (uint64) key + (UINT64CONST(1) << shift) > walk->seek &&
			walk_node(walk, node.child[i], level - 1, key))
		{
			walk->moved += ref.blk >= walk->cut;
			return true;
		}
	}
	return false;
}

static bool
walk_root(OwnerWalk *walk)
{
	sift_phase_visit(sift_resource_id(core_manifest_ownership, walk_root_visits, count));
	const SiftColMetaPageData *m = SIFT_COL_META(BufferGetPage(sift_struct_read_meta(walk->rel)));

	if (!(m->common.compat_flags & SIFT_COMPAT_PACK_OWNERS) || SIFT_OWNER_ROOT(m)->blk == InvalidBlockNumber)
		return false;
	bool		found;

	walk->image = palloc(BLCKSZ);
	found = walk_node(walk, owner_ref(*SIFT_OWNER_ROOT(m)), SIFT_OWNER_HEIGHT, 0);
	pfree(walk->image);
	return found;
}

void
sift_mf_verify_owners(Relation rel, uint64 version, SiftOwnerVisit visit, void *arg)
{
	OwnerWalk	walk = {.rel = rel,.slots = visit,.arg = arg};
	SiftStructRead read;

	sift_struct_read_lock(rel, &read);
	PG_TRY();
	{
		if (SIFT_COL_META(BufferGetPage(read.meta))->manifest_version != version)
			ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
						errmsg("sift: manifest changed during packed ownership verification")));
		walk_root(&walk);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
}

void
sift_mf_walk_owners(Relation rel, void (*visit) (void *, BlockNumber), void *arg)
{
	OwnerWalk	walk = {.rel = rel,.visit = visit,.arg = arg};

	walk_root(&walk);
}

static void
build_rehome(Relation rel, Tree *t, Change *ch, BlkVec *created, void *arg)
{
	sift_mf_read_leaves(rel, t, 0, 1, ch, 0);
	append_edit(ch, (OwnerEdit) {.blk = *(uint32 *) arg});
	ch->owners->rehome = true;
}

bool
sift_manifest_rehome_owners(Relation rel, BlockNumber cut, uint64 *cursor, int *moved)
{
	OwnerWalk	walk = {.rel = rel,.cut = cut,.seek = *cursor};
	SiftStructRead read;
	bool		found;

	sift_struct_read_lock(rel, &read);
	PG_TRY();
	{
		found = walk_root(&walk);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	*moved = walk.moved;
	if (found)
	{
		if (walk.moved)
		{
			/* The path nodes already below the cut need new homes before the old copies retire. */
			uint32		pages = SIFT_OWNER_HEIGHT + 1 - walk.moved;

			(void) sift_fsm_move_meta_below(rel, cut, pages);
			sift_mf_run_change(rel, NULL, 0, build_rehome, &walk.leaf, sift_mf_zero_bound, false);
		}
		*cursor = (uint64) walk.leaf + OWNER_LEAVES;
	}
	return !found;
}
