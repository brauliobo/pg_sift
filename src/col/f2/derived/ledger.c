#include "postgres.h"
#include "core/bounds.h"
#include "core/u64set.h"

#include "access/transam.h"
#include "access/genam.h"
#include "agg/order/bsort.h"
#include "core/spool.h"
#include "utils/memutils.h"

#include "col/f2/compact/lineage.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/lookup/build.h"
#include "core/cmp.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/cost_synopsis.h"
#include "col/f2/scope/plan_synopsis.h"
#include "col/f2/preagg/stats_test.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/crash_point.h"
#include "core/errctx.h"
#include "core/horizon.h"
#include "core/f2/chain_io.h"
#include "core/f2/fsm/release_guard.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/shm/manifest.h"
#include "core/test_phase.h"

typedef struct SiftDerivedLinkPage
{
	uint32 magic; uint16 n, reserved; uint32 crc32c; BlockNumber next;
	SiftDerivedLinkHeader header; char records[FLEXIBLE_ARRAY_MEMBER];
} SiftDerivedLinkPage;
StaticAssertDecl(offsetof(SiftDerivedLinkPage, crc32c) == SIFT_PAGE_CRC_OFF, "derived ledger CRC offset");
#define LINK_HEADER_SIZE offsetof(SiftDerivedLinkPage, records)
#define LEGACY_RECORD_BYTES offsetof(SiftDerivedRecord, granule)
#define LINK_CAP ((SIFT_PAGE_PAYLOAD - LINK_HEADER_SIZE) / LEGACY_RECORD_BYTES)

StaticAssertDecl(LEGACY_RECORD_BYTES == 344, "legacy derived link record must be 344 bytes");

int
sift_derived_record_cmp(const SiftDerivedLedger *ledger, const SiftDerivedRecord *a, const SiftDerivedRecord *b)
{
	if (a->link.src_gen != b->link.src_gen)
		return a->link.src_gen < b->link.src_gen ? -1 : 1;
	if (ledger->header.link_mode == SIFT_DERIVED_GRANULE_LINKS)
		return (a->granule > b->granule) - (a->granule < b->granule);
	return (a->link.derived_gen > b->link.derived_gen) - (a->link.derived_gen < b->link.derived_gen);
}

static const SiftDerivedLinkPage *
check_header(Relation rel, Page page, BlockNumber blk)
{
	const SiftDerivedLinkPage *p = (const SiftDerivedLinkPage *) SiftPageGetData(page);
	if (SiftPageGetUsed(page) < LINK_HEADER_SIZE || p->n > LINK_CAP ||
		SiftPageGetUsed(page) != LINK_HEADER_SIZE + p->n * LEGACY_RECORD_BYTES ||
		p->header.derived_state < SIFT_DERIVED_BUILDING || p->header.derived_state > SIFT_DERIVED_STALE ||
		p->header.link_mode < SIFT_DERIVED_PART_1TO1 || p->header.link_mode > SIFT_DERIVED_MULTI_GEN)
		SIFT_CORRUPT(rel, "Block %u has an invalid derived link page header.", blk);
	return p;
}

static void decode_link_record(const SiftDerivedLinkPage *p, int i, SiftDerivedRecord *record)
{
	*record = (SiftDerivedRecord) {0};
	memcpy(record, p->records + i * LEGACY_RECORD_BYTES, LEGACY_RECORD_BYTES);
}

bool
sift_derived_ledger_first(Relation index, const SiftColMetaPageData *meta, SiftDerivedLinkHeader *header,
						 SiftDerivedRecord *first)
{
	const BlockNumber blk = meta->derived_link_blk;
	Buffer      buf;
	Page        page;
	const SiftDerivedLinkPage *p;
	bool        found;
	*header = (SiftDerivedLinkHeader) {0};
	if (blk == InvalidBlockNumber)
		return false;
	if (sift_derived_meta_has_dir(meta))
	{
		SiftDerivedLedger ledger = {0};
		sift_derived_dir_read(index, meta, &ledger, true, first);
		*header = ledger.header;
		return meta->nderived_links > 0;
	}
	buf = sift_blk_read(index, blk, BUFFER_LOCK_SHARE);
	page = BufferGetPage(buf);
	sift_page_expect(index, page, blk, SIFT_PT_DERIVED_LINK, meta->derived_link_gen, 0);
	if (!sift_page_sum_ok(page) || *(const uint32 *) SiftPageGetData(page) != SIFT_DERIVED_LINK_MAGIC)
		SIFT_CORRUPT(index, "Block %u has an invalid derived link page checksum or magic.", blk);
	p = check_header(index, page, blk);
	*header = p->header;
	found = p->n > 0;
	if (found && first != NULL)
	{
		decode_link_record(p, 0, first);
		if (first->link.src_gen == 0 || first->link.derived_gen != first->part.part_gen)
			SIFT_CORRUPT(index, "Block %u holds an invalid derived link.", blk);
	}
	UnlockReleaseBuffer(buf);
	return found;
}

typedef struct LedgerRead
{
	SiftDerivedLedger *ledger;
	uint32      count;
	SiftDerivedRecord last;
} LedgerRead;

static BlockNumber
read_page(Relation index, BlockNumber blk, Page page, void *arg)
{
	LedgerRead *r = arg;
	SiftDerivedLedger *l = r->ledger;
	const SiftDerivedLinkPage *p = check_header(index, page, blk);
	if (l->nblocks == 0)
		l->header = p->header;
	if (l->nblocks >= Max(1, (r->count + LINK_CAP - 1) / LINK_CAP) || l->n + p->n > r->count ||
		(p->next != InvalidBlockNumber && p->n != LINK_CAP) || memcmp(&p->header, &l->header, sizeof(p->header)) != 0)
		SIFT_CORRUPT(index, "Block %u does not agree with the derived link ledger.", blk);
	for (int i = 0; i < p->n; i++)
	{
		const SiftDerivedRecord *prev = l->n > 0 ? &r->last : NULL;
		SiftDerivedRecord item;
		SiftDerivedRecord *d = &item;
		decode_link_record(p, i, d);
		if (d->link.src_gen == 0 || d->link.derived_gen != d->part.part_gen ||
			(prev != NULL && (sift_derived_record_cmp(l, prev, d) >= 0 ||
			 (prev->link.src_gen == d->link.src_gen &&
			  (prev->link.derived_gen == 0 || l->header.link_mode == SIFT_DERIVED_PART_1TO1)))))
			SIFT_CORRUPT(index, "Block %u holds an invalid or unordered derived link.", blk);
		if (!sift_derived_is_synthetic_gen(d->link.src_gen) &&
			(prev == NULL || prev->link.src_gen != d->link.src_gen))
			l->gens++;
		r->last = item;
		if (l->input != NULL)
			sift_spool_write(l->input, &item, sizeof(item));
		else
			l->records[l->n] = item;
		l->n++;
	}
	l->blocks[l->nblocks++] = blk;
	return p->next;
}

bool
sift_derived_scope_root(Relation index, const SiftColMetaPageData *meta, SiftDerivedLinkHeader *header, SiftDerivedRecord *root)
{
	if (!sift_derived_ledger_first(index, meta, header, root))
		return false;
	if (root->link.src_gen != 1 || root->link.derived_gen == 0 || root->link.derived_gen != root->part.part_gen ||
		!(root->part.flags & SIFT_PART_FLAG_SCOPE))
		SIFT_CORRUPT(index, "The derived scope ledger has an invalid summary root.");
	return true;
}

static void
read_ledger(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only, bool stream)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, read_ledger_visits, count));
	uint32      n = meta->nderived_links;
	BlockNumber blk = meta->derived_link_blk;
	uint64      gen = meta->derived_link_gen;
	LedgerRead  read = {.ledger = ledger,.count = n};
	*ledger = (SiftDerivedLedger) {.links_base_rows = (meta->common.ro_compat_flags & SIFT_ROCOMPAT_SCOPE_BASE_ROWS) != 0, .scope_absorbed = (meta->common.compat_flags & SIFT_F24_SCOPE_ABSORBED) != 0};
	if (blk == InvalidBlockNumber)
		return;
	if (header_only && !sift_derived_meta_has_dir(meta))
	{
		sift_derived_ledger_first(index, meta, &ledger->header, NULL);
		return;
	}
	if (stream)
		ledger->input = sift_spool_budget(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2);
	if (!header_only && index->rd_rel->relam == sift_catalog()->preagg_am)
		ledger->verdict = sift_preagg_verdict(index);
	if (sift_derived_meta_has_dir(meta))
	{
		sift_derived_dir_read(index, meta, ledger, header_only, NULL);
		if (ledger->verdict != NULL)
			sift_preagg_verdict_certify(ledger->verdict, ledger->lookup_certified, ledger->certified_lookup);
		return;
	}
	if (n > MaxAllocSize / sizeof(*ledger->records))
		SIFT_CORRUPT(index, "The derived link ledger has too many entries (%u).", n);
	/* check-memory: allow the link ledger by the size in its on-disk anchor */
	if (!stream) ledger->records = palloc_array(SiftDerivedRecord, Max(n, 1));
	ledger->blocks = palloc_array(BlockNumber, Max(1, (n + LINK_CAP - 1) / LINK_CAP));
#ifdef SIFT_TESTING
	sift_test_full_ledger_walks++;
#endif
	sift_f2_chain_read(index, blk, &(SiftChainReadSpec) {
		.what = "the derived link ledger",.type = SIFT_PT_DERIVED_LINK,.magic = SIFT_DERIVED_LINK_MAGIC,
		.gen = gen,.on_page = read_page,.arg = &read
	});
	if (stream)
		sift_spool_rewind(ledger->input);
	ledger->gens_valid = true;
	if (ledger->n != n)
		SIFT_CORRUPT(index, "The derived link ledger holds %d entries, the metapage says %u.", ledger->n, n);
}

void sift_derived_ledger_read(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only) { read_ledger(index, meta, ledger, header_only, false); }
void sift_derived_previous(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger) { read_ledger(index, meta, ledger, false, index->rd_rel->relam != sift_catalog()->scope_am); }

SiftDerivedRecord *
sift_derived_get(const SiftDerivedLedger *ledger, int i, SiftDerivedRecord *r)
{
	SiftSpool *sp = ledger->output != NULL ? ledger->output->records : ledger->input;
	Assert(i >= 0 && i < ledger->n);
	if (sp == NULL)
		*r = ledger->records[i];
	else
	{
		sift_spool_seek(sp, (uint64) i * sizeof(*r));
		sift_spool_read(sp, r, sizeof(*r));
	}
	return r;
}

int
sift_derived_lower(const SiftDerivedLedger *ledger, uint64 gen)
{
	SiftDerivedLedger *mut = (SiftDerivedLedger *) ledger;
	int			lo = 0;
	int			hi = ledger->n;
	SiftDerivedRecord item;

	sift_phase_visit(sift_resource_id(col_derived_stream, derived_lower_visits, count));
	if (ledger->n == 0)
		return 0;
	if (ledger->hint_valid)
	{
		if (ledger->hint_gen == gen)
			return ledger->hint_pos;
		if (ledger->hint_gen < gen)
		{
			/* Sequential forward scan from the previous lower-bound position */
			int			p = ledger->hint_pos;

			while (p < ledger->n && sift_derived_get(ledger, p, &item)->link.src_gen < gen)
				p++;
			mut->hint_pos = p;
			mut->hint_gen = gen;
			mut->hint_valid = true;
			return p;
		}
		hi = ledger->hint_pos;
	}
	while (lo < hi)
	{
		int			mid = lo + (hi - lo) / 2;

		if (sift_derived_get(ledger, mid, &item)->link.src_gen < gen)
			lo = mid + 1;
		else
			hi = mid;
	}
	mut->hint_pos = lo;
	mut->hint_gen = gen;
	mut->hint_valid = true;
	return lo;
}

bool
sift_derived_next_record(const SiftDerivedLedger *ledger, uint64 gen, int *pos, SiftDerivedRecord *record)
{
	if (*pos >= ledger->n || sift_derived_get(ledger, *pos, record)->link.src_gen != gen)
		return false;
	(*pos)++;
	return true;
}

static const SiftDerivedRecord *
record_at(const SiftDerivedLedger *ledger, int i, uint64 gen)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, record_at_visits, count));
	SiftDerivedRecord item;

	if (i == ledger->n || sift_derived_get(ledger, i, &item)->link.src_gen != gen)
		return NULL;
	if (ledger->input == NULL)
		return &ledger->records[i];
	SiftDerivedRecord *copy = palloc_object(SiftDerivedRecord);

	*copy = item;
	return copy;
}

const SiftDerivedRecord *sift_derived_record(const SiftDerivedLedger *ledger, uint64 src_gen) { return record_at(ledger, sift_derived_lower(ledger, src_gen), src_gen); }

const SiftDerivedRecord *
sift_derived_granule_record(const SiftDerivedLedger *ledger, uint64 src_gen, uint32 g)
{
	int lo = 0;
	int hi = ledger->n;

	if (ledger->header.link_mode != SIFT_DERIVED_GRANULE_LINKS)
		return sift_derived_record(ledger, src_gen);
	while (lo < hi)
	{
		const int mid = lo + (hi - lo) / 2;
		SiftDerivedRecord item;
		const SiftDerivedRecord *r = sift_derived_get(ledger, mid, &item);

		if (r->link.src_gen < src_gen || (r->link.src_gen == src_gen &&
			(uint64) r->granule + sift_derived_granule_span(r) <= g))
			lo = mid + 1;
		else
			hi = mid;
	}
	return record_at(ledger, lo, src_gen);
}

typedef struct LedgerWrite
{
	const SiftDerivedLedger *ledger;
	uint64      gen;
	SiftUncommittedGuard *guard;
} LedgerWrite;

static BlockNumber alloc_page(Relation index, void *arg) { return sift_uncommitted_guard_alloc_meta(((LedgerWrite *) arg)->guard, index); }

static void
fill_page(char *img, int from, int count, BlockNumber next, void *arg)
{
	const LedgerWrite *w = arg;
	SiftDerivedLinkPage *p;

	sift_page_init_part(img, SIFT_PT_DERIVED_LINK, w->gen, 0);
	p = (SiftDerivedLinkPage *) SiftPageGetData(img);
	p->magic = SIFT_DERIVED_LINK_MAGIC;
	p->n = w->ledger->n == 0 ? 0 : count;
	p->next = next;
	p->header = w->ledger->header;
	for (int i = 0; i < p->n; i++)
	{
		const Size bytes = LEGACY_RECORD_BYTES;

		memcpy(p->records + i * bytes, w->ledger->records + from + i, bytes);
	}
	SiftPageSetUsed(img, LINK_HEADER_SIZE + p->n * LEGACY_RECORD_BYTES);
	sift_page_seal(img);
}

static int compare_block(const void *a, const void *b) { const BlockNumber x = *(const BlockNumber *) a, y = *(const BlockNumber *) b; return (x > y) - (x < y); }

static SiftBlockSort *
retirement_diff(const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, retirement_diff_visits, count));
	if (previous == NULL || !previous->n || (ledger->input && ledger->input == previous->input))
		return NULL;
	SiftBlockSort *sort = sift_bsort_begin_raw(CurrentMemoryContext,
		sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 8), -1, false, false, sift_bsort_bytes_cmp, NULL);

	int i = 0;
	int j = 0;
	SiftDerivedRecord next, old;

	while (j < previous->n)
	{
		sift_derived_get(previous, j, &old);
		while (i < ledger->n)
		{
			sift_derived_get(ledger, i, &next);
			if (sift_derived_record_cmp(ledger, &next, &old) >= 0)
				break;
			if (next.link.derived_gen)
				sift_bsort_put_raw(sort, next.link.derived_gen, &next.link.derived_gen, sizeof(uint64));
			i++;
		}
		if (i < ledger->n && next.link.src_gen == old.link.src_gen && next.link.derived_gen == old.link.derived_gen)
		{
			if (next.link.derived_gen && (sift_derived_is_slice(&old) || sift_derived_is_slice(&next)))
				sift_bsort_put_raw(sort, next.link.derived_gen, &next.link.derived_gen, sizeof(uint64));
			i++;
		}
		else if (old.link.derived_gen)
			sift_bsort_put_raw(sort, old.link.derived_gen, &old.part, sizeof(old.part));
		j++;
	}
	for (; i < ledger->n; i++)
		if (sift_derived_get(ledger, i, &next)->link.derived_gen)
			sift_bsort_put_raw(sort, next.link.derived_gen, &next.link.derived_gen, sizeof(uint64));
	sift_bsort_finish(sort);
	return sort;
}

#ifdef SIFT_TESTING
static void sift_test_retired_reset(void *arg) { (*(uint64 *) arg)--; }
#endif

static void
retire_records(Relation index, SiftBlockSort *sort, const SiftDerivedLedger *previous, FullTransactionId horizon,
			   BlockNumber *blocks, int nblocks)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, retire_records_visits, count));
	MemoryContext part = sift_mem_allocset_create(CurrentMemoryContext, "sift derived retirement");
	const uint8 *data;
	uint32 len;
	uint64 seen = 0;
	SiftExtent batch[SIFT_FSM_QUEUE_CAP];
	int nbatch = 0;
#ifdef SIFT_TESTING
	uint64 *live = palloc0_object(uint64);
#endif

	while (sort != NULL && sift_bsort_next_raw(sort, &data, &len))
	{
		SiftPartDesc desc;
		MemoryContext outer;
		int n;

		if (len == sizeof(seen)) { memcpy(&seen, data, len); continue; }
		memcpy(&desc, data, sizeof(desc));
		if (desc.part_gen == seen) continue;
		seen = desc.part_gen;
		if ((desc.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0 &&
			(desc.flags & SIFT_PART_FLAG_PACKED_SLOT) == 0 &&
			(desc.ext_flags & SIFT_PART_EXT_REMOTE) == 0)
		{
			const SiftExtent one = {desc.header_blk, 1};

			sift_derived_retire_push(index, batch, &nbatch, &one, 1, horizon);
			continue;
		}
		outer = MemoryContextSwitchTo(part);
#ifdef SIFT_TESTING
		MemoryContextCallback *cb = palloc_object(MemoryContextCallback);

		*cb = (MemoryContextCallback) {.func = sift_test_retired_reset,.arg = live};
		MemoryContextRegisterResetCallback(part, cb);
		(*live)++;
		sift_retired_peak = Max(sift_retired_peak, *live);
#endif
		SiftExtent *ext = sift_part_blocks(sift_part_open_desc(index, &desc, sift_derived_part_id(index)), &n);

		sift_derived_retire_push(index, batch, &nbatch, ext, n, horizon);
		MemoryContextSwitchTo(outer);
		MemoryContextReset(part);
	}
	MemoryContextDelete(part);
	if (sort != NULL)
		sift_bsort_end(sort);
	if (nblocks > 0)
		qsort(blocks, nblocks, sizeof(*blocks), compare_block);
	for (int i = 0; i < previous->nblocks; i++)
	{
		BlockNumber block = previous->blocks[i];

		if (nblocks == 0 || bsearch(&block, blocks, nblocks, sizeof(*blocks), compare_block) == NULL)
			sift_derived_retire_push(index, batch, &nbatch, &(SiftExtent) {block, 1}, 1, horizon);
	}
	if (nbatch > 0)
		sift_fsm_release(index, batch, nbatch, horizon);
}

uint64
sift_derived_ledger_write_cost(Relation index, const SiftDerivedLedger *previous)
{
	uint64		extents = previous->nblocks;

	for (int i = 0; i < previous->n; i++)
	{
		const SiftDerivedRecord *r = &previous->records[i];

		if (r->link.derived_gen != 0)
		{
			const SiftPart *part = sift_part_open_desc(index, &r->part, sift_derived_part_id(index));

			extents += 1 + part->nextlist_pages + part->hdr.total_extents;
		}
	}
	/* Scope link pages, the metapage, two metadata allocations, the generation lease, and batched queue releases. */
	const uint64 chain_pages = (Max((uint64) previous->n, 1) + 1 + LINK_CAP - 1) / LINK_CAP;
	const uint64 releases = (extents + SIFT_FSM_QUEUE_CAP - 1) / SIFT_FSM_QUEUE_CAP;

	return sift_maint_page_write_cost(index, 4 + chain_pages + 5 * releases);
}

static bool
ledger_has_flag(const SiftDerivedLedger *ledger, uint32 flag)
{
	if (ledger->output != NULL)
		return flag == SIFT_DERIVED_LOOKUP_REFS ? ledger->output->lookup_refs :
			flag == SIFT_DERIVED_CONTRIB_NODE ? ledger->output->has_contrib_nodes : ledger->output->has_slices;
	for (int i = 0; i < ledger->n; i++)
		if (ledger->records[i].link.flags & flag)
			return true;
	return false;
}

bool
sift_derived_cert_changed(const SiftDerivedLedger *next, const SiftDerivedLedger *prev)
{
	return next->lookup_certified != prev->lookup_certified ||
		(next->lookup_certified &&
		 memcmp(next->certified_lookup, prev->certified_lookup, sizeof(prev->certified_lookup)) != 0);
}

static bool
ledger_payloads_identical(const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous)
{
	if (previous == NULL || ledger->n != previous->n || ledger->n <= 0 ||
		ledger->header.link_mode != previous->header.link_mode ||
		ledger->header.total_linked_rows != previous->header.total_linked_rows ||
		ledger->header.total_derived_bytes != previous->header.total_derived_bytes)
		return false;
	for (int i = 0; i < ledger->n; i++)
	{
		SiftDerivedRecord a,
						b;
		const SiftDerivedRecord *pa = sift_derived_get(ledger, i, &a);
		const SiftDerivedRecord *pb = sift_derived_get(previous, i, &b);

		if (pa->link.derived_gen != pb->link.derived_gen ||
			pa->payload_slice != pb->payload_slice ||
			pa->part.nbytes != pb->part.nbytes)
			return false;
	}
	return true;
}

void
sift_derived_ledger_write_below(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, SiftUncommittedGuard *parts, BlockNumber below)
{
	SiftUncommittedGuard *guard = palloc(sizeof(*guard));
	LedgerWrite w = {ledger, 0, guard};
	Relation	track = sift_maint_step_active() && index->rd_rel->relam == sift_catalog()->scope_am ? index : NULL;
	Relation	old_track = sift_f2_track_metadata(track);
	volatile SiftManifestPublish publish = {0};
	SiftBlockSort *volatile diff = NULL;

	sift_uncommitted_guard_init(guard, index);
	PG_TRY();
	{
		w.gen = sift_manifest_new_gen(index, 1);
		BlockNumber *blocks = NULL;
		int nblocks = 0;
		const bool	has_lookup_refs = ledger_has_flag(ledger, SIFT_DERIVED_LOOKUP_REFS);
		const bool	has_slices = ledger_has_flag(ledger, SIFT_DERIVED_PAYLOAD_SLICE);
		bool directory = index->rd_rel->relam != sift_catalog()->scope_am;
		bool v3 = directory;
		bool v4 = directory && sift_derived_dir_wants_v4(ledger, previous);

#ifdef SIFT_TESTING
		if (ledger->legacy == 20)
			directory = v3 = v4 = false;
		else if (ledger->legacy == 23)
			v4 = false;
		else if (ledger->legacy == 25)
			v4 = directory;
		else if (ledger->legacy != 0)
			v3 = v4 = false;
#endif

		const bool	has_diag = v3 && ledger->has_diag && sift_f24_ext_write_allowed();

		diff = retirement_diff(ledger, previous);
		BlockNumber blk = directory ?
			sift_derived_dir_write(index, ledger, previous, w.gen, guard, &blocks, &nblocks, below) :
			sift_f2_chain_write(index, &(SiftChainSpec) {Max(ledger->n, 1), LINK_CAP, alloc_page, &w, fill_page, &w});
		const bool	reuse_syn = ledger_payloads_identical(ledger, previous);
		const bool	is_scope = index->rd_rel->relam == sift_catalog()->scope_am;
		const bool	carry_syn = !reuse_syn && !is_scope && sift_preagg_cost_synopsis_may_carry(ledger, previous);
		SiftPreaggCostSynopsis synopsis;
		SiftScopePlanSynopsis scope_syn;
		bool		has_synopsis = false, has_scope_syn = false;

		if (!reuse_syn && !carry_syn)
		{
			if (is_scope) has_scope_syn = sift_scope_plan_synopsis_build(index, ledger, &scope_syn);
			else has_synopsis = sift_preagg_cost_synopsis_build(index, ledger, blk, w.gen,
					(v4 ? (SIFT_F23_DERIVED_DIR_V3 | SIFT_F25_DERIVED_EPOCH_TREE) : v3 ? SIFT_F23_DERIVED_DIR_V3 : directory ? SIFT_F21_PREAGG_GRANULE_DIR : 0) | (has_slices ? SIFT_F24_DERIVED_PAYLOAD_SLICES : 0), &synopsis);
		}
		SIFT_CRASH_POINT_IF(below != InvalidBlockNumber, f2_derived_tail_move_post_p1_pre_p2);
		publish = sift_manifest_publish_lock(index, LW_EXCLUSIVE);
		Buffer      buf = sift_col_meta_lock(index, BUFFER_LOCK_EXCLUSIVE);
		FullTransactionId horizon = ReadNextFullTransactionId();
		SiftXlog    x = sift_xlog_start(index);
		Page        page = sift_xlog_register(&x, buf, 0);
		SiftColMetaPageData *meta = SIFT_COL_META(page);

		if (reuse_syn || carry_syn)
		{
			const Size	base_end = sift_col_meta_base_size(meta);
			const Size	tlen = meta->common.struct_size > base_end ? meta->common.struct_size - base_end : 0;

			if (tlen > 0)
			{
				if (is_scope)
					has_scope_syn = sift_scope_plan_synopsis_decode(meta, (const char *) SiftPageGetData(page) + base_end, tlen, &scope_syn);
				else if ((has_synopsis = sift_preagg_cost_synopsis_decode(meta, (const char *) SiftPageGetData(page) + base_end, tlen, &synopsis)) && carry_syn)
					synopsis.hdr.link_hdr = ledger->header, synopsis.hdr.derived_link_gen = w.gen;
			}
		}

		const bool	was_f24 = meta->common.format_minor >= SIFT_F2_FMT_2_4;
		meta->common.compat_flags &= ~(SIFT_F21_PREAGG_GRANULE_DIR | SIFT_F23_DERIVED_DIR_V3 |
									   SIFT_F25_DERIVED_EPOCH_TREE |
									   SIFT_F21_PREAGG_GRANULE_RANGES | SIFT_F21_LOOKUP_REFS |
									   SIFT_F24_DERIVED_PAYLOAD_SLICES | SIFT_F24_CONTRIB_TREE |
									   SIFT_F24_DERIVED_DIAGNOSTICS | SIFT_F24_SCOPE_ABSORBED);
		if (v3)
		{
			meta->common.compat_flags |= SIFT_F23_DERIVED_DIR_V3, meta->common.format_minor = Max(meta->common.format_minor, SIFT_F2_FMT_2_3);
			if (v4)
				meta->common.compat_flags |= SIFT_F25_DERIVED_EPOCH_TREE, meta->common.format_minor = Max(meta->common.format_minor, sift_f25_write_allowed() ? SIFT_F2_FMT_2_5 : SIFT_F2_FMT_2_4);
			if (ledger->corr_ack_seq != 0 || ledger->next_slice_id != 0)
				meta->common.compat_flags |= SIFT_F24_LOGICAL_LINEAGE, meta->common.format_minor = Max(meta->common.format_minor, SIFT_F2_FMT_2_4);
			if (has_diag)
				meta->common.compat_flags |= SIFT_F24_DERIVED_DIAGNOSTICS, meta->common.format_minor = Max(meta->common.format_minor, SIFT_F2_FMT_2_4);
		}
		else if (directory) meta->common.compat_flags |= SIFT_F21_PREAGG_GRANULE_DIR;
		if (ledger->header.link_mode == SIFT_DERIVED_GRANULE_LINKS) meta->common.compat_flags |= SIFT_F21_PREAGG_GRANULE_RANGES;
		if (has_lookup_refs) meta->common.compat_flags |= SIFT_F21_LOOKUP_REFS;
		if (has_slices)
			meta->common.compat_flags |= SIFT_F24_DERIVED_PAYLOAD_SLICES, meta->common.format_minor = Max(meta->common.format_minor, SIFT_F2_FMT_2_4);
		if (sift_f25_write_allowed() && was_f24) meta->common.format_minor = Max(meta->common.format_minor, SIFT_F2_FMT_2_5);
		else if (sift_format_write_ceiling >= SIFT_F2_FMT_2_4 && sift_format_version >= SIFT_F2_FMT_2_4 && meta->common.format_minor >= SIFT_F2_FMT_2_1)
			meta->common.format_minor = Max(meta->common.format_minor, SIFT_F2_FMT_2_4);
		if (ledger_has_flag(ledger, SIFT_DERIVED_CONTRIB_NODE))
			meta->common.compat_flags |= SIFT_F24_CONTRIB_TREE, meta->common.format_minor = Max(meta->common.format_minor, SIFT_F2_FMT_2_4);
		meta->common.ro_compat_flags |= SIFT_ROCOMPAT_PREAGG_EXTREMA | (ledger->links_base_rows ? SIFT_ROCOMPAT_SCOPE_BASE_ROWS : 0);
		if (ledger->scope_absorbed)
			meta->common.compat_flags |= SIFT_F24_SCOPE_ABSORBED, meta->common.format_minor = Max(meta->common.format_minor, SIFT_F2_FMT_2_4);
		meta->derived_link_blk = blk;
		meta->nderived_links = ledger->n;
		meta->derived_link_gen = w.gen;
		meta->manifest_version++;
		meta->total_rows = ledger->header.total_linked_rows;
		meta->total_bytes = ledger->header.total_derived_bytes;
		if (is_scope)
			sift_scope_plan_synopsis_apply(page, &scope_syn, has_scope_syn);
		else
			sift_preagg_cost_synopsis_apply(page, &synopsis, has_synopsis);
		sift_xlog_done(&x);
		sift_meta_memo_inval(index);
		sift_manifest_publish_unlock(publish);
		publish.lock = NULL;
		sift_uncommitted_guard_disarm(guard);
		sift_uncommitted_guard_disarm(parts);
		if (previous != NULL && (previous->n != 0 || previous->nblocks != 0))
		{
			SiftBlockSort *sort = diff;

			diff = NULL;
#ifdef SIFT_TESTING
			sift_test_phase_wait(SIFT_TEST_PHASE_DERIVED_ROOT);
#endif
			sift_fsm_meta_pool_drain(index);
			retire_records(index, sort, previous, horizon, blocks, nblocks);
#ifdef SIFT_TESTING
			sift_test_phase_wait(SIFT_TEST_PHASE_DERIVED_RETIRED);
#endif
		}
	}
	PG_CATCH();
	{
		ErrorData  *err;

		sift_manifest_publish_unlock(publish);
		(void) sift_f2_track_metadata(old_track);
		MemoryContextSwitchTo(guard->cx);
		err = CopyErrorData();
		FlushErrorState();
		if (diff != NULL)
		{
			sift_bsort_end(diff);
			diff = NULL;
		}
		sift_uncommitted_guard_finish(guard, !guard->armed);
		sift_error_rethrow(err);
	}
	PG_END_TRY();
	(void) sift_f2_track_metadata(old_track);
	pfree(guard);
}

void
sift_derived_ledger_write(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, SiftUncommittedGuard *parts)
{
	sift_derived_ledger_write_below(index, ledger, previous, parts, InvalidBlockNumber);
}

static inline uint64
record_slack(const SiftDerivedRecord *r)
{
	return r->link.derived_gen != 0 && r->part.nbytes > 0 ?
		(uint64) (SIFT_PAYLOAD_PAGES(r->part.nbytes) * BLCKSZ - r->part.nbytes) : 0;
}

void
sift_derived_ledger_account_part(SiftDerivedLedger *ledger, const SiftDerivedRecord *r, bool add)
{
	const uint64 slack = ledger->has_diag ? record_slack(r) : 0;

	if (add)
	{
		ledger->header.total_derived_bytes += r->part.nbytes;
		ledger->total_slack_bytes += slack;
	}
	else
	{
		ledger->header.total_derived_bytes -= r->part.nbytes;
		ledger->total_slack_bytes -= slack;
	}
}

bool
sift_derived_track_payload_gen(SiftDerivedBuild *build, uint64 gen)
{
	MemoryContext old;
	bool		added;

	if (gen == 0 || build->ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS)
		return true;
	old = MemoryContextSwitchTo(build->guard.cx != NULL ? build->guard.cx : CurrentMemoryContext);
	if (build->seen_payloads == NULL)
	{
		build->seen_payloads = palloc_object(SiftU64Set);
		sift_u64set_init(build->seen_payloads, 16);
	}
	added = sift_u64set_add(build->seen_payloads, gen);
	MemoryContextSwitchTo(old);
	return added;
}

static void
append_record(SiftDerivedBuild *build, const SiftDerivedRecord *record, bool carried)
{
	SiftDerivedLedger *l = &build->ledger;
	const int max_records = MaxAllocSize / sizeof(*record);

	if (build->mem != NULL)
		(void) sift_mem_used(build->mem);
	if (l->n == max_records)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("too many derived parts for one index"),
				errhint("Use separate projection indexes on table partitions.")));
	if (l->output != NULL)
	{
		if (l->header.link_mode != SIFT_DERIVED_GRANULE_LINKS && l->output->last_gen == record->link.src_gen)
			l->header.link_mode = SIFT_DERIVED_MULTI_GEN;
		l->output->last_gen = record->link.src_gen;
		l->output->lookup_refs |= (record->link.flags & SIFT_DERIVED_LOOKUP_REFS) != 0;
		l->output->has_slices |= sift_derived_is_slice(record);
		l->output->has_contrib_nodes |= (record->link.flags & SIFT_DERIVED_CONTRIB_NODE) != 0;
		sift_derived_output_put(l->output, record);
	}
	else
	{
		if (l->n == build->capacity)
		{
			MemoryContext old = MemoryContextSwitchTo(build->guard.cx);

			const int capacity = Min(Max(build->capacity * 2, 16), max_records);
			/* check-memory: allow the records for a snapshot of the compressed base parts */
			l->records = l->records != NULL ? repalloc_array(l->records, SiftDerivedRecord, capacity) :
				palloc_array(SiftDerivedRecord, capacity);
			build->capacity = capacity;
			MemoryContextSwitchTo(old);
		}
		if (l->header.link_mode != SIFT_DERIVED_GRANULE_LINKS && l->n > 0 && l->records[l->n - 1].link.src_gen == record->link.src_gen)
			l->header.link_mode = SIFT_DERIVED_MULTI_GEN;
		l->records[l->n] = *record;
	}
	l->n++;
	if (!l->links_base_rows && !sift_derived_is_synthetic_gen(record->link.src_gen) && !(record->link.flags & SIFT_DERIVED_RETAINED))
		l->header.total_linked_rows += record->part.nrows;
	else if (record->link.src_gen == SIFT_DERIVED_GLOBAL_GEN)
		for (int i = 0; i < lengthof(l->header.global_derived_bytes); i++)
			l->header.global_derived_bytes[i] = record->part.nbytes >> (8 * i);
	{
		const bool	unique_payload = sift_derived_track_payload_gen(build, record->link.derived_gen);

		l->has_diag = true;
		if (unique_payload)
			sift_derived_ledger_account_part(l, record, true);
		if (!carried && unique_payload && record->link.derived_gen != 0)
			build->source_written_bytes += record->part.nbytes;
	}
}

void sift_derived_append(SiftDerivedBuild *build, const SiftDerivedRecord *record) { append_record(build, record, false); }
void sift_derived_append_carried(SiftDerivedBuild *build, const SiftDerivedRecord *record) { append_record(build, record, true); }

bool
sift_derived_same_records(const SiftDerivedLedger *a, const SiftDerivedLedger *b)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, derived_same_records_visits, count));
	SiftDerivedRecord x, y;

	if (a->n != b->n)
		return false;
	if (a->output != NULL && a->output->records != NULL)
		sift_spool_rewind(a->output->records);
	for (int i = 0; i < a->n; i++)
		if (memcmp(sift_derived_get(a, i, &x), sift_derived_get(b, i, &y), sizeof(x)) != 0)
			return false;
	return true;
}

bool
sift_derived_cursor_before(const SiftDerivedResumeCursor *cursor, uint64 src_gen)
{
	return cursor->src_gen != 0 &&
		(src_gen < cursor->src_gen || (src_gen == cursor->src_gen && cursor->granule == 0));
}

bool
sift_derived_copy_granule_prefix(Relation index, const SiftDerivedOps *ops, const SiftDerivedSourcePart *s,
								 const SiftDerivedLedger *previous, uint32 limit, SiftDerivedBuild *build, bool *stale)
{
	sift_phase_visit(sift_resource_id(col_derived_fair_cursor, derived_copy_granule_prefix_visits, count));
	SiftDerivedRangeIter scan, it;
	uint32		covered = 0;

	*stale = false;
	sift_derived_range_iter_init(&scan, previous, s->part.part_gen);
	it = scan;
	while (covered < limit && sift_derived_range_iter_next(&scan))
	{
		const uint32 end = sift_derived_range_end(scan.range);

		if (scan.range.logical_start != covered ||
			(end > limit && !sift_derived_range_slice(&scan.record, covered, limit - covered, false)))
			return false;
		covered = Min(end, limit);
	}
	if (covered != limit)
		return false;
	covered = 0;
	while (covered < limit && sift_derived_range_iter_next(&it))
	{
		const uint32 end = sift_derived_range_end(it.range);

		if (end > limit)
			(void) sift_derived_range_slice(&it.record, covered, limit - covered, true);
		if (!ops->reuse_part(index, s, &it.record) ||
			(ops->check_source != NULL && !ops->check_source(index, NULL, &it.record, previous->verdict)))
			*stale = true;
		sift_derived_append_carried(build, &it.record);
		covered = Min(end, limit);
	}
	return true;
}

void
sift_derived_copy_granule_suffix(const SiftDerivedLedger *previous, uint64 src_gen, uint32 from, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_derived_fair_cursor, derived_copy_granule_suffix_visits, count));
	SiftDerivedRangeIter it;
	uint32		next_g = from;

	sift_derived_range_iter_init(&it, previous, src_gen);
	while (sift_derived_range_iter_next(&it))
	{
		const uint32 end = sift_derived_range_end(it.range);

		if (end <= next_g) continue;
		if (it.range.logical_start > next_g ||
			(it.range.logical_start < next_g && !sift_derived_range_slice(&it.record, next_g, end - next_g, true)))
			break;
		sift_derived_append_carried(build, &it.record);
		next_g = end;
	}
}

void
sift_derived_carry_records(const SiftDerivedLedger *previous, const SiftDerivedSourcePart *s,
						   int *pos, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_derived_fair_cursor, derived_carry_records_visits, count));
	SiftDerivedRecord item;

	while (sift_derived_next_record(previous, s->part.part_gen, pos, &item))
		sift_derived_append_carried(build, &item);
	if (s->reuse)
		sift_derived_progress_carried(build, s->part.nrows);
}

void
sift_derived_finish_source(const SiftDerivedOps *ops, const SiftDerivedSourcePart *s,
						   const SiftDerivedLedger *previous, const SiftDerivedRecord *old,
						   SiftDerivedBuild *build, uint64 before_bytes, uint64 before_scanned,
						   bool merged, SiftDerivedResumeCursor *next_cursor, bool *yielded, bool *more)
{
	const uint64 delta_bytes = build->ledger.header.total_derived_bytes - before_bytes;
	const uint64 delta_written = build->source_written_bytes;

	build->source_written_bytes = 0;
	if (merged)
	{
		SIFT_PREAGG_STAT_ADD(summary_only_compaction_merges, ops->kind == SIFT_AM_PREAGG);
		SIFT_PREAGG_STAT_ADD(summary_granules_reused, ops->kind == SIFT_AM_PREAGG ? s->part.ngranules : 0);
		build->scanned_bytes += delta_bytes;
	}
	else
		build->scanned_bytes += ops->kind != SIFT_AM_PREAGG ? s->part.nbytes :
			(build->scanned_bytes == before_scanned && delta_written > 0 ? delta_written : 0);
	if (merged && (build->ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS || delta_written == 0))
		build->reused_batches++;
	else
	{
		build->rebuilt_batches++;
		build->written_bytes += delta_written;
	}
	if (build->yielded)
	{
		if (old != NULL)
			sift_derived_copy_granule_suffix(previous, s->part.part_gen, build->yield_granule, build);
		*next_cursor = (SiftDerivedResumeCursor) {.src_gen = s->part.part_gen, .granule = build->yield_granule};
		build->yielded = false;
		build->yield_granule = 0;
		*yielded = true;
		*more = true;
	}
	else
	{
		*next_cursor = (SiftDerivedResumeCursor) {.src_gen = s->part.part_gen, .granule = 0};
		*yielded |= sift_derived_budget_hit(build);
	}
}

int
sift_derived_epoch_cmp(const void *a, const void *b)
{
	const SiftDerivedEpoch *x = a, *y = b;
	return x->part_id != y->part_id ? (x->part_id < y->part_id ? -1 : 1) : (x->src_gen > y->src_gen) - (x->src_gen < y->src_gen);
}

SiftDerivedEpoch
sift_derived_epoch_of(uint32 part_id, const SiftPartDesc *part)
{
	return (SiftDerivedEpoch) {
		.src_gen = part->part_gen,.dv_gen = BlockNumberIsValid(part->dv_blk) ? part->dv_gen : 0,
		.ndead = part->ndead,.part_id = part_id,.settled = (part->flags & SIFT_PART_FLAG_DV_SETTLED) != 0};
}

void
sift_derived_epoch_add(SiftDerivedLedger *ledger, uint32 part_id, const SiftPartDesc *part)
{
	ledger->has_dv |= BlockNumberIsValid(part->dv_blk);
	ledger->epochs[ledger->validated.count++] = sift_derived_epoch_of(part_id, part);
}

static void
merge_settled_epochs(SiftDerivedLedger *next, const SiftDerivedLedger *previous, SiftDerivedEpoch *settled, uint32 nsettled)
{
	sift_phase_visit(sift_resource_id(col_derived_locality, merge_settled_epochs_visits, count));
	const uint32 nprev = previous->validated.count;
	uint32		i = 0, j = 0, n = 0;
	SiftDerivedEpoch *out = palloc_array(SiftDerivedEpoch, nprev + nsettled);

	qsort(settled, nsettled, sizeof(*settled), sift_derived_epoch_cmp);
	while (i < nprev || j < nsettled)
	{
		const int	cmp = i == nprev ? 1 : j == nsettled ? -1 : sift_derived_epoch_cmp(&previous->epochs[i], &settled[j]);

		i += cmp <= 0;
		out[n++] = cmp < 0 ? previous->epochs[i - 1] : settled[j++];
		next->has_dv |= out[n - 1].dv_gen != 0;
	}
	next->epochs = out;
	next->validated.count = n;
}

void
sift_derived_preserve_validated(SiftDerivedLedger *next, const SiftDerivedLedger *previous, bool same,
								SiftDerivedEpoch *settled, uint32 nsettled)
{
	if (next->header.synced_base_manifest_version && next->header.derived_state == SIFT_DERIVED_READY)
		return;
	if (same && next->header.derived_state == SIFT_DERIVED_READY && previous->v3 &&
		previous->validated.version != 0 && next->resume.src_gen != 0)
	{
		next->validated = previous->validated;
		next->has_dv = previous->has_dv;
		next->epochs = previous->epochs;
		if (nsettled > 0)
			merge_settled_epochs(next, previous, settled, nsettled);
	}
	else
	{
		next->validated = (SiftDerivedWatermark) {0};
		next->epochs = NULL;
		next->has_dv = false;
	}
}
