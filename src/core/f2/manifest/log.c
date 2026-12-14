/*
 * core/f2/manifest/log.c - Format 2.1 append-only log-structured manifest deltas (SIFT_F21_LOG_MANIFEST)
 * and compact custom-RMGR WAL for newly initialized manifest pages (SIFT_XLOG_MF_INIT).
 */
#include "core/host.h"
#include "core/bounds.h"

#include "access/xlog.h"
#include "access/xloginsert.h"
#include "access/xlogutils.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"

#include "col/f2/part/format.h"
#include "core/damage.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/source.h"
#include "core/f2/manifest/test.h"
#include "core/f2/vm_xlog.h"
#include "core/memtrack.h"
#include "core/page_io.h"

typedef struct SiftXlMfInit
{
	SiftPageOpaqueData opaque;
	uint16		used;
	uint16		pad[3];
} SiftXlMfInit;

StaticAssertDecl(sizeof(SiftXlMfInit) == sizeof(SiftPageOpaqueData) + 8, "SiftXlMfInit header size");

void
sift_mf_xlog_init_page(Relation rel, BlockNumber blk, const char *image)
{
	Buffer		buf = sift_blk_new(rel, blk);
	Page		page = BufferGetPage(buf);
	uint16		used = (uint16) SiftPageGetUsed(image);
	SiftXlMfInit rec = {0};

	SIFT_INVARIANT(used <= SIFT_PAGE_PAYLOAD, "manifest page payload %u exceeds page room", used);
	rec.opaque = *SiftPageGetOpaque((Page) image);
	rec.used = used;
	START_CRIT_SECTION();
	memcpy(page, image, BLCKSZ);
	MarkBufferDirty(buf);
	sift_xlog_pages_written++;
	if (RelationNeedsWAL(rel))
	{
		XLogBeginInsert();
		XLogRegisterData((char *) &rec, sizeof(rec));
		if (used > 0)
			XLogRegisterData((char *) SiftPageGetData(image), used);
		XLogRegisterBuffer(0, buf, REGBUF_WILL_INIT);
		PageSetLSN(page, XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_MF_INIT));
	}
	END_CRIT_SECTION();
	UnlockReleaseBuffer(buf);
}

void
sift_mf_xlog_redo(XLogReaderState *r)
{
	const SiftXlMfInit *rec;
	uint32		len = XLogRecGetDataLen(r);
	Buffer		buf;

	if (len < sizeof(SiftXlMfInit))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift manifest init record of %u bytes", len));
	rec = (const SiftXlMfInit *) XLogRecGetData(r);
	if (rec->used > SIFT_PAGE_PAYLOAD || len != sizeof(SiftXlMfInit) + rec->used)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift manifest init record length %u mismatches used %u", len, rec->used));
	if (XLogReadBufferForRedoExtended(r, 0, RBM_ZERO_AND_LOCK, false, &buf) == BLK_NEEDS_REDO)
	{
		Page		page = BufferGetPage(buf);

		PageInit(page, BLCKSZ, sizeof(SiftPageOpaqueData));
		*SiftPageGetOpaque(page) = rec->opaque;
		if (rec->used > 0)
			memcpy(SiftPageGetData(page), (const char *) (rec + 1), rec->used);
		SiftPageSetUsed(page, rec->used);
		PageSetLSN(page, r->EndRecPtr);
		MarkBufferDirty(buf);
	}
	if (BufferIsValid(buf))
		UnlockReleaseBuffer(buf);
}

void
sift_mf_xlog_desc(StringInfo buf, XLogReaderState *r)
{
	const SiftXlMfInit *rec = (const SiftXlMfInit *) XLogRecGetData(r);

	if (XLogRecGetDataLen(r) < sizeof(SiftXlMfInit))
		appendStringInfo(buf, "short record of %u bytes", XLogRecGetDataLen(r));
	else
		appendStringInfo(buf, "type %u part %u gen %llu used %u", rec->opaque.type, rec->opaque.part_id,
						 (unsigned long long) rec->opaque.gen, rec->used);
}

static inline Size
delta_body_bytes(int ndrop, int nadd, int nupdate)
{
	return offsetof(SiftPartListPageData, parts) + sizeof(SiftPartListDeltaHdr) +
		(Size) ndrop * sizeof(uint64) + ((Size) nadd + (Size) nupdate) * sizeof(SiftPartDesc);
}

bool
sift_mf_delta_fits(int ndrop, int nadd, int nupdate, bool has_anchor)
{
	Size		need;

	if (ndrop < 0 || nadd < 0 || nupdate < 0 || ndrop > PG_UINT16_MAX || nadd > PG_UINT16_MAX || nupdate > PG_UINT16_MAX)
		return false;
	if (nadd + nupdate > PG_UINT16_MAX)
		return false;
	need = delta_body_bytes(ndrop, nadd, nupdate) + (has_anchor ? sizeof(SiftColDeltaAnchor) : 0);
	return need <= SIFT_PAGE_PAYLOAD;
}

static const SiftPartListDeltaHdr *
delta_hdr(Relation rel, const SiftPartListPageData *l, const char *page)
{
	const SiftPartListDeltaHdr *dh;
	Size		body;

	if (SiftPageGetUsed(page) < offsetof(SiftPartListPageData, parts) + sizeof(SiftPartListDeltaHdr))
		SIFT_CORRUPT(rel, "The delta part list of partition %llu is truncated.", (unsigned long long) l->part_id);
	dh = (const SiftPartListDeltaHdr *) l->parts;
	body = delta_body_bytes(dh->ndrop, dh->nadd, dh->nupdate);
	if ((uint32) dh->nadd + (uint32) dh->nupdate != l->nparts || body > SiftPageGetUsed(page))
		SIFT_CORRUPT(rel, "The delta part list of partition %llu has inconsistent counts.", (unsigned long long) l->part_id);
	return dh;
}

SiftColDeltaAnchor
sift_mf_partlist_anchor(Relation rel, const SiftPartListPageData *l, const char *page)
{
	SiftColDeltaAnchor a = sift_col_delta_anchor_none();
	uint32		at;

	if ((l->flags & SIFT_PARTLIST_FLAG_COL_DELTA) == 0)
		return a;
	if ((l->flags & SIFT_PARTLIST_FLAG_DELTA) != 0)
	{
		const SiftPartListDeltaHdr *dh = delta_hdr(rel, l, page);

		at = (uint32) delta_body_bytes(dh->ndrop, dh->nadd, dh->nupdate);
	}
	else
	{
		if ((l->flags & SIFT_PARTLIST_FLAG_GRANULES) == 0)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
							errmsg("sift index \"%s\": legacy 224-byte part descriptors are retired", RelationGetRelationName(rel)),
							errhint("REINDEX the index to rebuild it in Format 2.3.")));
		at = offsetof(SiftPartListPageData, parts) + l->nparts * sizeof(SiftPartDesc);
	}
	if (SiftPageGetUsed(page) < at + sizeof(a))
		SIFT_CORRUPT(rel, "The part list of partition %llu says it has a column delta anchor and is too short to hold it.", (unsigned long long) l->part_id);
	memcpy(&a, SiftPageGetData(page) + at, sizeof(a));
	if (!sift_col_delta_anchor_sane(&a))
		SIFT_CORRUPT(rel, "The column delta anchor of partition %llu is not one of this format.", (unsigned long long) l->part_id);
	return a;
}

uint16
sift_mf_peek_head(Relation rel, const SiftPartitionEntry *entry, SiftColDeltaAnchor *anchor, int *pages)
{
	Page		p;
	SiftPartListPageData *l;
	uint16		depth = 0;

	if (anchor != NULL)
		*anchor = sift_col_delta_anchor_none();
	if (entry->manifest_blk == InvalidBlockNumber)
		return 0;
	p = sift_mf_read_page(rel, entry->manifest_blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, entry->manifest_gen, (uint32) entry->part_id, pages);
	l = PLIST(p);
	if (l->part_id != entry->part_id || l->manifest_gen != entry->manifest_gen)
		SIFT_CORRUPT(rel, "Block %u: the head part list page of partition %llu does not match the directory.", entry->manifest_blk, (unsigned long long) entry->part_id);
	if (anchor != NULL)
		*anchor = sift_mf_partlist_anchor(rel, l, p);
	if ((l->flags & SIFT_PARTLIST_FLAG_DELTA) != 0)
		depth = delta_hdr(rel, l, p)->delta_depth;
	pfree(p);
	return depth;
}

SiftPartDesc *
sift_mf_read_delta_chain(Relation rel, const SiftPartitionEntry *entry, Page first_page, int *nparts, BlkVec *blocks, int *pages, SiftColDeltaAnchor *anchor, int *left)
{
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext scratch = sift_mem_allocset_create(caller, "sift mf delta");
	SiftPartListDeltaHdr *deltas[SIFT_PARTLIST_DELTA_MAX_DEPTH + 4];
	int			ndp = 0;
	BlockNumber blk = entry->manifest_blk;
	uint64		expect_gen = entry->manifest_gen;
	uint32		total_adds = 0;
	SiftPartDesc *out;
	Size		cap = Max((Size) entry->nparts, (Size) 16);
	int			n = 0;
	bool	   *dead;
	SiftGenMap	map;
	int			kept = 0;

	MemoryContextSwitchTo(scratch);
	if (anchor != NULL)
		*anchor = sift_col_delta_anchor_none();
	while (blk != InvalidBlockNumber)
	{
		Page		p;
		SiftPartListPageData *l;

		if (first_page == NULL && left != NULL && (*left)-- == 0)
			goto exhausted;
		p = first_page != NULL ? first_page : sift_mf_read_page(rel, blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, expect_gen, (uint32) entry->part_id, pages);
		l = PLIST(p);

		if (l->part_id != entry->part_id || l->manifest_gen != expect_gen)
			SIFT_CORRUPT(rel, "Block %u: the part list of partition %llu has mismatched header.", blk, (unsigned long long) entry->part_id);
		if (ndp == 0 && anchor != NULL)
			*anchor = sift_mf_partlist_anchor(rel, l, p);
		if ((l->flags & SIFT_PARTLIST_FLAG_DELTA) == 0)
		{
			/* Reached base checkpoint head; keep p for checkpoint scan below */
			first_page = p;
			break;
		}
		if (ndp >= (int) lengthof(deltas))
			SIFT_CORRUPT(rel, "The delta manifest chain of partition %llu exceeds the maximum depth.", (unsigned long long) entry->part_id);
		{
			const SiftPartListDeltaHdr *dh = delta_hdr(rel, l, p);
			Size		dlen = delta_body_bytes(dh->ndrop, dh->nadd, dh->nupdate) - offsetof(SiftPartListPageData, parts);
			SiftPartListDeltaHdr *copy = palloc(dlen);

			memcpy(copy, dh, dlen);
			total_adds += dh->nadd;
			if (blocks != NULL)
			{
				MemoryContextSwitchTo(caller);
				sift_mf_blk_add(blocks, blk);
				MemoryContextSwitchTo(scratch);
			}
			deltas[ndp++] = copy;
			expect_gen = dh->prev_gen;
			blk = l->next_blk;
			pfree(p);
			first_page = NULL;
		}
	}

	/* Read base checkpoint chain starting at (blk, expect_gen) */
	/* check-memory: allow one huge array of part descriptors for one partition */
	out = MemoryContextAllocExtended(caller, cap * sizeof(SiftPartDesc), MCXT_ALLOC_HUGE);
	while (blk != InvalidBlockNumber)
	{
		Page		p;
		SiftPartListPageData *l;

		if (first_page == NULL && left != NULL && (*left)-- == 0)
		{
			pfree(out);
			goto exhausted;
		}
		p = first_page != NULL ? first_page : sift_mf_read_page(rel, blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, expect_gen, (uint32) entry->part_id, pages);
		l = PLIST(p);

		first_page = NULL;
		if (l->part_id != entry->part_id || l->manifest_gen != expect_gen || l->nparts == 0 || (l->flags & SIFT_PARTLIST_FLAG_DELTA) != 0)
			SIFT_CORRUPT(rel, "Block %u: the checkpoint part list of partition %llu is invalid.", blk, (unsigned long long) entry->part_id);
		if ((Size) n + l->nparts > cap)
		{
			while ((Size) n + l->nparts > cap)
				cap *= 2;
			out = repalloc_extended(out, cap * sizeof(SiftPartDesc), MCXT_ALLOC_HUGE);
		}
		sift_mf_decode_parts(rel, p, out + n);
		n += l->nparts;
		if (blocks != NULL)
		{
			MemoryContextSwitchTo(caller);
			sift_mf_blk_add(blocks, blk);
			MemoryContextSwitchTo(scratch);
		}
		blk = l->next_blk;
		pfree(p);
	}

	/* Replay deltas oldest-to-newest using SiftGenMap + tombstone array */
	if ((Size) n + total_adds > cap)
	{
		cap = (Size) n + total_adds;
		out = repalloc_extended(out, Max(cap, (Size) 1) * sizeof(SiftPartDesc), MCXT_ALLOC_HUGE);
	}
	/* check-memory: allow one tombstone flag per part across checkpoint + deltas */
	dead = palloc0(Max((Size) n + total_adds, (Size) 1) * sizeof(bool));
	sift_gen_map_init(&map, out, n, (int) total_adds);
	for (int d = ndp - 1; d >= 0; d--)
	{
		const SiftPartListDeltaHdr *dh = deltas[d];
		const char *cur = (const char *) (dh + 1);
		const uint64 *drops = (const uint64 *) cur;
		const SiftPartDesc *adds = (const SiftPartDesc *) (drops + dh->ndrop);
		const SiftPartDesc *upds = adds + dh->nadd;

		for (int i = 0; i < dh->ndrop; i++)
		{
			int			at = sift_gen_map_find(&map, drops[i]);

			if (at < 0 || dead[at])
				SIFT_CORRUPT(rel, "The delta manifest of partition %llu drops unknown part %llu.", (unsigned long long) entry->part_id, (unsigned long long) drops[i]);
			dead[at] = true;
		}
		for (int i = 0; i < dh->nupdate; i++)
		{
			int			at = sift_gen_map_find(&map, upds[i].part_gen);

			if (at < 0 || dead[at])
				SIFT_CORRUPT(rel, "The delta manifest of partition %llu updates unknown part %llu.", (unsigned long long) entry->part_id, (unsigned long long) upds[i].part_gen);
			out[at] = upds[i];
		}
		for (int i = 0; i < dh->nadd; i++)
		{
			out[n] = adds[i];
			dead[n] = false;
			sift_gen_map_add(&map, n++);
		}
	}
	for (int i = 0; i < n; i++)
		if (!dead[i])
			out[kept++] = out[i];
	MemoryContextSwitchTo(caller);
	MemoryContextDelete(scratch);
	if (kept != (int) entry->nparts)
		SIFT_CORRUPT(rel, "The delta part list of partition %llu holds %d parts, the directory says %u.", (unsigned long long) entry->part_id, kept, entry->nparts);
	*nparts = kept;
	return out;

exhausted:
	*left = 0;
	MemoryContextSwitchTo(caller);
	MemoryContextDelete(scratch);
	return NULL;
}

BlockNumber
sift_mf_write_delta(Relation rel, uint64 part_id, uint64 gen, BlockNumber prev_blk, uint64 prev_gen, uint16 depth,
					const uint64 *drop_gens, int ndrop, const SiftPartDesc *add_parts, int nadd,
					const SiftPartDesc *upd_parts, int nupdate, BlkVec *created, const SiftColDeltaAnchor *anchor)
{
	BlockNumber blk = sift_mf_new_page_blk(rel, created);
	PGAlignedBlock img;
	SiftPartListPageData *l;
	SiftPartListDeltaHdr *dh;
	char	   *cur;
	bool		has_anchor = anchor != NULL && sift_col_delta_anchor_has_chain(anchor);
	Size		used;

	SIFT_INVARIANT(sift_mf_delta_fits(ndrop, nadd, nupdate, has_anchor), "manifest delta does not fit one page");
	sift_page_init_part(img.data, SIFT_PT_PARTLIST, gen, (uint32) part_id);
	l = PLIST(img.data);
	l->magic = SIFT_PARTLIST_MAGIC;
	l->nparts = (uint16) (nadd + nupdate);
	l->flags = SIFT_PARTLIST_FLAG_GRANULES | SIFT_PARTLIST_FLAG_DELTA | (has_anchor ? SIFT_PARTLIST_FLAG_COL_DELTA : 0);
	l->next_blk = prev_blk;
	l->part_id = part_id;
	l->manifest_gen = gen;
	dh = (SiftPartListDeltaHdr *) l->parts;
	memset(dh, 0, sizeof(*dh));
	dh->prev_gen = prev_gen;
	dh->delta_depth = depth;
	dh->ndrop = (uint16) ndrop;
	dh->nadd = (uint16) nadd;
	dh->nupdate = (uint16) nupdate;
	cur = (char *) (dh + 1);
	if (ndrop > 0)
	{
		memcpy(cur, drop_gens, (Size) ndrop * sizeof(uint64));
		cur += (Size) ndrop * sizeof(uint64);
	}
	if (nadd > 0)
	{
		memcpy(cur, add_parts, (Size) nadd * sizeof(SiftPartDesc));
		cur += (Size) nadd * sizeof(SiftPartDesc);
	}
	if (nupdate > 0)
	{
		memcpy(cur, upd_parts, (Size) nupdate * sizeof(SiftPartDesc));
		cur += (Size) nupdate * sizeof(SiftPartDesc);
	}
	if (has_anchor)
	{
		memcpy(cur, anchor, sizeof(*anchor));
		cur += sizeof(*anchor);
	}
	used = (Size) (cur - SiftPageGetData(img.data));
	SiftPageSetUsed(img.data, (uint32) used);
	sift_page_seal(img.data);
	sift_mf_write_image(rel, blk, img.data);
	return blk;
}

void
sift_mf_fold_add(SiftPartitionEntry *e, const SiftPartDesc *parts, int n)
{
	uint32		l0 = e->l0_count;
	uint32		l1 = sift_partentry_l1_count(e);
	uint32		small_l1 = sift_partentry_small_l1_count(e);
	uint32		pack = sift_mf_entry_pack_count(e);
	bool		hot = sift_mf_has_hot_part(e);

	e->nparts += (uint32) n;
	for (int i = 0; i < n; i++)
	{
		FullTransactionId hi = FullTransactionIdFollows(parts[i].dv_max_xid, parts[i].max_xid) && FullTransactionIdIsValid(parts[i].dv_max_xid) ?
			parts[i].dv_max_xid : parts[i].max_xid;

		e->total_rows += parts[i].nrows;
		e->total_dead += parts[i].ndead;
		e->total_bytes += parts[i].nbytes;
		l0 += parts[i].level == 0;
		l1 += parts[i].level == 1;
		small_l1 += parts[i].level == 1 && sift_part_small(&parts[i]);
		pack += sift_part_packable(&parts[i]);
		hot |= (parts[i].flags & SIFT_PART_FLAG_TIME_HOT) != 0;
		if (FullTransactionIdIsValid(parts[i].min_xid) && (!FullTransactionIdIsValid(e->min_xid) || FullTransactionIdPrecedes(parts[i].min_xid, e->min_xid)))
			e->min_xid = parts[i].min_xid;
		if (FullTransactionIdIsValid(hi) && (!FullTransactionIdIsValid(e->max_xid) || FullTransactionIdFollows(hi, e->max_xid)))
			e->max_xid = hi;
		for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
		{
			uint32		has_e = s == 0 ? SIFT_PARTENTRY_HAS_TIME0 : SIFT_PARTENTRY_HAS_TIME1;
			uint32		has_p = s == 0 ? SIFT_PART_FLAG_HAS_TIME0 : SIFT_PART_FLAG_HAS_TIME1;

			if ((e->flags & has_e) == 0)
				continue;
			if ((parts[i].flags & has_p) != 0)
			{
				e->time_min[s] = Min(e->time_min[s], parts[i].time_min[s]);
				e->time_max[s] = Max(e->time_max[s], parts[i].time_max[s]);
			}
			else
			{
				e->flags &= ~has_e;
				e->time_min[s] = PG_INT64_MIN;
				e->time_max[s] = PG_INT64_MAX;
			}
		}
	}
	e->l0_count = (uint16) Min(l0, (uint32) PG_UINT16_MAX);
	sift_mf_set_pack_count(e, pack);
	sift_mf_set_l1_summary(e, l1, small_l1, hot);
	sift_mf_refresh_hot_active(e);
}

void
sift_source_begin(SiftSourceCursor *cursor, const SiftPartitionEntry *entry)
{
	*cursor = (SiftSourceCursor) {.next = entry->manifest_blk,.gen = entry->manifest_gen,
		.chain = SIFT_WALK_INIT(NULL, "the list of a partition")};
#ifdef SIFT_TESTING
	sift_test_manifest_partlist_reads += entry->manifest_blk != InvalidBlockNumber;
#endif
}

void
sift_source_close(SiftSourceCursor *cursor)
{
	if (cursor->image != NULL)
		pfree(cursor->image);
	cursor->image = NULL;
}

static Page
source_page(Relation rel, const SiftPartitionEntry *entry, SiftSourceCursor *c, BlockNumber blk, uint64 gen)
{
	Page p = sift_mf_read_page(rel, blk, SIFT_PT_PARTLIST, SIFT_PARTLIST_MAGIC, gen, (uint32) entry->part_id, NULL);
	const SiftPartListPageData *l = PLIST(p);

	c->reads++;
	c->peak = Max(c->peak, MemoryContextMemAllocated(CurrentMemoryContext, false));
	if (l->part_id != entry->part_id || l->manifest_gen != gen)
		SIFT_CORRUPT(rel, "Block %u: the part list of partition %llu has mismatched header.", blk, (unsigned long long) entry->part_id);
	return p;
}

static SiftSourceDelta
source_delta(BlockNumber blk, uint64 gen, const SiftPartListDeltaHdr *dh)
{
	sift_phase_visit(sift_resource_id(core_manifest_stream, source_delta_visits, count));
	const uint64 *drops = (const uint64 *) (dh + 1);
	const SiftPartDesc *updates = (const SiftPartDesc *) (drops + dh->ndrop) + dh->nadd;
	SiftSourceDelta d = {.block = blk,.gen = gen,.low = UINT64_MAX,.drops = dh->ndrop,.updates = dh->nupdate,.adds = dh->nadd};

	for (int i = 0; i < dh->ndrop + dh->nupdate; i++)
	{
		const uint64 key = i < dh->ndrop ? drops[i] : updates[i - dh->ndrop].part_gen;

		d.low = Min(d.low, key);
		d.high = Max(d.high, key);
	}
	return d;
}

/* Apply newer edits to a checkpoint window or to the additions from one delta, oldest edit first. */
static void
source_edit(Relation rel, const SiftPartitionEntry *entry, SiftSourceCursor *c, int at, SiftSourcePage *page)
{
	sift_phase_visit(sift_resource_id(core_manifest_stream, source_edit_visits, count));
	SiftSourceDelta *edit = &c->deltas[at];

	/* Resume a partial page at its offset. Replay and decoding share one page of scratch. */
	sift_source_close(c);
	Page p = source_page(rel, entry, c, edit->block, edit->gen);
	const SiftPartListDeltaHdr *dh = delta_hdr(rel, PLIST(p), p);
	const uint64 *drops = (const uint64 *) (dh + 1);
	const SiftPartDesc *updates = (const SiftPartDesc *) (drops + dh->ndrop) + dh->nadd;
	uint32 n = 0;

	for (uint32 i = 0; i < page->n; i++)
	{
		SiftPartDesc *d = &page->parts[i];
		int j = 0;

		while (j < dh->ndrop && drops[j] != d->part_gen)
			j++;
		if (j < dh->ndrop)
		{
			edit->drops--;
			continue;
		}
		for (j = 0; j < dh->nupdate; j++)
			if (updates[j].part_gen == d->part_gen)
			{
				*d = updates[j];
				edit->updates--;
			}
		page->parts[n++] = *d;
	}
	page->n = n;
	pfree(p);
}

bool
sift_source_next(Relation rel, const SiftPartitionEntry *entry, SiftSourceCursor *c, SiftSourcePage *page)
{
	sift_phase_visit(sift_resource_id(core_manifest_stream, source_next_visits, count));
	/* check-complexity: allow unclassified-walk: bounded cursor advancing over checkpoint and delta pages */
	while (c->next != InvalidBlockNumber || c->add > 0)
	{
		const bool checkpoint = c->next != InvalidBlockNumber;
		const int newer = checkpoint ? c->depth : c->add - 1;
		const BlockNumber blk = checkpoint ? c->next : c->deltas[newer].block;
		const uint64 gen = checkpoint ? c->gen : c->deltas[newer].gen;
		const SiftPartListPageData *l;
		const char *data;
		Size stride;
		uint32 count;
		uint64 low = UINT64_MAX;
		uint64 high = 0;

		CHECK_FOR_INTERRUPTS();
		if (!checkpoint && c->deltas[newer].adds == 0)
		{
			c->add--;
			continue;
		}
		if (c->image == NULL)
		{
			if (checkpoint && c->offset == 0)
			{
				c->chain.rel = rel;
				sift_walk_step(&c->chain, blk);
			}
			c->image = source_page(rel, entry, c, blk, gen);
		}
		l = PLIST(c->image);
		if (l->flags & SIFT_PARTLIST_FLAG_DELTA)
		{
			const SiftPartListDeltaHdr *dh = delta_hdr(rel, l, c->image);

			if (checkpoint)
			{
				if (c->checkpoint || c->depth == lengthof(c->deltas))
					SIFT_CORRUPT(rel, "Block %u has an invalid delta chain.", blk);
				c->deltas[c->depth++] = source_delta(blk, gen, dh);
				c->add = c->depth;
				c->next = l->next_blk;
				c->gen = dh->prev_gen;
				sift_source_close(c);
				continue;
			}
			data = (const char *) (dh + 1) + dh->ndrop * sizeof(uint64);
			count = dh->nadd;
			stride = sizeof(SiftPartDesc);
		}
		else
		{
			c->checkpoint = true;
			if ((l->flags & SIFT_PARTLIST_FLAG_GRANULES) == 0)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
								errmsg("sift index \"%s\": legacy 224-byte part descriptors are retired", RelationGetRelationName(rel)),
								errhint("REINDEX the index to rebuild it in Format 2.3.")));
			stride = sizeof(SiftPartDesc);
			count = l->nparts;
			data = (const char *) l->parts;
			if (!checkpoint || !count || offsetof(SiftPartListPageData, parts) + count * stride > SiftPageGetUsed(c->image))
				SIFT_CORRUPT(rel, "Block %u has an invalid checkpoint part list.", blk);
		}
		page->first = c->ordinal;
		page->n = Min(lengthof(page->parts), count - c->offset);
		for (uint32 i = 0; i < page->n; i++)
		{
			page->parts[i] = (SiftPartDesc) {0};
			memcpy(&page->parts[i], data + c->offset++ * stride, stride);
			low = Min(low, page->parts[i].part_gen);
			high = Max(high, page->parts[i].part_gen);
		}
		if (c->offset == count)
		{
			if (checkpoint)
				c->next = l->next_blk;
			else
				c->add--;
			c->offset = 0;
			sift_source_close(c);
		}
		for (int i = newer - 1; i >= 0 && page->n; i--)
		{
			const SiftSourceDelta *edit = &c->deltas[i];

			if ((edit->drops || edit->updates) && low <= edit->high && edit->low <= high)
				source_edit(rel, entry, c, i, page);
		}
		if (page->n > 0)
		{
			if (page->n > entry->nparts - c->ordinal)
				SIFT_CORRUPT(rel, "Block %u exceeds the part count of the manifest.", blk);
			c->ordinal += page->n;
			return true;
		}
	}
	for (int i = 0; i < c->depth; i++)
		if (c->deltas[i].drops || c->deltas[i].updates)
			SIFT_CORRUPT(rel, "Block %u edits an unknown part.", c->deltas[i].block);
	if (c->ordinal != entry->nparts)
		SIFT_CORRUPT(rel, "The part list holds %u parts, the directory says %u.", c->ordinal, entry->nparts);
	return false;
}
