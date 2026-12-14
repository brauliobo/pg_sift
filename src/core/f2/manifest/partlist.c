#include "core/host.h"
#include "core/bounds.h"

#include "col/f2/del/delvec_delta.h"
#include "col/f2/part/format.h"
#include "core/f2/chain_io.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/batch.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/test.h"
#include "core/f2/walk.h"
#include "core/page_io.h"
#include "core/spool.h"

typedef struct PartReadArg
{
	const SiftPartitionEntry *entry;
	SiftPartDesc *out;
	int			n;
	BlkVec	   *blocks;
	SiftColDeltaAnchor *anchor;
} PartReadArg;

#ifdef SIFT_TESTING
uint64 sift_test_manifest_partlist_reads;
#endif

void
sift_mf_decode_parts(Relation rel, Page page, SiftPartDesc *out)
{
	const SiftPartListPageData *l = PLIST(page);

	if ((l->flags & SIFT_PARTLIST_FLAG_GRANULES) == 0)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("sift index \"%s\": legacy 224-byte part descriptors are retired", RelationGetRelationName(rel)),
						errhint("REINDEX the index to rebuild it in Format 2.3.")));
	if (SiftPageGetUsed(page) < offsetof(SiftPartListPageData, parts) + l->nparts * sizeof(SiftPartDesc))
		SIFT_CORRUPT(rel, "The part list of partition %llu is too short for its descriptors.", (unsigned long long) l->part_id);
	memcpy(out, l->parts, l->nparts * sizeof(SiftPartDesc));
}

static BlockNumber
partlist_page(Relation rel, BlockNumber blk, Page p, void *arg)
{
	PartReadArg *a = arg;
	SiftPartListPageData *l = PLIST(p);

	if (l->part_id != a->entry->part_id || l->manifest_gen != a->entry->manifest_gen || l->nparts == 0 || l->nparts > a->entry->nparts - a->n)
		SIFT_CORRUPT(rel, "Block %u: the part list of partition %llu holds %u parts, the directory says %u in all.", blk, (unsigned long long) a->entry->part_id, l->nparts, a->entry->nparts);
	sift_mf_decode_parts(rel, p, a->out + a->n);
	if (a->n == 0 && a->anchor != NULL)
		*a->anchor = sift_mf_partlist_anchor(rel, l, p);
	a->n += l->nparts;
	if (a->blocks != NULL)
		sift_mf_blk_add(a->blocks, blk);
	return l->next_blk;
}

SiftPartDesc *
sift_mf_read_parts(Relation rel, const SiftPartitionEntry *entry, int *nparts, BlkVec *blocks, int *pages, SiftColDeltaAnchor *anchor, int *left)
{
	PartReadArg a = {.entry = entry,.blocks = blocks,.anchor = anchor};
	SiftWalk	w = SIFT_WALK_INIT(rel, "the list of a partition");
	const Size max_per_page = (SIFT_PAGE_PAYLOAD - offsetof(SiftPartListPageData, parts)) / sizeof(SiftPartDesc);

#ifdef SIFT_TESTING
	sift_test_manifest_partlist_reads += entry->manifest_blk != InvalidBlockNumber;
#endif
	if (entry->nparts > PG_INT32_MAX ||
		(entry->nparts > SIFT_PARTLIST_CAP * SIFT_WALK_EAGER && entry->nparts / SIFT_PARTLIST_CAP >= RelationGetNumberOfBlocks(rel)))
		SIFT_CORRUPT(rel, "The directory says partition %llu has %u parts, more than its part list pages can hold.", (unsigned long long) entry->part_id, entry->nparts);
	if (left != NULL && entry->nparts > (uint64) *left * max_per_page)
		return NULL;
	if (anchor != NULL)
		*anchor = sift_col_delta_anchor_none();
	for (BlockNumber blk = entry->manifest_blk; sift_walk_on(&w, blk);)
	{
		Page		p;

		if (left != NULL && *left == 0)
		{
			if (a.out != NULL)
				pfree(a.out);
			return NULL;
		}
		if (left != NULL)
			--*left;
		p = sift_mf_read_page(rel, blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, entry->manifest_gen, (uint32) entry->part_id, pages);
		if (a.out == NULL && (PLIST(p)->flags & SIFT_PARTLIST_FLAG_DELTA) != 0)
			return sift_mf_read_delta_chain(rel, entry, p, nparts, blocks, pages, anchor, left);
		if (a.out == NULL)
			a.out = palloc_extended((Size) Max(entry->nparts, 1) * sizeof(SiftPartDesc), MCXT_ALLOC_HUGE);
		blk = partlist_page(rel, blk, p, &a);
		pfree(p);
	}
	if (a.n != (int) entry->nparts)
		SIFT_CORRUPT(rel, "The part list of partition %llu holds %d parts, the directory says %u.", (unsigned long long) entry->part_id, a.n, entry->nparts);
	*nparts = a.n;
	return a.out != NULL ? a.out : palloc(sizeof(SiftPartDesc));
}

SiftPartDesc *
sift_mf_read_parts_chain(Relation rel, const SiftPartitionEntry *entry, int *nparts, BlkVec *blocks, int *pages, SiftColDeltaAnchor *anchor)
{
	return sift_mf_read_parts(rel, entry, nparts, blocks, pages, anchor, NULL);
}

SiftPartDesc *
sift_manifest_read_parts(Relation rel, const SiftPartitionEntry *entry, int *nparts)
{
	return sift_mf_read_parts(rel, entry, nparts, NULL, NULL, NULL, NULL);
}

void
sift_manifest_anchor_forget(void)
{
	while (sift_mf_anchor_evict())
		;
}

SiftColDeltaAnchor
sift_manifest_read_col_delta(Relation rel, const SiftPartitionEntry *entry)
{
	Page		p;
	SiftColDeltaAnchor a;

	if (sift_partentry_is_tail_backed(entry))
	{
		SiftPartTailView v;

		sift_part_tail_read(rel, entry, &v);
		return v.col_delta;
	}
	if ((entry->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0)
		return sift_col_delta_anchor_none();
	if (sift_mf_anchor_get(&rel->rd_locator, entry, &a))
		return a;
	p = sift_mf_read_page(rel, entry->manifest_blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, entry->manifest_gen, (uint32) entry->part_id, NULL);
	a = sift_mf_partlist_anchor(rel, PLIST(p), p);
	pfree(p);
	sift_mf_anchor_put(&rel->rd_locator, entry, a);
	return a;
}

typedef struct PartListArg
{
	uint64		part_id;
	uint64		gen;
	const SiftPartDesc *parts;
	const SiftColDeltaAnchor *anchor;
} PartListArg;

static void
partlist_fill(char *img, int from, int cnt, BlockNumber next, void *arg)
{
	const PartListArg *a = arg;
	SiftPartListPageData *l;

	sift_page_init_part(img, SIFT_PT_PARTLIST, a->gen, (uint32) a->part_id);
	l = PLIST(img);
	l->magic = SIFT_PARTLIST_MAGIC;
	l->nparts = cnt;
	l->flags = SIFT_PARTLIST_FLAG_GRANULES;
	l->next_blk = next;
	l->part_id = a->part_id;
	l->manifest_gen = a->gen;
	memcpy(l->parts, a->parts + from, cnt * sizeof(SiftPartDesc));
	SiftPageSetUsed(img, offsetof(SiftPartListPageData, parts) + cnt * sizeof(SiftPartDesc));
	if (from == 0 && a->anchor != NULL && sift_col_delta_anchor_has_chain(a->anchor))
	{
		l->flags |= SIFT_PARTLIST_FLAG_COL_DELTA;
		memcpy((char *) l->parts + cnt * sizeof(SiftPartDesc), a->anchor, sizeof(*a->anchor));
		SiftPageSetUsed(img, SiftPageGetUsed(img) + sizeof(*a->anchor));
	}
	sift_page_seal(img);
}

BlockNumber
sift_mf_write_partlist(Relation rel, uint64 part_id, uint64 gen, const SiftPartDesc *parts, int n, BlkVec *created, const SiftColDeltaAnchor *anchor)
{
	PartListArg a = {part_id, gen, parts, anchor};

	return sift_f2_chain_write(rel, &(SiftChainSpec) {n, SIFT_PARTLIST_CAP, sift_mf_chain_blk, created, partlist_fill, &a});
}

typedef struct BatchVector
{
	BlockNumber blk;
	uint32		len;
} BatchVector;

typedef struct BatchSlot
{
	uint64		gen;
	BlockNumber blk;
	uint16		slot;
} BatchSlot;

struct SiftManifestBatch
{
	Relation	rel;
	uint64		version;
	uint32		key_sig;
	SiftPartitionEntry before;
	SiftPartitionEntry after;
	SiftColDeltaAnchor anchor;
	uint64		least;
	FullTransactionId oldest;
	BlockNumber pending;
	BlockNumber current;
	SiftSpoolPool pool;
	SiftSpool  *created;
	SiftSpool  *retired;
	SiftSpool  *vectors;
	SiftSpool  *packed;
	uint64		remaining;
	uint64		slots;
	volatile bool *committed;
	bool		has_scope_ref;
	SiftManifestScopeRef scope_ref;
	SiftPartDesc page[SIFT_PARTLIST_CAP];
	int			n;
};

SiftManifestBatch *
sift_manifest_batch_begin(Relation rel, const SiftPartitionEntry *before, uint64 version, uint32 key_sig)
{
	sift_phase_visit(sift_resource_id(core_manifest_publish, manifest_batch_begin_visits, count));
	SiftManifestBatch *b = palloc0(sizeof(*b));

	b->rel = rel;
	b->version = version;
	b->key_sig = key_sig;
	b->before = b->after = *before;
	sift_mf_entry_no_parts(&b->after);
	b->after.manifest_blk = b->current = b->pending = InvalidBlockNumber;
	b->after.manifest_gen = sift_manifest_new_gen(rel, 1);
	b->least = PG_UINT64_MAX;
	b->pool.budget = BLCKSZ;
	b->created = sift_spool_pool(&b->pool);
	b->retired = sift_spool_pool(&b->pool);
	b->vectors = sift_spool_pool(&b->pool);
	b->packed = sift_spool_pool(&b->pool);
	if (!sift_partentry_is_tail_backed(before))
		b->anchor = sift_manifest_read_col_delta(rel, before);
	else
		b->anchor = sift_col_delta_anchor_none();
	return b;
}

static BlockNumber
batch_alloc(SiftManifestBatch *b)
{
	BlkVec		created = {.v = &b->pending,.max = 1};
	BlockNumber blk = sift_mf_new_page_blk(b->rel, &created);

	sift_spool_write(b->created, &blk, sizeof(blk));
	b->pending = InvalidBlockNumber;
	return blk;
}

static void
batch_flush(SiftManifestBatch *b, bool last)
{
	PGAlignedBlock img;
	BlockNumber next;
	bool		first = b->current == InvalidBlockNumber;
	PartListArg a = {b->after.part_id, b->after.manifest_gen, b->page, first ? &b->anchor : NULL};

	if (first)
		b->after.manifest_blk = b->current = batch_alloc(b);
	next = last ? InvalidBlockNumber : batch_alloc(b);
	partlist_fill(img.data, 0, b->n, next, &a);
	sift_mf_write_image(b->rel, b->current, img.data);
	b->current = next;
	b->n = 0;
}

void
sift_manifest_batch_put(SiftManifestBatch *b, const SiftPartDesc *part)
{
	sift_mf_check_added(b->rel, &b->before, part);
	if (b->n == SIFT_PARTLIST_CAP)
		batch_flush(b, false);
	SIFT_INVARIANT(b->n < lengthof(b->page), "sift: replacement list page exceeds its capacity");
	b->page[b->n++] = *part;
	sift_mf_fold_add(&b->after, part, 1);
	b->least = Min(b->least, part->part_gen);
	b->oldest = sift_mf_older_active(b->oldest, part->min_xid);
}

void
sift_manifest_batch_expect(SiftManifestBatch *b, const SiftPartDesc *input, uint32 dv_len)
{
	if (input->dv_blk != InvalidBlockNumber)
	{
		BatchVector v = {input->dv_blk, dv_len};

		sift_spool_write(b->vectors, &v, sizeof(v));
	}
	if (input->flags & SIFT_PART_FLAG_PACKED_SLOT)
	{
		BatchSlot s = {input->part_gen, input->header_blk, SIFT_PART_PACK_SLOT(input->flags)};

		sift_spool_write(b->packed, &s, sizeof(s));
	}
}

uint64
sift_manifest_batch_packed_rewind(SiftManifestBatch *b)
{
	sift_spool_rewind(b->packed);
	return b->slots = sift_spool_len(b->packed) / sizeof(BatchSlot);
}

bool
sift_manifest_batch_packed_next(SiftManifestBatch *b, BlockNumber *block, uint16 *slot, uint64 *gen)
{
	BatchSlot s;

	if (!b->slots)
		return false;
	sift_spool_read(b->packed, &s, sizeof(s));
	b->slots--;
	*block = s.blk;
	*slot = s.slot;
	*gen = s.gen;
	return true;
}

void
sift_manifest_batch_retire(SiftManifestBatch *b, const SiftExtent *ext, int n)
{
	sift_spool_write(b->retired, ext, n * sizeof(*ext));
}

uint64
sift_manifest_batch_rewind(SiftManifestBatch *b)
{
	sift_spool_rewind(b->retired);
	return b->remaining = sift_spool_len(b->retired) / sizeof(SiftExtent);
}

int
sift_manifest_batch_next(SiftManifestBatch *b, SiftExtent *out, int capacity)
{
	int			n = Min(b->remaining, (uint64) capacity);

	sift_spool_read(b->retired, out, n * sizeof(*out));
	b->remaining -= n;
	return n;
}

static uint64
retire_list(SiftManifestBatch *b)
{
	sift_phase_visit(sift_resource_id(core_manifest_publish, retire_list_visits, count));
	SiftWalk w = SIFT_WALK_INIT(b->rel, "the replaced part list");
	uint64 gen = b->before.manifest_gen;

	for (BlockNumber blk = b->before.manifest_blk; sift_walk_on(&w, blk);)
	{
		Page p = sift_mf_read_page(b->rel, blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, gen, b->before.part_id, NULL);
		SiftPartListPageData *l = PLIST(p);

		if (l->flags & SIFT_PARTLIST_FLAG_DELTA)
			gen = ((SiftPartListDeltaHdr *) l->parts)->prev_gen;
		sift_manifest_batch_retire(b, &(SiftExtent) {blk, 1}, 1);
		blk = l->next_blk;
		pfree(p);
	}
	return w.steps;
}

static bool
batch_current(SiftManifestBatch *b, const SiftPartitionEntry *now, uint64 version)
{
	sift_phase_visit(sift_resource_id(core_manifest_publish, batch_current_visits, count));
	if (now->part_id != b->before.part_id || now->manifest_blk != b->before.manifest_blk ||
		now->manifest_gen != b->before.manifest_gen || (version != b->version && memcmp(now, &b->before, sizeof(*now)) != 0))
		return false;
	sift_spool_rewind(b->vectors);
	for (uint64 i = 0; i < sift_spool_len(b->vectors); i += sizeof(BatchVector))
	{
		BatchVector v;

		sift_spool_read(b->vectors, &v, sizeof(v));
		if (sift_dv_stream_len(b->rel, v.blk) != v.len)
			return false;
	}
	return true;
}

void
sift_manifest_batch_set_scope_ref(SiftManifestBatch *b, const SiftManifestScopeRef *ref)
{
	if (ref != NULL)
	{
		b->scope_ref = *ref;
		b->has_scope_ref = true;
	}
}

static void
build_batch(Relation rel, Tree *t, Change *ch, BlkVec *created, void *arg)
{
	SiftManifestBatch *b = arg;
	const SiftPartitionEntry *e = &b->before;

	sift_mf_read_leaves(rel, t, sift_mf_find_leaf(t, e->key_lo), 1, ch, 2);
	int			i = sift_mf_leaf_search(ch->ents, ch->nents, e->key_lo);

	if (i >= ch->nents || !batch_current(b, &ch->ents[i], t->meta.manifest_version))
	{
		ch->conflict = true;
		return;
	}
	ch->ents[i] = b->after;
	ch->committed = b->committed;
	ch->batch = b;
	ch->new_min_xid = b->oldest;
	if (b->has_scope_ref)
	{
		SiftManifestEdit se = {.update_scopes = &b->scope_ref, .nupdate_scopes = 1};

		sift_mf_build_scopes(rel, t, ch, &se, created);
	}
	sift_mf_note_key_sig(ch, b->key_sig);
	sift_mf_note_list(ch, b->least);
	sift_mf_account(ch, e, &b->after);
}

bool
sift_manifest_batch_publish(SiftManifestBatch *b, volatile bool *committed)
{
	const uint64 part_id = b->before.part_id;

	b->committed = committed;
	if (b->n)
		batch_flush(b, true);
	else if (b->before.flags & SIFT_PARTENTRY_HAS_COL_DELTA)
		return false;
	sift_mf_refresh_hot_active(&b->after);
	uint64		retired = retire_list(b);

	SIFT_F2_GATE(SIFT_F2_GATE_MANIFEST);
	sift_mf_run_change(b->rel, &part_id, 1, build_batch, b, b->before.key_lo, false);
	elog(DEBUG1, "sift vacuum publication: retired=%llu written=%llu vectors=%llu committed=%d",
		 (unsigned long long) retired, (unsigned long long) (sift_spool_len(b->created) / sizeof(BlockNumber)),
		 (unsigned long long) (sift_spool_len(b->vectors) / sizeof(BatchVector)), *committed);
	return *committed;
}

void
sift_manifest_batch_end(SiftManifestBatch *b)
{
	sift_phase_visit(sift_resource_id(core_manifest_publish, manifest_batch_end_visits, count));
	if (b->committed == NULL || !*b->committed)
	{
		if (b->pending != InvalidBlockNumber)
			sift_fsm_release_unpublished_blocks_quiet(b->rel, &b->pending, &(int) {1});
		sift_spool_rewind(b->created);
		for (uint64 i = 0; i < sift_spool_len(b->created); i += sizeof(BlockNumber))
		{
			BlockNumber blk;

			sift_spool_read(b->created, &blk, sizeof(blk));
			sift_fsm_release_unpublished_blocks_quiet(b->rel, &blk, &(int) {1});
		}
	}
	sift_spool_close(b->created);
	sift_spool_close(b->retired);
	sift_spool_close(b->vectors);
	sift_spool_close(b->packed);
	pfree(b);
}
