/*
 * col/f2/journal.c - the key journal of a parent index of format major 2 (col/f2/journal.h): the pages, what a transaction appends to them, and the verdicts a reader gets of a stamp.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "access/htup_details.h"
#include "access/table.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "catalog/pg_type_d.h"
#include "commands/trigger.h"
#include "funcapi.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"
#include "storage/sinval.h"
#include "utils/inval.h"
#include "utils/datum.h"

#include "col/am.h"
#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "col/f2/connect.h"
#include "col/f2/journal.h"
#include "col/track_hear.h"
#include "core/catmemo.h"
#include "core/cmp.h"
#include "core/dispatch.h"
#include "core/derived.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/meta.h"
#include "core/page_io.h"
#include "core/quarantine/quarantine.h"
#include "core/steps.h"

#define KJ_HOLD_MAX		65536

#include "col/f2/journal_int.h"

/* The page of the journal, locked and checked (the header and the pages of records have the magic, the checksum and the type) */
Buffer
sift_f2_journal_lock_page(Relation index, BlockNumber blk, int lockmode)
{
	Buffer		buf = sift_blk_read(index, blk, lockmode);
	Page		page = BufferGetPage(buf);
	uint16		ver = JH(page)->version & SIFT_KJ_VER_MASK;

	sift_page_expect(index, page, blk, SIFT_PT_KEYJRNL, KJ_GEN, 0);
	if (JH(page)->magic != SIFT_KJ_MAGIC || (ver != SIFT_KJ_VERSION_LEGACY && ver != SIFT_KJ_VERSION_V2) || !sift_page_sum_ok(page))
		SIFT_CORRUPT(index, "Block %u: the key journal page is damaged.", blk);
	if (!(JH(page)->nslots == SIFT_KJ_SLOTS && SiftPageGetUsed(page) == sizeof(SiftKeyJrnlHeader)) && !slot_valid(page))
		SIFT_CORRUPT(index, "Block %u: invalid key journal slot length.", blk);
	return buf;
}

BlockNumber
sift_f2_journal_anchor(Relation index)
{
	return sift_col_meta_read(index).jrnl_blk;
}

bool
sift_f2_journal_read_header(Relation index, SiftKeyJrnlHeader *out)
{
	BlockNumber blk = sift_f2_journal_anchor(index);
	Buffer		buf;

	if (blk == InvalidBlockNumber)
		return false;
	buf = sift_f2_journal_lock_page(index, blk, BUFFER_LOCK_SHARE);
	*out = *JH(BufferGetPage(buf));
	UnlockReleaseBuffer(buf);
	if (out->nslots != SIFT_KJ_SLOTS || out->lineage == 0)
		SIFT_CORRUPT(index, "Block %u: the key journal header names %u record pages.", blk, out->nslots);
	return true;
}

static bool
trimmed(TransactionId trim, TransactionId xmin)
{
	return TransactionIdIsNormal(trim) && TransactionIdPrecedes(xmin, trim);
}

/* The records of a page of this lineage that a reader from xmin needs, as a copy; NULL for a page of another lineage, an empty one or one
 * whose records all precede xmin. With was_trimmed, a page trimmed past xmin is not copied and sets *was_trimmed. */
static SiftKeyJrnlPage *
read_slot_since(Relation index, const SiftKeyJrnlHeader *h, int slot, TransactionId xmin,
				bool *was_trimmed, SiftJrnlSummaryCache *acc, bool *acc_exact)
{
	Buffer		buf = sift_f2_journal_lock_page(index, h->slot_blk[slot], BUFFER_LOCK_SHARE);
	Page		page = BufferGetPage(buf);
	const SiftKeyJrnlPage *jp = JP(page);
	const uint16 max_nrec = slot_max_nrec(jp);
	SiftKeyJrnlPage *copy = NULL;

	if (jp->nrec > max_nrec)
		SIFT_CORRUPT(index, "Block %u: the key journal page holds %u records.", h->slot_blk[slot], jp->nrec);
	if (jp->lineage == h->lineage)
	{
		if (acc != NULL)
			acc->max_trim = later(acc->max_trim, jp->trim);
		if (was_trimmed != NULL && TransactionIdIsNormal(xmin) && trimmed(jp->trim, xmin))
			*was_trimmed = true;
		else if (jp->nrec > 0)
		{
			const SiftKeyJrnlSummary stats = slot_stats(page);

			if (acc != NULL)
			{
				acc->attrs |= stats.attrs;
				if (!TransactionIdIsNormal(stats.max_xid))
					*acc_exact = false;
				else
					acc->max_xid = later(acc->max_xid, stats.max_xid);
			}
			if (!TransactionIdIsNormal(xmin) || !TransactionIdIsNormal(stats.max_xid) || !TransactionIdPrecedes(stats.max_xid, xmin))
			{
				Size		len = offsetof(SiftKeyJrnlPage, rec) + jp->nrec * slot_rec_size(jp);

				copy = memcpy(palloc(len), jp, len);
			}
		}
	}
	UnlockReleaseBuffer(buf);
	return copy;
}

/* The records of a page of this lineage, as a copy; NULL for a page of another one or an empty one */
SiftKeyJrnlPage *
sift_f2_journal_read_slot(Relation index, const SiftKeyJrnlHeader *h, int slot)
{
	return read_slot_since(index, h, slot, InvalidTransactionId, NULL, NULL, NULL);
}

/* The first transaction id the records are complete from: the header's, or a later one a full page was emptied at */
static TransactionId
journal_trim(Relation index, const SiftKeyJrnlHeader *h)
{
	TransactionId trim = h->trim;

	for (int s = 0; (h->flags & SIFT_KJ_HDR_EMPTY) == 0 && s < SIFT_KJ_SLOTS; s++)
	{
		Buffer		buf = sift_f2_journal_lock_page(index, h->slot_blk[s], BUFFER_LOCK_SHARE);
		const SiftKeyJrnlPage *jp = JP(BufferGetPage(buf));

		if (jp->lineage == h->lineage)
			trim = later(trim, jp->trim);
		UnlockReleaseBuffer(buf);
	}
	return trim;
}

/* ---- the catalog state of the triggers ---- */

#define TRACK_MEMO_N 8
static struct TrackMemo
{
	Oid			heap;
	Oid			index;
	AttrNumber	key_att;
	uint64		gen;
	bool		trackable;
	bool		ok[2];
	uint32		witness[2];
} track_memo[TRACK_MEMO_N];
static SiftCatMemo track_memo_ring;

static bool
trackable(Relation heap, Relation index, AttrNumber key_att)
{
	return sift_f2_journal_resolve(heap, index, key_att, true).status == SIFT_JID_OK && sift_col_track_deaf(heap) == NULL;
}

/* The table can be tracked and the triggers are as the option made them: asked of the catalogs once for each catalog state (core/catmemo.h) */
static bool
track_state(Relation heap, Relation index, AttrNumber key_att, bool ok[2], uint32 witness[2])
{
	const uint64 gen = sift_catmemo_begin(&track_memo_ring);
	struct TrackMemo m = {RelationGetRelid(heap), RelationGetRelid(index), key_att, gen};
	Hear		h[2];

	for (int i = 0; i < TRACK_MEMO_N; i++)
		if (track_memo[i].heap == m.heap && track_memo[i].index == m.index &&
			track_memo[i].key_att == m.key_att && track_memo[i].gen == m.gen)
		{
			memcpy(ok, track_memo[i].ok, sizeof(m.ok));
			memcpy(witness, track_memo[i].witness, sizeof(m.witness));
			return track_memo[i].trackable;
		}
	if ((m.trackable = trackable(heap, index, key_att)))
	{
		sift_col_hear_read(m.heap, index, sift_col_hear_find(index, true), h);
		for (int i = 0; i < 2; i++)
		{
			m.ok[i] = h[i].ok;
			m.witness[i] = h[i].witness;
		}
	}
	if (sift_catmemo_valid(&track_memo_ring, gen))
		track_memo[SIFT_CATMEMO_SLOT(track_memo_ring, TRACK_MEMO_N)] = m;
	memcpy(ok, m.ok, sizeof(m.ok));
	memcpy(witness, m.witness, sizeof(m.witness));
	return m.trackable;
}

static bool
triggers_match(Relation heap, Relation index, const SiftKeyJrnlHeader *h)
{
	bool		ok[2];
	uint32		witness[2];

	return track_state(heap, index, sift_kj_hdr_key_att(h->flags), ok, witness) && ok[0] && ok[1] && witness[0] == h->witness[0] && witness[1] == h->witness[1];
}

/* Every change of the table is in the journal: the triggers are the ones it was made under and none of this transaction's statements has ended a version they have not heard yet */
static bool
complete(Relation heap, Relation index, const SiftKeyJrnlHeader *h)
{
	return triggers_match(heap, index, h) && !(TransactionIdIsValid(GetTopTransactionIdIfAny()) && AfterTriggerPendingOnRel(RelationGetRelid(heap)));
}

/* ---- the writes: held by the transaction, appended when it is about to commit ---- */

#include "col/f2/journal_hold.h"

static TransactionId
slot_latest_xid(const SiftKeyJrnlPage *jp)
{
	TransactionId last = InvalidTransactionId;

	for (int i = 0; i < jp->nrec; i++)
		last = later(last, slot_xid_at(jp, i));
	return last;
}

static int
write_into_slot(Relation index, Buffer buf, const SiftKeyJrnlHeader *h, const Held *run, int n, bool compact, TransactionId horizon, XidMemo *memo, bool evict, bool *slot_full)
{
	sift_phase_visit(sift_resource_id(col_journal_update, write_into_slot_visits, count));
	SiftXlog	x = sift_xlog_start(index);
	Page		pg = sift_xlog_register(&x, buf, 0);
	SiftKeyJrnlPage *jp = JP(pg);
	int			take;
	SiftKeyJrnlSummary stats = slot_stats(pg);

	if (jp->lineage != h->lineage)
	{
		jp->version = h->version;
		jp->nrec = 0;
		jp->trim = InvalidTransactionId;
		jp->lineage = h->lineage;
	}
	const uint16 cap = slot_cap(jp);
	const bool	v2 = slot_is_v2(jp);

	if (jp->nrec >= cap && compact)
	{
		int			kept = 0;
		bool		has_aged = false;

		for (int i = 0; i < jp->nrec; i++)
		{
			TransactionId xid = slot_xid_at(jp, i);

			if (TransactionIdPrecedes(xid, horizon))
				has_aged = true;
			else if (!xid_aborted(memo, xid))
				slot_copy_at(jp, kept++, i);
		}
		if (has_aged)
			jp->trim = later(jp->trim, horizon);
		jp->nrec = kept;
	}
	if (jp->nrec >= cap)
	{
		if (!evict)
		{
			if (slot_full != NULL)
				*slot_full = true;
			sift_xlog_abort(&x);
			UnlockReleaseBuffer(buf);
			return 0;
		}
		TransactionId last = slot_latest_xid(jp);

		TransactionIdAdvance(last);
		jp->trim = later(jp->trim, last);
		jp->nrec = 0;
	}
	if (!jp->nrec)
		stats = (SiftKeyJrnlSummary) {0};
	else if (compact || !TransactionIdIsValid(stats.min_xid))
	{
		stats.min_xid = stats.max_xid = InvalidTransactionId;
		for (int i = 0; i < jp->nrec; i++)
			summary_add(&stats, slot_xid_at(jp, i), 0);
	}
	take = Min(n, (int) cap - jp->nrec);
	int			prior = jp->nrec;
	const SiftKeyJrnlSummary before = stats;

	for (int i = 0; i < take; i++)
	{
		if (!already_changed(jp, prior, &before, &run[i]))
		{
			if (v2)
				slot_edits(jp)[jp->nrec++] = (SiftKeyJrnlEdit) {
					.xid = run[i].xid, .flags = run[i].edit_flags,
					.operation = run[i].operation, .domain = run[i].domain,
					.spec = run[i].spec, .before_key = run[i].key, .after_key = run[i].after_key
				};
			else
			{
				const int64 k1 = (run[i].edit_flags & SIFT_KJ_FL_BEFORE) ? run[i].key : run[i].after_key;

				jp->rec[jp->nrec++] = (SiftKeyJrnlRec) {.key = k1, .xid = run[i].xid, .kind = run[i].kind};
				if ((run[i].edit_flags & SIFT_KJ_FL_BEFORE) && (run[i].edit_flags & SIFT_KJ_FL_AFTER) &&
					run[i].key != run[i].after_key && jp->nrec < cap)
					jp->rec[jp->nrec++] = (SiftKeyJrnlRec) {.key = run[i].after_key, .xid = run[i].xid, .kind = run[i].kind};
			}
		}
		summary_add(&stats, run[i].xid, run[i].attrs);
	}
	if (slot_full != NULL)
		*slot_full = jp->nrec >= cap;
	slot_finish(pg, stats, false);
	sift_f2_journal_shm_invalidate(&index->rd_locator);
	sift_xlog_done(&x);
	return take;
}

/* Appends n records starting at start_slot, using per-relcache full-slot hints to skip known-full pages before compacting dead/aged entries or evicting the oldest full slot */
static void
append_run(Relation index, const SiftKeyJrnlHeader *h, uint32 start_slot, const Held *run, int n)
{
	uint32		cur_start = start_slot;

	if ((h->flags & SIFT_KJ_HDR_EMPTY) != 0)
		sift_f2_journal_raise_trim(index, InvalidTransactionId);
	if (sift_col_rel(index)->journal_hint_lineage != h->lineage)
	{
		sift_col_rel(index)->journal_hint_lineage = h->lineage;
		sift_col_rel(index)->journal_full_mask = 0;
	}
	for (int done = 0; done < n;)
	{
		int			victim = -1,
					take = 0;
		TransactionId victim_last = InvalidTransactionId;
		uint16		skipped = 0;

		SIFT_FIXED_WALK(probes, SIFT_KJ_SLOTS * 2);
		for (int probe = 0; probe < SIFT_KJ_SLOTS * 2; probe++)
		{
			SIFT_WALK_STEP(probes);
			if (probe == SIFT_KJ_SLOTS && skipped == 0)
				break;
			uint32		s = (cur_start + (uint32) probe) % SIFT_KJ_SLOTS;
			uint16		bit = (uint16) (1U << s);

			if (probe < SIFT_KJ_SLOTS)
			{
				if (sift_col_rel(index)->journal_full_mask & bit)
				{
					skipped |= bit;
					continue;
				}
			}
			else if (!(skipped & bit))
				continue;
			Buffer		buf = sift_f2_journal_lock_page(index, h->slot_blk[s], BUFFER_LOCK_EXCLUSIVE);
			const SiftKeyJrnlPage *jp = JP(BufferGetPage(buf));
#ifdef SIFT_TESTING
			journal_test_slot_probes++;
#endif
			if (jp->lineage != h->lineage || jp->nrec < slot_cap(jp))
			{
				bool		full = false;

				take = write_into_slot(index, buf, h, run + done, n - done, false, InvalidTransactionId, NULL, false, &full);
				journal_hint_update(index, bit, full);
				if (take > 0)
				{
					cur_start = full ? (s + 1) % SIFT_KJ_SLOTS : s;
					break;
				}
				continue;
			}
			journal_hint_update(index, bit, true);
			TransactionId last = (jp->version & SIFT_KJ_SUMMARY) ? slot_summary(BufferGetPage(buf))->max_xid : slot_latest_xid(jp);

			if (victim < 0 || TransactionIdPrecedes(last, victim_last))
			{
				victim = (int) s;
				victim_last = last;
			}
			UnlockReleaseBuffer(buf);
		}
		if (take == 0)
		{
			TransactionId horizon = age_horizon();
			XidMemo		memo = {{0}};

			for (int probe = 0; probe < SIFT_KJ_SLOTS && take == 0; probe++)
			{
				uint32		s = (cur_start + (uint32) probe) % SIFT_KJ_SLOTS;
				uint16		bit = (uint16) (1U << s);
				bool		full = false;

				take = write_into_slot(index, sift_f2_journal_lock_page(index, h->slot_blk[s], BUFFER_LOCK_EXCLUSIVE), h, run + done, n - done, true, horizon, &memo, false, &full);
				journal_hint_update(index, bit, full);
				if (take > 0)
					cur_start = full ? (s + 1) % SIFT_KJ_SLOTS : s;
			}
		}
		if (take == 0)
		{
			uint32		vs = victim >= 0 ? (uint32) victim : cur_start;
			uint16		bit = (uint16) (1U << vs);
			bool		full = false;

			take = write_into_slot(index, sift_f2_journal_lock_page(index, h->slot_blk[vs], BUFFER_LOCK_EXCLUSIVE), h, run + done, n - done, false, InvalidTransactionId, NULL, true, &full);
			journal_hint_update(index, bit, full);
			cur_start = full ? (vs + 1) % SIFT_KJ_SLOTS : vs;
		}
		done += take;
		held.flushed += take;
	}
}

static void
flush_index(Relation index, Held *recs, int n)
{
	SiftKeyJrnlHeader h;

	if (sift_quarantine_skips(index, SIFT_SKIP_WRITE) || !sift_f2_journal_read_header(index, &h))
	{
		held.flushed += n;
		return;
	}
	for (int i = 0, j; i < n; i = j)
	{
		for (j = i; j < n && recs[j].slot == recs[i].slot; j++)
			;
		append_run(index, &h, recs[i].slot, recs + i, j - i);
	}
}

/* The records written leave the held ones as the flush goes: those of an index whose lock or page fails stay held, for a savepoint rolled back over the error and the commit after it */
void
sift_f2_journal_flush(void)
{
	Held	   *recs = held.recs;

	if (held.n == 0 || held.flushing)
		return;
	held.flushing = true;
	held.flushed = 0;
	PG_TRY();
	{
		const int n = resolve_changes(recs, held.n);

		held.n = n;
		for (int i = 0, j; i < n; i = j)
		{
			Relation	index;

			for (j = i; j < n && recs[j].index == recs[i].index; j++)
				;
			index = try_index_open(recs[i].index, RowExclusiveLock);
			if (index == NULL)
				held.flushed += j - i;
			else
			{
				flush_index(index, recs + i, j - i);
				sift_derived_queue_change(index, SIFT_BASE_L0_ROWS, GetCurrentSubTransactionId(), 0, true);
				index_close(index, NoLock);
			}
		}
	}
	PG_FINALLY();
	{
		held.n -= held.flushed;
		memmove(held.recs, held.recs + held.flushed, held.n * sizeof(Held));
		held.flushing = false;
	}
	PG_END_TRY();
}

/* The lineage of the journal, read once for each relcache entry of the index (a journal made invalidates it); 0: none */
static uint64
lineage_of(Relation index)
{
	SiftKeyJrnlHeader h;

	if (!sift_col_rel(index)->journal_known)
	{
		bool		have = sift_f2_journal_read_header(index, &h);
		uint64		lineage = have ? h.lineage : 0;
		AttrNumber	key_att = have ? sift_kj_hdr_key_att(h.flags) : InvalidAttrNumber;

		sift_col_rel(index)->journal_lineage = lineage;
		sift_col_rel(index)->journal_key_att = key_att;
		sift_col_rel(index)->journal_known = true;
	}
	return sift_col_rel(index)->journal_lineage;
}

bool
sift_f2_journal_on(Relation index)
{
	return sift_col_track_on(index) && lineage_of(index) != 0;
}

static uint64
changed_attrs(TupleDesc desc, HeapTuple old, HeapTuple replacement)
{
	sift_phase_visit(sift_resource_id(col_journal_update, changed_attrs_visits, count));
	uint64		attrs = 0;

	if (!replacement)
		return UINT64_MAX;
	for (int i = 0; i < desc->natts; i++)
	{
		Form_pg_attribute a = TupleDescAttr(desc, i);
		bool		n1, n2;
		Datum		v1, v2;

		if (a->attisdropped)
			continue;
		v1 = heap_getattr(old, i + 1, desc, &n1);
		v2 = heap_getattr(replacement, i + 1, desc, &n2);
		if (n1 != n2 || (!n1 && !datumIsEqual(v1, v2, a->attbyval, a->attlen)))
			attrs |= sift_journal_attr(i + 1);
	}
	return attrs;
}

uint64
sift_f2_journal_changed_attrs(TupleDesc desc, HeapTuple old, HeapTuple replacement)
{
	return changed_attrs(desc, old, replacement);
}

void
sift_f2_journal_hold_edit(Oid index, uint32 kind, uint8 op, uint8 domain, uint16 edit_flags,
						  uint64 spec, int64 before_key, int64 after_key, uint64 tid, uint64 attrs)
{
	hold(index, kind, op, domain, edit_flags, spec, before_key, after_key, tid, attrs);
}

/* ---- making the journal ---- */

static SiftJournalIdentity
check_key(Relation heap, Relation index, AttrNumber referenced_key)
{
	if (!sift_col_track_on(index))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("index \"%s\" cannot be connected: it does not track a key column",
							   RelationGetRelationName(index)),
						errhint("Use a table with an integer primary key or a sole non-null integer unique column, or set track_changes.")));
	return sift_f2_journal_bind_lock(heap, index, referenced_key, "journal");
}

void
sift_f2_journal_init_page(Page page, const SiftKeyJrnlHeader *h, bool header)
{
	page_init(page, h->version, h->lineage);
	if (header)
	{
		*JH(page) = *h;
		header_seal(page);
	}
	else
		slot_seal(page);
}

static uint64
new_lineage(void)
{
	uint64		lineage;

	do
	{
		bool		ok = pg_strong_random(&lineage, sizeof(lineage));

		SIFT_INVARIANT(ok, "sift: could not generate a journal id");
	} while (lineage == 0);
	return lineage;
}

static void
fill_header(Relation heap, Relation index, SiftKeyJrnlHeader *h, bool drained, AttrNumber key_att)
{
	bool		ok[2];

	h->magic = SIFT_KJ_MAGIC;
	h->version = sift_meta_resolve_minor(index) >= SIFT_F2_FMT_2_1 ? SIFT_KJ_VERSION_V2 : SIFT_KJ_VERSION_LEGACY;
	h->nslots = SIFT_KJ_SLOTS;
	h->flags = SIFT_KJ_HDR_EMPTY | sift_kj_hdr_key_flags(key_att);
	h->lineage = new_lineage();
	h->baseline_xid = drained ? GetTopTransactionId() : InvalidTransactionId;
	h->trim = drained ? GetLatestSnapshot()->xmin : ReadNextTransactionId();
	if (!track_state(heap, index, key_att, ok, h->witness) || (!(ok[0] && ok[1]) && !sift_f2_track_swap_witness(heap, index, h->witness)))
		memset(h->witness, 0, sizeof(h->witness));
}

uint64
sift_f2_journal_make(Relation heap, Relation index, bool drained, AttrNumber referenced_key)
{
	SiftKeyJrnlHeader h = {0};
	SiftJournalIdentity id = check_key(heap, index, referenced_key);
	bool		have = sift_f2_journal_read_header(index, &h);

	fill_header(heap, index, &h, drained, id.attnum);
	if (have)
	{
		SiftXlog	x = sift_xlog_start(index);
		Page		pg = sift_xlog_register(&x, sift_f2_journal_lock_page(index, sift_f2_journal_anchor(index), BUFFER_LOCK_EXCLUSIVE), 0);

		*JH(pg) = h;
		header_seal(pg);
		sift_xlog_done(&x);
		if (h.version == SIFT_KJ_VERSION_V2)
			sift_col_meta_upgrade_minor(index, SIFT_F2_FMT_2_3, SIFT_F23_LOOKUP_JOURNAL_V2);
	}
	else
		sift_f2_journal_create(index, &h);
	sift_col_rel(index)->journal_known = false;
	CacheInvalidateRelcache(index);
	return h.lineage;
}

bool
sift_f2_journal_ready(Relation heap, Relation index)
{
	SiftKeyJrnlHeader h;

	return sift_col_track_on(index) && sift_f2_journal_read_header(index, &h) && triggers_match(heap, index, &h);
}

void
sift_f2_journal_enable(Relation heap, Relation index, AttrNumber referenced_key)
{
	(void) check_key(heap, index, referenced_key);
	if (sift_f2_journal_ready(heap, index))
		return;
	Assert(CheckRelationLockedByMe(heap, ShareLock, true));
	PG_TRY();
	{
		(void) sift_f2_journal_make(heap, index, true, referenced_key);
	}
	PG_FINALLY();
	{
		SharedInvalidationMessage msg = {.rc = {SHAREDINVALRELCACHE_ID, MyDatabaseId, RelationGetRelid(index)}};

		/* The journal header survives abort. Writers must discard cached absences before the heap lock is released. */
		SendSharedInvalidMessages(&msg, 1);
	}
	PG_END_TRY();
}

/* ---- reading: the verdicts of col/f1/conn/conn.h ---- */

static bool
aged(TransactionId xmin)
{
	return !TransactionIdIsNormal(xmin) || TransactionIdPrecedes(xmin, age_horizon());
}

static SiftConnWhy
journal_for(Relation heap, Relation index, Snapshot snap, bool latest, SiftKeyJrnlHeader *h)
{
	if (snap->snapshot_type != SNAPSHOT_MVCC || IsolationIsSerializable() || !TransactionIdIsNormal(snap->xmin) ||
		(IsParallelWorker() && TransactionIdIsValid(GetTopTransactionIdIfAny())))
		return SIFT_CONN_SNAPSHOT;
	sift_f2_journal_flush();
	if (!sift_col_track_on(index) || !sift_f2_journal_read_header(index, h))
		return SIFT_CONN_NO_JOURNAL;
	/* A snapshot that sees the journal initializer sees every writer it drained before making the journal. */
	if (TransactionIdIsNormal(h->baseline_xid) && !aged(h->baseline_xid) &&
		(TransactionIdIsCurrentTransactionId(h->baseline_xid) ? !latest : XidInMVCCSnapshot(h->baseline_xid, snap)))
		return SIFT_CONN_TRIMMED;
	return complete(heap, index, h) ? SIFT_CONN_OK : SIFT_CONN_NOT_COMPLETE;
}

SiftConnWhy
sift_f2_journal_take(Relation heap, Relation index, Snapshot snap, bool latest, SiftConnStamp *stamp)
{
	SiftKeyJrnlHeader h = {0};
	SiftConnWhy why = journal_for(heap, index, snap, latest, &h);

	if (why != SIFT_CONN_OK)
		return why;
	if (trimmed(journal_trim(index, &h), snap->xmin))
		return SIFT_CONN_TRIMMED;
	*stamp = (SiftConnStamp) {.lineage = h.lineage,.xmin = snap->xmin};
	return SIFT_CONN_OK;
}

static SiftConnWhy
f2_take(Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp)
{
	return sift_f2_journal_take(heap, index, snap, false, stamp);
}

static SiftConnWhy
vouch(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, SiftKeyJrnlHeader *h, TransactionId *from)
{
	SiftConnWhy why = journal_for(heap, index, snap, false, h);

	if (why != SIFT_CONN_OK)
		return why;
	if (h->lineage != stamp->lineage)
		return SIFT_CONN_LINEAGE;
	*from = TransactionIdPrecedes(snap->xmin, stamp->xmin) ? snap->xmin : stamp->xmin;
	return aged(*from) ? SIFT_CONN_AGED : trimmed(h->trim, *from) ? SIFT_CONN_TRIMMED : SIFT_CONN_OK;
}

bool
sift_f2_journal_unaffected(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint64 attrs)
{
	sift_phase_visit(sift_resource_id(col_journal_update, f2_journal_unaffected_visits, count));
	SiftKeyJrnlHeader h = {0};
	TransactionId from = TransactionIdPrecedes(snap->xmin, stamp->xmin) ? snap->xmin : stamp->xmin;
	SiftJrnlSummaryCache cached = {0}, acc = {0};
	uint64		seq0 = 0;
	bool		can_publish = false, acc_exact = true;

	if (journal_for(heap, index, snap, false, &h) != SIFT_CONN_OK || h.lineage != stamp->lineage || aged(from) || trimmed(h.trim, from))
		return false;
	if ((h.flags & SIFT_KJ_HDR_EMPTY) != 0)
		return true;
	if (sift_f2_journal_shm_lookup(index, h.lineage, &cached, &seq0, &can_publish) &&
		!trimmed(cached.max_trim, from) &&
		((cached.attrs & attrs) == 0 || !TransactionIdIsNormal(cached.max_xid) || TransactionIdPrecedes(cached.max_xid, from)))
		return true;
	for (int s = 0; s < SIFT_KJ_SLOTS; s++)
	{
		Buffer		buf = sift_f2_journal_lock_page(index, h.slot_blk[s], BUFFER_LOCK_SHARE);
		Page		page = BufferGetPage(buf);
		SiftKeyJrnlSummary stats = slot_stats(page);
		bool		changed = false;

		if (JP(page)->lineage == h.lineage)
		{
			acc.max_trim = later(acc.max_trim, JP(page)->trim);
			if (JP(page)->nrec > 0)
			{
				acc.attrs |= stats.attrs;
				if (!TransactionIdIsNormal(stats.max_xid))
					acc_exact = false;
				else
					acc.max_xid = later(acc.max_xid, stats.max_xid);
			}
			changed = trimmed(JP(page)->trim, from) ||
				((stats.attrs & attrs) && (!TransactionIdIsNormal(stats.max_xid) || !TransactionIdPrecedes(stats.max_xid, from)));
		}
		UnlockReleaseBuffer(buf);
		if (changed)
			return false;
	}
	if (can_publish && acc_exact)
		sift_f2_journal_shm_publish(index, h.lineage, seq0, &acc);
	return true;
}

static SiftConnWhy
f2_vouches(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap)
{
	SiftKeyJrnlHeader h = {0};
	TransactionId from = InvalidTransactionId;
	SiftConnWhy why = vouch(heap, index, stamp, snap, &h, &from);

	return why != SIFT_CONN_OK ? why : trimmed(journal_trim(index, &h), from) ? SIFT_CONN_TRIMMED : SIFT_CONN_OK;
}

/* Calls fn(edit) for each record of the pages of the journal of a transaction that is not before xmin (and, for a reader, did not abort) */
static bool
walk(Relation index, const SiftKeyJrnlHeader *h, TransactionId xmin, bool counted, SiftJrnlEditFn fn, void *arg)
{
	XidMemo		memo = {{0}};

	for (int s = 0; (h->flags & SIFT_KJ_HDR_EMPTY) == 0 && s < SIFT_KJ_SLOTS; s++)
	{
		bool		was_trimmed = false;
		SiftKeyJrnlPage *jp = read_slot_since(index, h, s, xmin, counted ? &was_trimmed : NULL, NULL, NULL);

		if (was_trimmed)
			return false;
		if (jp == NULL)
			continue;
		for (int i = 0; i < jp->nrec; i++)
		{
			SiftKeyJrnlEdit edit;

			slot_decode_edit(jp, i, &edit);
			if (!TransactionIdPrecedes(edit.xid, xmin) && !(counted && xid_aborted(&memo, edit.xid)))
				fn(arg, &edit);
		}
		pfree(jp);
	}
	return true;
}

typedef struct KeyList
{
	int64	   *keys;
	uint32		n, cap, limit;
	bool		heap_rows, unkeyed;
} KeyList;

static void
keys_unique(KeyList *l)
{
	uint32		w = 0;

	sift_sort_i64(l->keys, l->n);
	for (uint32 i = 0; i < l->n; i++)
		if (i == 0 || l->keys[i] != l->keys[i - 1])
			l->keys[w++] = l->keys[i];
	l->n = w;
}

SiftConnWhy
sift_f2_journal_walk_edits(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, SiftJrnlEditFn fn, void *arg)
{
	SiftKeyJrnlHeader h = {0};
	TransactionId from = InvalidTransactionId;
	SiftConnWhy why = vouch(heap, index, stamp, snap, &h, &from);

	if (why != SIFT_CONN_OK)
		return why;
	return walk(index, &h, from, true, fn, arg) ? SIFT_CONN_OK : SIFT_CONN_TRIMMED;
}

static void
collect_keys(void *arg, const SiftKeyJrnlEdit *edit)
{
	KeyList    *l = arg;
	const bool	has_before = (edit->flags & SIFT_KJ_FL_BEFORE) != 0;
	const bool	has_after = (edit->flags & SIFT_KJ_FL_AFTER) != 0 && (!has_before || edit->after_key != edit->before_key);

	if (edit->domain == SIFT_KJ_DOM_UNKEYED)
	{
		l->unkeyed |= l->heap_rows;
		return;
	}
	if (edit->domain != SIFT_KJ_DOM_ENTITY || (!has_before && !has_after))
		return;
	if (l->limit == 0)
	{
		l->n = 1;
		return;
	}
	if (l->n + (has_before ? 1 : 0) + (has_after ? 1 : 0) > l->cap)
	{
		if (l->n >= 4096 && l->n > 2 * l->limit)
			keys_unique(l);
		if (l->n + 2 > l->cap)
		{
			l->cap = l->cap == 0 ? 64 : l->cap * 2;
			l->keys = l->keys == NULL ? palloc(l->cap * sizeof(int64)) : repalloc(l->keys, l->cap * sizeof(int64));
		}
	}
	if (has_before)
		l->keys[l->n++] = edit->before_key;
	if (has_after)
		l->keys[l->n++] = edit->after_key;
}

static SiftConnWhy
f2_changed(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool heap_rows, SiftConnKeys *out)
{
	SiftKeyJrnlHeader h = {0};
	TransactionId from = InvalidTransactionId;
	SiftConnWhy why = vouch(heap, index, stamp, snap, &h, &from);
	KeyList		l = {.limit = cap, .heap_rows = heap_rows};

	*out = (SiftConnKeys) {0};
	if (why != SIFT_CONN_OK)
		return why;
	if (!walk(index, &h, from, true, collect_keys, &l))
	{
		if (l.keys != NULL) pfree(l.keys);
		return SIFT_CONN_TRIMMED;
	}
	if (l.n > 1) keys_unique(&l);
	if (l.n > cap || l.unkeyed)
	{
		if (l.keys != NULL) pfree(l.keys);
		return SIFT_CONN_OVERFLOW;
	}
	*out = (SiftConnKeys) {.keys = l.keys, .kept = l.n > 0 ? palloc0(l.n * sizeof(bool)) : NULL,
		.added = l.n > 0 ? palloc0(l.n * sizeof(bool)) : NULL, .n = l.n, .cap = l.n};
	return SIFT_CONN_OK;
}

static void
count_rows(void *arg, const SiftKeyJrnlEdit *edit)
{
	if (edit->domain == SIFT_KJ_DOM_UNKEYED && edit->operation == SIFT_KJ_OP_INSERT)
		*(uint64 *) arg += (uint64) edit->after_key;
	else if (edit->domain == SIFT_KJ_DOM_ENTITY && edit->operation == SIFT_KJ_OP_INSERT)
		*(uint64 *) arg += 1;
}

static uint64
f2_inserted_rows(Relation heap, Relation index, const SiftConnStamp *stamp)
{
	SiftKeyJrnlHeader h;
	uint64		rows = 0;

	sift_f2_journal_flush();
	if (sift_f2_journal_read_header(index, &h))
		(void) walk(index, &h, stamp->xmin, true, count_rows, &rows);
	return rows;
}

static bool
f2_state(Relation index, uint64 *lineage, uint64 *records)
{
	SiftKeyJrnlHeader h;

	sift_f2_journal_flush();
	if (!sift_f2_journal_read_header(index, &h))
		return false;
	*lineage = h.lineage;
	*records = 0;
	for (int s = 0; (h.flags & SIFT_KJ_HDR_EMPTY) == 0 && s < SIFT_KJ_SLOTS; s++)
	{
		SiftKeyJrnlPage *jp = sift_f2_journal_read_slot(index, &h, s);
		if (jp != NULL) { *records += jp->nrec; pfree(jp); }
	}
	return true;
}

static bool
f2_unchanged(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap)
{
	sift_phase_visit(sift_resource_id(col_journal_lookup_mvcc, f2_unchanged_visits, count));
	SiftKeyJrnlHeader h = {0};
	TransactionId from = InvalidTransactionId;
	XidMemo		memo = {{0}};
	SiftJrnlSummaryCache cached = {0}, acc = {0};
	uint64		seq0 = 0;
	bool		can_publish = false, acc_exact = true;

	if (vouch(heap, index, stamp, snap, &h, &from) != SIFT_CONN_OK)
		return false;
	if ((h.flags & SIFT_KJ_HDR_EMPTY) != 0)
		return true;
	if (sift_f2_journal_shm_lookup(index, h.lineage, &cached, &seq0, &can_publish) &&
		!trimmed(cached.max_trim, from) &&
		(!TransactionIdIsNormal(cached.max_xid) || TransactionIdPrecedes(cached.max_xid, from)))
		return true;
	for (int s = 0; s < SIFT_KJ_SLOTS; s++)
	{
		bool		was_trimmed = false;
		SiftKeyJrnlPage *jp = read_slot_since(index, &h, s, from, &was_trimmed, &acc, &acc_exact);

		if (was_trimmed)
			return false;
		if (jp == NULL)
			continue;
		for (int i = 0; i < jp->nrec; i++)
		{
			SiftKeyJrnlEdit edit;

			slot_decode_edit(jp, i, &edit);
			if (TransactionIdPrecedes(edit.xid, from) || xid_aborted(&memo, edit.xid))
				continue;
			if (edit.domain == SIFT_KJ_DOM_UNKEYED ||
				(edit.domain == SIFT_KJ_DOM_ENTITY &&
				 (edit.operation == SIFT_KJ_OP_INSERT || (edit.flags & (SIFT_KJ_FL_BEFORE | SIFT_KJ_FL_AFTER)) != 0)))
			{
				pfree(jp);
				return false;
			}
		}
		pfree(jp);
	}
	if (can_publish && acc_exact)
		sift_f2_journal_shm_publish(index, h.lineage, seq0, &acc);
	return true;
}

const SiftColJournalOps sift_f2_journal_ops = {
	.accepts_auto_key = true, .ready = sift_f2_journal_ready, .on = sift_f2_journal_on,
	.take = f2_take, .vouches = f2_vouches, .inserted_rows = f2_inserted_rows,
	.changed = f2_changed, .unchanged = f2_unchanged, .state = f2_state, .alter = sift_f2_connect_alter, .fill = sift_conn_fill_none,
};

