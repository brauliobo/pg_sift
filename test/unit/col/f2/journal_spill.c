/*
 * test/unit/col/f2/journal_spill.c - 506-row pair-journal overflow (col/f2/journal.c):
 * spilling across SIFT_KJ_SLOTS instead of wiping a single 8 KiB slot page at record 507,
 * on-the-fly reclamation of aborted records without advancing trim, oldest-victim eviction
 * past 16 * 506 live records, and sift_f2_journal_trim across spilled slots.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "col/f2/journal.c"

void
sift_derived_queue_change(Relation base, SiftBaseChange change, SubTransactionId sub, uint64 rows, bool journal)
{
	if (!journal || sub != TopSubTransactionId || change != SIFT_BASE_L0_ROWS || rows)
		abort();
}

SubTransactionId
GetCurrentSubTransactionId(void)
{
	return TopSubTransactionId;
}

sigjmp_buf *PG_exception_stack;
ErrorContextCallback *error_context_stack;
char	   *BufferBlocks;
Block	   *LocalBufferBlockPointers;

#define NBLKS (1 + SIFT_KJ_SLOTS)

static char		mock_pages[NBLKS][BLCKSZ] __attribute__((aligned(8)));
static char		mock_xlog_copy[MAX_GENERIC_XLOG_PAGES][BLCKSZ] __attribute__((aligned(8)));
static Buffer	mock_xlog_bufs[MAX_GENERIC_XLOG_PAGES];
static int		mock_xlog_n;
static int		mock_xlog_starts;
static bool		mock_locked[NBLKS];
static TransactionId mock_next_xid = 1000;
static TransactionId mock_aborted_xids[64];
static int		mock_naborted = 0;

static RelationData mock_rel = {0};
static FormData_pg_class mock_pgc = {.relname = {"mock_jrnl"}};
static SiftColRel mock_col_rel;

SiftColRel *
sift_col_rel(Relation index)
{
	return &mock_col_rel;
}

static void
mock_reset(uint64 lineage)
{
	SiftKeyJrnlHeader *h;

	BufferBlocks = (char *) mock_pages;
	memset(mock_pages, 0, sizeof(mock_pages));
	memset(mock_locked, 0, sizeof(mock_locked));
	mock_xlog_n = 0;
	mock_naborted = 0;
	mock_next_xid = 1000;
	mock_rel.rd_id = 100;
	mock_rel.rd_rel = &mock_pgc;
	memset(&mock_col_rel, 0, sizeof(mock_col_rel));
	held.recs = NULL;
	held.n = held.cap = held.flushed = 0;
	held.flushing = false;

	sift_page_init(mock_pages[0], SIFT_PT_KEYJRNL, 0);
	h = JH(mock_pages[0]);
	h->magic = SIFT_KJ_MAGIC;
	h->version = SIFT_KJ_VERSION;
	h->nslots = SIFT_KJ_SLOTS;
	h->trim = 100;
	h->lineage = lineage;
	for (int s = 0; s < SIFT_KJ_SLOTS; s++)
	{
		h->slot_blk[s] = (BlockNumber) (s + 1);
		sift_page_init(mock_pages[s + 1], SIFT_PT_KEYJRNL, 0);
		JP(mock_pages[s + 1])->magic = SIFT_KJ_MAGIC;
		JP(mock_pages[s + 1])->version = SIFT_KJ_VERSION;
		JP(mock_pages[s + 1])->lineage = lineage;
		slot_seal(mock_pages[s + 1]);
	}
	header_seal(mock_pages[0]);
}

void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

SiftColMetaPageData
sift_col_meta_read(Relation r)
{
	return (SiftColMetaPageData) {.jrnl_blk = 0};
}

Relation
try_index_open(Oid relationId, LOCKMODE lockmode)
{
	return &mock_rel;
}

void
index_close(Relation relation, LOCKMODE lockmode)
{
}

bool
sift_quarantine_skips(Relation index, SiftQuarSkip kind)
{
	return false;
}

Buffer
sift_blk_read(Relation rel, BlockNumber blk, int lockmode)
{
	SIFT_CHECKF(blk < NBLKS, "sift_blk_read oob %u", blk);
	if (blk > 0)
		for (int i = 1; i < NBLKS; i++)
			SIFT_CHECKF(!mock_locked[i], "holding two slot buffers %d and %u", i, blk);
	mock_locked[blk] = true;
	return (Buffer) (blk + 1);
}

void
UnlockReleaseBuffer(Buffer buffer)
{
	int			idx = (int) buffer - 1;

	SIFT_CHECKF(idx >= 0 && idx < NBLKS, "UnlockReleaseBuffer oob %d", idx);
	SIFT_CHECKF(mock_locked[idx], "double unlock %d", idx);
	mock_locked[idx] = false;
}

GenericXLogState *
GenericXLogStart(Relation relation)
{
	mock_xlog_starts++;
	mock_xlog_n = 0;
	return (GenericXLogState *) (uintptr_t) 1;
}

Page
GenericXLogRegisterBuffer(GenericXLogState *state, Buffer buffer, int flags)
{
	int			i = mock_xlog_n++;

	SIFT_CHECKF(i < MAX_GENERIC_XLOG_PAGES, "too many xlog buffers");
	mock_xlog_bufs[i] = buffer;
	memcpy(mock_xlog_copy[i], BufferGetPage(buffer), BLCKSZ);
	return mock_xlog_copy[i];
}

XLogRecPtr
GenericXLogFinish(GenericXLogState *state)
{
	for (int i = 0; i < mock_xlog_n; i++)
		memcpy(BufferGetPage(mock_xlog_bufs[i]), mock_xlog_copy[i], BLCKSZ);
	mock_xlog_n = 0;
	return 1;
}

void
GenericXLogAbort(GenericXLogState *state)
{
	mock_xlog_n = 0;
}

void
sift_xlog_done(SiftXlog *x)
{
	sift_xlog_finish(x);
	for (int i = 0; i < x->n; i++)
		UnlockReleaseBuffer(x->buf[i]);
	x->n = 0;
}

bool
TransactionIdPrecedes(TransactionId id1, TransactionId id2)
{
	return (int32) (id1 - id2) < 0;
}

bool
TransactionIdFollows(TransactionId id1, TransactionId id2)
{
	return (int32) (id1 - id2) > 0;
}

bool
TransactionIdDidCommit(TransactionId xid)
{
	return !TransactionIdDidAbort(xid);
}

bool
TransactionIdIsCurrentTransactionId(TransactionId xid)
{
	return false;
}

BlockNumber
BufferGetBlockNumber(Buffer buffer)
{
	return (BlockNumber) (buffer - 1);
}

bool
RecoveryInProgress(void)
{
	return false;
}

FullTransactionId
ReadNextFullTransactionId(void)
{
	return FullTransactionIdFromEpochAndXid(0, mock_next_xid);
}

TransactionId
GetTopTransactionIdIfAny(void)
{
	return InvalidTransactionId;
}

bool
TransactionIdDidAbort(TransactionId xid)
{
	for (int i = 0; i < mock_naborted; i++)
		if (mock_aborted_xids[i] == xid)
			return true;
	return false;
}

bool
TransactionIdIsInProgress(TransactionId xid)
{
	return false;
}

void
sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id)
{
}

bool
sift_page_sum_ok(const Page page)
{
	return true;
}

void
sift_page_seal(Page page)
{
}

void
sift_page_init(Page page, SiftPageType kind, uint64 gen)
{
	PageHeader	ph = (PageHeader) page;

	memset(page, 0, BLCKSZ);
	ph->pd_lower = SizeOfPageHeaderData;
	ph->pd_upper = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	ph->pd_special = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	ph->pd_pagesize_version = (uint16) (BLCKSZ | PG_PAGE_LAYOUT_VERSION);
	((SiftPageOpaque) PageGetSpecialPointer(page))->type = kind;
	((SiftPageOpaque) PageGetSpecialPointer(page))->gen = gen;
}

static void
push_batch(TransactionId xid, int64 key_base, int count)
{
	uint32		slot = xid % SIFT_KJ_SLOTS;

	held.recs = palloc(sizeof(Held) * count);
	held.n = held.cap = count;
	for (int i = 0; i < count; i++)
		held.recs[i] = (Held) {
			.index = 100,.slot = slot,.xid = xid,.kind = SIFT_KJ_CHG,
			.key = key_base + i,.edit_flags = SIFT_KJ_FL_BEFORE,
			.operation = SIFT_KJ_OP_UPDATE,.domain = SIFT_KJ_DOM_ENTITY
		};
	sift_f2_journal_flush();
	pfree(held.recs);
	held.recs = NULL;
	held.n = held.cap = 0;
}

static void
collect_all_keys(const SiftKeyJrnlHeader *h, TransactionId xmin, KeyList *l)
{
	memset(l, 0, sizeof(*l));
	l->limit = 100000;
	walk(&mock_rel, h, xmin, true, collect_keys, l);
	if (l->n > 1)
		keys_unique(l);
}

static void
test_600_row_single_txn(void)
{
	SiftKeyJrnlHeader h;
	KeyList		l;
	TransactionId trim;

	mock_reset(77);
	push_batch(500, 1, 600);
	SIFT_CHECKF(sift_f2_journal_read_header(&mock_rel, &h), "header readable");
	trim = journal_trim(&mock_rel, &h);
	SIFT_CHECKF(!trimmed(trim, 500), "600-row single txn must NOT trim stamp xmin=500 (trim=%u)", trim);
	collect_all_keys(&h, 500, &l);
	SIFT_CHECKF(l.n == 600, "600-row single txn kept all 600 keys (got %u)", l.n);
	if (l.keys != NULL)
		pfree(l.keys);
}

static void
test_multi_slot_capacity_and_abort_reclaim(void)
{
	SiftKeyJrnlHeader h;
	KeyList		l;
	TransactionId trim;

	mock_reset(88);
	/* Fill 15 slots with aborted xid 400 (7,500 records) */
	push_batch(400, 10000, 7500);
	mock_aborted_xids[mock_naborted++] = 400;
	/* Now write 2,000 committed records under xid 501 — must reclaim aborted slots without advancing trim */
	push_batch(501, 1, 2000);
	SIFT_CHECKF(sift_f2_journal_read_header(&mock_rel, &h), "header readable");
	trim = journal_trim(&mock_rel, &h);
	SIFT_CHECKF(!trimmed(trim, 450), "reclaiming aborted records must NOT raise trim past 450 (trim=%u)", trim);
	collect_all_keys(&h, 450, &l);
	SIFT_CHECKF(l.n == 2000, "all 2000 committed keys preserved after abort reclaim (got %u)", l.n);
	if (l.keys != NULL)
		pfree(l.keys);

	/* Trim explicitly cleans remaining aborted records across all slots */
	sift_f2_journal_trim(&mock_rel);
	{
		uint64		total_rec = 0;

		for (int s = 0; s < SIFT_KJ_SLOTS; s++)
		{
			SiftKeyJrnlPage *jp = sift_f2_journal_read_slot(&mock_rel, &h, s);

			if (jp != NULL)
			{
				total_rec += jp->nrec;
				pfree(jp);
			}
		}
		SIFT_CHECKF(total_rec == 2000, "sift_f2_journal_trim leaves only 2000 committed records (got %llu)", (unsigned long long) total_rec);
	}
}

static void
test_true_overflow_evicts_oldest(void)
{
	SiftKeyJrnlHeader h;
	TransactionId trim;

	mock_reset(99);
	/* Fill all 16 slots with committed xids 200..215 (506 each = 8096 total) */
	for (int s = 0; s < SIFT_KJ_SLOTS; s++)
		push_batch((TransactionId) (200 + s), (int64) s * 1000, SIFT_KJ_CAP);
	SIFT_CHECKF(sift_f2_journal_read_header(&mock_rel, &h), "header readable");
	trim = journal_trim(&mock_rel, &h);
	SIFT_CHECKF(!trimmed(trim, 200), "exact 16*506 full capacity does not trim (trim=%u)", trim);

	/* Writing 10 more records at xid 300 must evict oldest slot (xid 200), so trim becomes 201 (still vouching for 201+!) */
	push_batch(300, 90000, 10);
	trim = journal_trim(&mock_rel, &h);
	SIFT_CHECKF(trimmed(trim, 200), "evicted oldest xid 200 must be trimmed (trim=%u)", trim);
	SIFT_CHECKF(!trimmed(trim, 201), "newer xid 201 must still NOT be trimmed (trim=%u)", trim);
}

static void
test_xid_wraparound_horizon(void)
{
	SiftKeyJrnlHeader h;

	for (uint32 off = 0; off < 4; off++)
	{
		TransactionId hzn;

		mock_reset(110 + off);
		mock_next_xid = (TransactionId) (SIFT_KJ_AGE_MAX + off);
		hzn = age_horizon();
		SIFT_CHECKF(TransactionIdIsNormal(hzn), "age_horizon must be normal for next=%u (got %u)", mock_next_xid, hzn);
		if (off < 3)
			SIFT_CHECKF(hzn == MaxTransactionId, "age_horizon clamps non-normal %u to MaxTransactionId (got %u)", off, hzn);
		else
			SIFT_CHECKF(hzn == FirstNormalTransactionId, "age_horizon at SIFT_KJ_AGE_MAX+3 is FirstNormalTransactionId (got %u)", hzn);

		/* Pass-2 compaction of aged records near XID wraparound must produce a normal trim */
		for (int s = 0; s < SIFT_KJ_SLOTS; s++)
			push_batch((TransactionId) (MaxTransactionId - 100 - s), (int64) s * 1000, SIFT_KJ_CAP);
		push_batch(mock_next_xid, 500000, 10);
		SIFT_CHECKF(sift_f2_journal_read_header(&mock_rel, &h), "header readable near wraparound");
		SIFT_CHECKF(TransactionIdIsNormal(journal_trim(&mock_rel, &h)), "journal_trim stays normal near wraparound (got %u)", journal_trim(&mock_rel, &h));
	}
}

static void
test_slot_upgrade(void)
{
	SiftKeyJrnlHeader h;
	Page		page;
	SiftKeyJrnlPage *jp;

	mock_reset(99);
	page = mock_pages[1];
	jp = JP(page);
	jp->version = SIFT_KJ_VERSION;
	jp->nrec = 1;
	jp->rec[0] = (SiftKeyJrnlRec) {.key = 5,.xid = 160,.kind = SIFT_KJ_CHG};
	SiftPageSetUsed(page, offsetof(SiftKeyJrnlPage, rec) + sizeof(SiftKeyJrnlRec));
	sift_page_seal(page);
	SIFT_CHECK(sift_f2_journal_read_header(&mock_rel, &h));
	SIFT_CHECK(slot_stats(page).attrs == UINT64_MAX);
	SiftKeyJrnlPage *copy = sift_f2_journal_read_slot(&mock_rel, &h, 0);

	SIFT_CHECK(copy->rec[0].key == 5);
	pfree(copy);
	push_batch(176, 6, 1);
	SIFT_CHECK(jp->nrec == 2 && (jp->version & SIFT_KJ_SUMMARY));
	SIFT_CHECK(slot_stats(page).min_xid == 160 && slot_stats(page).max_xid == 176);
	SIFT_CHECK(slot_stats(page).attrs == UINT64_MAX);
	SIFT_CHECK(!(jp->version & SIFT_KJ_CLEAN));
	(void) sift_f2_journal_trim(&mock_rel);
	SIFT_CHECK(jp->version & SIFT_KJ_CLEAN);
	mock_xlog_starts = 0;
	SIFT_CHECK(!sift_f2_journal_trim(&mock_rel));
	SIFT_CHECK(mock_xlog_starts == 0);
	jp->version = SIFT_KJ_VERSION;
	jp->nrec = SIFT_KJ_LEGACY_CAP;
	for (int i = 0; i < jp->nrec; i++)
		jp->rec[i] = (SiftKeyJrnlRec) {.key = i,.xid = 160,.kind = SIFT_KJ_CHG};
	SiftPageSetUsed(page, offsetof(SiftKeyJrnlPage, rec) + jp->nrec * sizeof(SiftKeyJrnlRec));
	sift_page_seal(page);
	copy = sift_f2_journal_read_slot(&mock_rel, &h, 0);
	SIFT_CHECK(copy->nrec == SIFT_KJ_LEGACY_CAP && copy->rec[copy->nrec - 1].key == copy->nrec - 1);
	pfree(copy);
	SIFT_CHECK(!sift_f2_journal_trim(&mock_rel));
	SIFT_CHECK(jp->version == SIFT_KJ_VERSION && jp->nrec == SIFT_KJ_LEGACY_CAP);
	push_batch(192, 7, 1);
	SIFT_CHECK(JP(mock_pages[2])->nrec == 1 && JP(mock_pages[2])->rec[0].key == 7);
}

static void
test_slot_attributes(void)
{
	Held		changes[] = {
		{.index = 100,.xid = 160,.kind = SIFT_KJ_ADD,.after_key = 1,.edit_flags = SIFT_KJ_FL_AFTER,.operation = SIFT_KJ_OP_INSERT,.domain = SIFT_KJ_DOM_UNKEYED,.tid = 42,.attrs = UINT64_MAX},
		{.index = 100,.xid = 160,.kind = SIFT_KJ_CHG,.key = 7,.edit_flags = SIFT_KJ_FL_BEFORE,.operation = SIFT_KJ_OP_UPDATE,.domain = SIFT_KJ_DOM_ENTITY,.tid = 42,.attrs = sift_journal_attr(2)},
		{.index = 100,.xid = 160,.kind = SIFT_KJ_CHG,.key = 7,.edit_flags = SIFT_KJ_FL_BEFORE,.operation = SIFT_KJ_OP_UPDATE,.domain = SIFT_KJ_DOM_ENTITY,.tid = 43,.attrs = sift_journal_attr(3)}
	};

	mock_reset(100);
	held.recs = changes;
	held.n = held.cap = lengthof(changes);
	sift_f2_journal_flush();
	SiftKeyJrnlSummary stats = slot_stats(mock_pages[1]);

	SIFT_CHECK(JP(mock_pages[1])->nrec == 1 && JP(mock_pages[1])->rec[0].key == 7);
	SIFT_CHECK(stats.attrs == (sift_journal_attr(2) | sift_journal_attr(3)));
	SIFT_CHECK((stats.attrs & sift_journal_attr(1)) == 0 && stats.min_xid == 160 && stats.max_xid == 160);
	push_batch(160, 7, 1);
	SIFT_CHECK(JP(mock_pages[1])->nrec == 1);
}

int
main(void)
{
	test_slot_attributes();
	test_slot_upgrade();
	test_600_row_single_txn();
	test_multi_slot_capacity_and_abort_reclaim();
	test_true_overflow_evicts_oldest();
	test_xid_wraparound_horizon();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
extern void pgshim_unreached(const char *what) __attribute__((noreturn));
List * sift_col_hear_find(Relation index, bool row) { pgshim_unreached("sift_col_hear_find"); }
void sift_col_hear_read(Oid heapoid, Relation index, List *trigs, Hear h[2]) { pgshim_unreached("sift_col_hear_read"); }
const char * sift_col_track_deaf(Relation heap) { pgshim_unreached("sift_col_track_deaf"); }
bool sift_col_track_on(Relation index) { pgshim_unreached("sift_col_track_on"); }
Datum sift_conn_fill_none(Relation index, FunctionCallInfo fcinfo) { pgshim_unreached("sift_conn_fill_none"); }
void sift_f2_connect_alter(Relation heap, Relation index) { pgshim_unreached("sift_f2_connect_alter"); }
SiftJournalIdentity sift_f2_journal_resolve(Relation heap, Relation index, AttrNumber referenced_key, bool inspect_header) { pgshim_unreached("sift_f2_journal_resolve"); }
void sift_ring_test_note(const char *site, uint32_t at) { pgshim_unreached("sift_ring_test_note"); }
