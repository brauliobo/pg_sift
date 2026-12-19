/*
 * test/unit/col/f2/l0/stage_sub_dels.c - the deletes of a transaction stage (col/f2/l0/stage.c) at the end of a subtransaction: a column delta replayed partition by partition
 * (table/f2/col_delta/flush.c table_fallback) stages a delete of an earlier subtransaction after one of a later one, and the rollback of the later one drops exactly its deletes,
 * wherever they are, and leaves the index of the deletes naming the ones that are left. A flush of the deletes that fails while the transaction runs (col/f2/l0/stage_flush.c: the
 * partition it routes the first run to is locked) leaves them in the order and under the index they were staged with, so the rollback that follows drops the same ones. The flush of a
 * transaction's rows at its end sorts its deletes and drops the ones it wrote: the index names the ones left where they are, for the host that looks them up then. A transaction that
 * staged no delete flushes none: no context is made and nothing is copied.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "core/f2/manifest/part_edit.c"
#include "col/f2/l0/stage.c"
#include "col/f2/l0/stage_del.c"
#include "col/f2/l0/stage_part.c"
#include "col/f2/l0/stage_flush.c"

MemoryContext TopTransactionContext = NULL;
static int	contexts;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	contexts++;
	return AllocSetContextCreate(CurrentMemoryContext, "sift stage flush", ALLOCSET_DEFAULT_SIZES);
}

TransactionId
GetTopTransactionId(void)
{
	return 100;
}

int
sift_rowbuf_drop_if(SiftRowBuf *rb, SiftRowDrop drop, void *arg)
{
	SIFT_CHECK(rb->n == 0);
	return 0;
}

void
sift_rowbuf_free(SiftRowBuf *rb)
{
}

void
sift_mem_release_os(Size bytes)
{
}

void
bms_free(Bitmapset *a)
{
}

bool
sift_maint_here_available(void)
{
	return false;
}

bool
sift_l0_lock_range(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, SiftPartitionEntry *e)
{
	ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE), errmsg("the partition is locked")));
}

static bool
staged(const SiftTxnStage *st, uint64 tid)
{
	for (uint32 p = del_slot(st, tid); st->del_htab[p] != 0; p = (p + 1) & (st->del_htab_cap - 1))
		if (st->dels[st->del_htab[p] - 1].tid == tid)
			return true;
	return false;
}

/* subs[i] deletes address i + 1, with a key that sorts it before every earlier one */
static void
stage_deletes(SiftTxnStage *st, const SubTransactionId *subs, int n)
{
	uint8		key[SIFT_BOUND_BYTES] = {0};

	for (int i = 0; i < n; i++)
	{
		key[0] = (uint8) (UINT8_MAX - i);
		sift_stage_delete(st, key, (uint64) (i + 1) << 16, (SiftStageBy) {.xid = 100,.cid = 0,.sub = subs[i]});
	}
}

/* subs[i] stages the delete of address i + 1; the rollback of sub leaves the deletes of the others */
static void
check_rollback(const char *what, const SubTransactionId *subs, int n, SubTransactionId sub, SubTransactionId parent)
{
	SiftTxnStage st = {.cx = CurrentMemoryContext};
	int			left = 0;

	stage_deletes(&st, subs, n);
	end_sub(&st, false, sub, parent);
	for (int i = 0; i < n; i++)
	{
		bool		kept = staged(&st, (uint64) (i + 1) << 16);

		left += subs[i] != sub;
		SIFT_CHECKF(kept == (subs[i] != sub), "%s: the delete of subtransaction %u %s", what, subs[i], kept ? "is still staged" : "is gone");
	}
	SIFT_CHECKF(st.ndels == left, "%s: %d deletes staged, %d left", what, st.ndels, left);
}

/* subs[i] stages the delete of address i + 1; the commit of sub gives its deletes to parent, and none goes */
static void
check_commit(const char *what, const SubTransactionId *subs, int n, SubTransactionId sub, SubTransactionId parent)
{
	SiftTxnStage st = {.cx = CurrentMemoryContext};

	stage_deletes(&st, subs, n);
	end_sub(&st, true, sub, parent);
	for (int i = 0; i < n; i++)
	{
		SIFT_CHECKF(staged(&st, (uint64) (i + 1) << 16), "%s: the delete of address %d is gone", what, i + 1);
		SIFT_CHECKF(st.dels[i].subxid == (subs[i] == sub ? parent : subs[i]), "%s: the delete of address %d is of subtransaction %u", what, i + 1, st.dels[i].subxid);
	}
}

static void
flush_deletes(void *arg)
{
	sift_stage_flush_deletes(NULL, arg, false);
}

/* subs[i] stages the delete of address i + 1, the flush fails, and the rollback of sub leaves the deletes of the others */
static void
check_failed_flush(const char *what, const SubTransactionId *subs, int n, SubTransactionId sub, SubTransactionId parent)
{
	SiftTxnStage st = {.cx = CurrentMemoryContext,.routing.entry.part_id = 2};

	stage_deletes(&st, subs, n);
	SIFT_CHECKF(!pgshim_try(flush_deletes, &st), "%s: the flush of the deletes did not fail", what);
	for (int i = 0; i < n; i++)
	{
		SIFT_CHECKF(st.dels[i].subxid == subs[i], "%s: the delete in place %d is of subtransaction %u, it was staged by %u", what, i, st.dels[i].subxid, subs[i]);
		SIFT_CHECKF(staged(&st, (uint64) (i + 1) << 16), "%s: the delete of address %d is not found after the flush failed", what, i + 1);
	}
	end_sub(&st, false, sub, parent);
	for (int i = 0; i < n; i++)
		SIFT_CHECKF(staged(&st, (uint64) (i + 1) << 16) == (subs[i] != sub), "%s: after the rollback, the delete of subtransaction %u is %s", what, subs[i],
					subs[i] != sub ? "gone" : "still staged");
}

/* The flush at the end of the transaction sorts the deletes (staged with keys that sort them backwards) and keeps the ones no run wrote: each is found by its address */
static void
check_end_flush_index(void)
{
	static const SubTransactionId subs[] = {1, 1, 1, 1, 1};
	SiftRowBuf	rb = {0};
	SiftStagePart part = {.rb = &rb};
	SiftTxnStage st = {.cx = CurrentMemoryContext,.parts = &part,.nparts = 1};

	stage_deletes(&st, subs, lengthof(subs));
	write_stage(NULL, &st, true);
	SIFT_CHECKF(st.ndels == lengthof(subs), "the flush at the end kept %d deletes of %d", st.ndels, (int) lengthof(subs));
	for (int i = 0; i < lengthof(subs); i++)
		SIFT_CHECKF(staged(&st, (uint64) (i + 1) << 16), "the delete of address %d is not found after the flush at the end sorted the deletes", i + 1);
}

/* A transaction that staged no delete makes no context to flush them, and copies nothing from a list it does not have */
static void
check_no_deletes_flush(void)
{
	SiftTxnStage st = {.cx = CurrentMemoryContext};
	int			before = contexts;

	sift_stage_flush_deletes(NULL, &st, true);
	SIFT_CHECKF(contexts == before, "a flush of no delete made %d contexts", contexts - before);
}

int
main(void)
{
	static const SubTransactionId ordered[] = {1, 1, 2, 2, 3};
	static const SubTransactionId replayed[] = {3, 2, 3, 1, 2, 3};

	check_rollback("deletes in the order of their subtransactions", ordered, lengthof(ordered), 3, 2);
	check_rollback("a later subtransaction's delete staged before an earlier one's", replayed, lengthof(replayed), 3, 2);
	check_rollback("the middle subtransaction of a replay", replayed, lengthof(replayed), 2, 1);
	check_commit("a replay committed into its parent", replayed, lengthof(replayed), 3, 2);
	check_failed_flush("a savepoint whose deletes failed to flush", ordered, lengthof(ordered), 3, 2);
	check_end_flush_index();
	check_no_deletes_flush();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_cdi_cache_staged_changed(SiftTxnStage *st) { pgshim_unreached("sift_cdi_cache_staged_changed"); }
void sift_cdi_restore_updates(Relation index, SiftTxnStage *st) { pgshim_unreached("sift_cdi_restore_updates"); }
const SiftPartitionEntry * sift_col_meta_inline(Page page) { pgshim_unreached("sift_col_meta_inline"); }
void sift_compact_release_outputs_quiet(Relation rel, uint64 part_id, SiftPartDesc *out, int nout) { pgshim_unreached("sift_compact_release_outputs_quiet"); }
bool sift_del_route_range(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftPendDelRec *recs, int n, const SiftPartSpec *spec) { pgshim_unreached("sift_del_route_range"); }
void sift_derived_queue_change(Relation base, SiftBaseChange change, SubTransactionId sub, uint64 rows, bool journal) { pgshim_unreached("sift_derived_queue_change"); }
SiftF2Store * sift_f2_store_open(Relation rel) { pgshim_unreached("sift_f2_store_open"); }
void sift_fsm_note_orphans(const RelFileLocator *loc) { pgshim_unreached("sift_fsm_note_orphans"); }
void sift_fsm_release(Relation rel, const SiftExtent *ext, int n, FullTransactionId safexid) { pgshim_unreached("sift_fsm_release"); }
void sift_href_stage_values(Relation index, SiftRowBuf *rb, const SiftRowBuf *staged, int *next, uint64 budget) { pgshim_unreached("sift_href_stage_values"); }
bool sift_l0_hot_active(Relation rel, uint64 part_id) { pgshim_unreached("sift_l0_hot_active"); }
SiftL0Append sift_l0_href_append(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftL0HeapRef *refs, uint32 n, const SiftPartSpec *spec, const SiftL0Bounds *bounds, bool flush_cold) { pgshim_unreached("sift_l0_href_append"); }
SiftL0Append sift_l0_href_append_deleting(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftL0HeapRef *refs, uint32 n, const SiftL0Bounds *bounds, const SiftPendDelRec *dels, int ndel) { pgshim_unreached("sift_l0_href_append_deleting"); }
SiftL0Append sift_l0_slab_append(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftRowBuf *rows, const SiftPartSpec *spec, const SiftL0Bounds *bounds, volatile bool *committed) { pgshim_unreached("sift_l0_slab_append"); }
SiftL0Append sift_l0_slab_append_deleting(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftRowBuf *rows, const SiftL0Bounds *bounds, const SiftPendDelRec *dels, int ndel, volatile bool *committed) { pgshim_unreached("sift_l0_slab_append_deleting"); }
uint64 sift_manifest_new_gen(Relation rel, uint32 n) { pgshim_unreached("sift_manifest_new_gen"); }
Size sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators) { pgshim_unreached("sift_mem_budget_bytes"); }
int sift_mf_find_key_at(Relation rel, const SiftColMetaPageData *meta, const uint8 *key, SiftPartitionEntry *out) { pgshim_unreached("sift_mf_find_key_at"); }
SiftPartDesc sift_part_write_rows(Relation rel, uint32 part_id, uint64 part_gen, uint16 level, SiftCompressTier tier, const SiftRows *rows) { pgshim_unreached("sift_part_write_rows"); }
bool sift_rowbuf_cluster(SiftRowBuf *rb, const SiftPartSpec *spec, SiftCompressTier tier) { pgshim_unreached("sift_rowbuf_cluster"); }
void sift_rowbuf_copy_row(SiftRowBuf *dst, const SiftRowBuf *src, int r, uint32 xmin, uint32 cmin, SubTransactionId subxid) { pgshim_unreached("sift_rowbuf_copy_row"); }
int sift_rowbuf_drop_sub(SiftRowBuf *rb, SubTransactionId sub, SubTransactionId to, bool ordered) { pgshim_unreached("sift_rowbuf_drop_sub"); }
SiftRowBuf * sift_rowbuf_new(const SiftPartSpec *spec) { pgshim_unreached("sift_rowbuf_new"); }
SiftRows sift_rowbuf_rows(SiftRowBuf *rb, SiftColIn *cols, const SiftPartSpec *spec) { pgshim_unreached("sift_rowbuf_rows"); }
bool sift_rowbuf_sort(SiftRowBuf *rb, const SiftPartSpec *spec) { pgshim_unreached("sift_rowbuf_sort"); }
void sift_spool_close(SiftSpool *sp) { pgshim_unreached("sift_spool_close"); }
void sift_struct_read_begin(Relation rel, SiftStructRead *read) { pgshim_unreached("sift_struct_read_begin"); }
void sift_struct_read_end(SiftStructRead *read) { pgshim_unreached("sift_struct_read_end"); }
void sift_struct_read_lock(Relation rel, SiftStructRead *read) { pgshim_unreached("sift_struct_read_lock"); }
void sift_uniq_shm_release(const RelFileLocator *locator) { pgshim_unreached("sift_uniq_shm_release"); }
void sift_f2_maint_note_flushes(Relation rel, const struct SiftPartitionEntry *entries, int n) { pgshim_unreached("sift_f2_maint_note_flushes"); }
