/*
 * test/unit/col/f2/del/bulk_big.c - a bulk delete (col/f2/del/delete.c) that meets a chain of pending deletes past one palloc (67 million records, 1 GB) puts them with its own into one
 * huge array, where a plain one failed the delete with "invalid memory alloc request size" under the lock of the partition; and the search of the granules of a part answers a cancel
 * (S120-22). The manifest, the chain and the part are stand-ins.
 */

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/del/delete.c"

#define PENDING		((1 << 26) + 1)
#define GRANULES	256
#define GROWS		64

volatile sig_atomic_t InterruptPending = false;
static int	interrupts;
static SiftPartitionEntry entry = {.pend_del_blk = 1,.l0_slab_blk = InvalidBlockNumber};
static int	merged;
static FormData_pg_class table_form = {.relkind = RELKIND_RELATION};
static RelationData table = {.rd_rel = &table_form};

void
ProcessInterrupts(void)
{
	interrupts++;
}

void
sift_mem_init(SiftMemTracker *t, const char *name, MemoryContext parent_cx, bool create_child, SiftBudgetClass cls, int nparticipants, int noperators)
{
	memset(t, 0, sizeof(*t));
	t->root_cx = parent_cx;
}

void
sift_mem_end(SiftMemTracker *t)
{
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreate(parent, "scratch", ALLOCSET_SMALL_SIZES);
}

void
sift_manifest_lock_part(Relation rel, uint64 *part_id, const uint8 **key_lo, SiftPartitionEntry *locked)
{
	*locked = entry;
}

bool
LockHeldByMe(const LOCKTAG *locktag, LOCKMODE lockmode, bool sessionLock)
{
	return false;
}

bool
sift_part_lock_mode_held(Relation rel pg_attribute_unused(), uint32 part_id pg_attribute_unused(), SiftPartLockKind kind, LOCKMODE mode pg_attribute_unused())
{
	return false;
}

bool
sift_pend_del_chain_ready(Relation rel pg_attribute_unused(), const SiftPartitionEntry *e pg_attribute_unused(), int min_normal pg_attribute_unused(), int growing pg_attribute_unused(), bool may_flush_slab pg_attribute_unused())
{
	return true;
}

void
sift_fsm_release_unpublished_quiet(Relation rel pg_attribute_unused(), SiftExtent *ext pg_attribute_unused(), int *n pg_attribute_unused())
{
}

void
sift_part_tail_read(Relation rel pg_attribute_unused(), const struct SiftPartitionEntry *entry, SiftPartTailView *out)
{
	*out = (SiftPartTailView) {.l0_head = entry->l0_slab_blk,.pd_head = entry->pend_del_blk,.col_delta = {.delta_head_blkno = InvalidBlockNumber}};
}

SiftPendDelRec *
sift_pend_del_read_unsettled(Relation rel, uint64 part_id, BlockNumber head, BlockNumber *settled, int *n, BlockNumber **pages, int *npages,
							BlockNumber **released, int *nreleased)
{
	SiftPendDelRec *recs = palloc_extended((Size) PENDING * sizeof(SiftPendDelRec), MCXT_ALLOC_HUGE);

	for (int i = 0; i < PENDING; i++)
		recs[i] = (SiftPendDelRec) {.tid = i};
	*n = PENDING;
	*pages = NULL;
	*npages = 0;
	*released = NULL;
	*nreleased = 0;
	return recs;
}

int
sift_pend_del_unpair(SiftPendDelRec *recs, int n, int spare, SiftPendDelRec **keep, int *nkeep)
{
	merged = n;
	SIFT_CHECKF(spare == 0, "a valid relation asks for no spare room");
	SIFT_CHECKF(recs[n - 1].tid == 7 && recs[PENDING - 1].tid == PENDING - 1, "the deletes follow the pending ones");
	ereport(ERROR, (errmsg("unpaired")));
	return n;
}

static void
bulk(void *arg)
{
	SiftPendDelRec mine = {.tid = 7};

	(void) sift_del_bulk(&table, 1, NULL, &mine, 1, true, NULL);
}

static void
bulk_meets_long_chain(void)
{
	SIFT_CHECK(!pgshim_try(bulk, NULL));
	SIFT_CHECKF(strcmp(pgshim_errmsg, "unpaired") == 0 && merged == PENDING + 1, "a delete meets %d pending ones: %s", PENDING, pgshim_errmsg);
}

static SiftTidIndexEntry tix[GRANULES];

void *
sift_part_read_section(Relation rel, const SiftPart *part, uint16 tag, uint64 *len)
{
	for (int g = 0; g < GRANULES; g++)
		tix[g] = (SiftTidIndexEntry) {.tid_min = (uint64) g << 16,.tid_max = ((uint64) g << 16) + GROWS - 1,.blk_bloom = ~UINT64CONST(0)};
	*len = sizeof(tix);
	return tix;
}

uint64 *
sift_part_read_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g)
{
	uint64	   *tids = palloc(GROWS * sizeof(uint64));

	for (int r = 0; r < GROWS; r++)
		tids[r] = ((uint64) g << 16) + r;
	return tids;
}

/* One delete for each granule of a part: each is found, and the search answers a cancel at each granule */
static void
locate_answers_cancel(void)
{
	SiftPart	part = {.hdr = {.ngranules = GRANULES}};
	SiftGranuleDesc dir[GRANULES] = {0};
	SiftPendDelRec recs[GRANULES];
	bool		done[GRANULES] = {0};
	SiftDvMark *marks;
	int			nm;

	for (int g = 0; g < GRANULES; g++)
	{
		dir[g].nrows = GROWS;
		recs[g] = (SiftPendDelRec) {.tid = ((uint64) g << 16) + g % GROWS,.xmax = 5};
	}
	interrupts = 0;
	nm = sift_del_locate(NULL, &part, dir, recs, GRANULES, done, &marks, NULL, NULL);
	SIFT_CHECKF(nm == GRANULES, "%d deletes of %d granules mark %d rows", GRANULES, GRANULES, nm);
	for (int i = 0; i < nm; i++)
		SIFT_CHECKF(marks[i].granule == (uint32) i && marks[i].row == i % GROWS && done[i], "mark %d is granule %u row %u", i, marks[i].granule, marks[i].row);
	SIFT_CHECKF(interrupts >= GRANULES, "the search of %d granules answers a cancel at each, %d times", GRANULES, interrupts);
}

int
main(void)
{
	InterruptPending = true;
	locate_answers_cancel();
	bulk_meets_long_chain();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
const SiftCdRemap * sift_cd_remap_by_new(const SiftCdRemapMap *m, uint64 tid) { pgshim_unreached("sift_cd_remap_by_new"); }
void sift_cd_remap_free(SiftCdRemapMap *m) { pgshim_unreached("sift_cd_remap_free"); }
bool sift_cd_remap_supersedes(const SiftCdRemapMap *m, uint64 part_gen, uint32 granule_id, uint16 row, uint64 raw_tid) { pgshim_unreached("sift_cd_remap_supersedes"); }
void sift_derived_request_for_base_part(Relation base, SiftBaseChange change, uint64 dirty) { pgshim_unreached("sift_derived_request_for_base_part"); }
void sift_dv_extents_push(Relation rel, const SiftPartDesc *d, SiftExtent **v, int *n) { pgshim_unreached("sift_dv_extents_push"); }
bool sift_dv_image_dead(const SiftDvImage *img, uint32 granule, uint16 row) { pgshim_unreached("sift_dv_image_dead"); }
const SiftDvHeaderData * sift_dv_image_header(const SiftDvImage *image) { pgshim_unreached("sift_dv_image_header"); }
char * sift_dv_image_merge(const SiftDvImage *img, const SiftDvMark *marks, int n, uint64 part_gen, uint64 dv_gen, uint32 ngranules, const uint16 *granule_rows, uint32 *len) { pgshim_unreached("sift_dv_image_merge"); }
SiftDvImage * sift_dv_image_read(Relation rel, const SiftPartDesc *desc, const uint16 *granule_rows, bool *unaborted) { pgshim_unreached("sift_dv_image_read"); }
SiftDvAppend * sift_dv_prepare_delta(Relation rel, const SiftPartDesc *d, const SiftDvImage *img, const SiftDvMark *marks, int n, MemoryContext cx) { pgshim_unreached("sift_dv_prepare_delta"); }
uint32 sift_dv_stream_len(Relation rel, BlockNumber dv_blk) { pgshim_unreached("sift_dv_stream_len"); }
void sift_dv_write_delta(Relation rel, const SiftPartDesc *d, const SiftDvAppend *append) { pgshim_unreached("sift_dv_write_delta"); }
void sift_dv_write_streams(Relation rel, uint32 part_id, const SiftDvStream *streams, SiftPartDesc **descs, int n, SiftUncommittedGuard *guard) { pgshim_unreached("sift_dv_write_streams"); }
uint64 sift_f2_step_budget(void) { pgshim_unreached("sift_f2_step_budget"); }
void sift_fsm_note_orphans(const RelFileLocator *loc) { pgshim_unreached("sift_fsm_note_orphans"); }
void sift_fsm_release_unpublished(Relation rel, SiftExtent *ext, int *n) { pgshim_unreached("sift_fsm_release_unpublished"); }
void sift_horizon_vacuum_read_begin(Relation index) { pgshim_unreached("sift_horizon_vacuum_read_begin"); }
void sift_horizon_vacuum_read_end(Relation index) { pgshim_unreached("sift_horizon_vacuum_read_end"); }
const char * sift_index_ident(Relation index) { pgshim_unreached("sift_index_ident"); }
bool sift_l0_lock_range(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, SiftPartitionEntry *e) { pgshim_unreached("sift_l0_lock_range"); }
bool sift_maint_step_active(void) { pgshim_unreached("sift_maint_step_active"); }
bool sift_maint_step_spent(uint64 budget) { pgshim_unreached("sift_maint_step_spent"); }
uint64 sift_manifest_commit(Relation rel, const SiftManifestEdit *edit) { pgshim_unreached("sift_manifest_commit"); }
bool sift_manifest_find_entry(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *out) { pgshim_unreached("sift_manifest_find_entry"); }
bool sift_manifest_find_entry_ver(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *out, uint64 *ver_out) { pgshim_unreached("sift_manifest_find_entry_ver"); }
void sift_manifest_lock_pair(Relation rel, uint64 a, uint64 b, bool acquire) { pgshim_unreached("sift_manifest_lock_pair"); }
uint64 sift_manifest_new_gen(Relation rel, uint32 n) { pgshim_unreached("sift_manifest_new_gen"); }
bool sift_manifest_route_check(Relation rel, uint64 part_id, const uint8 *lo, const uint8 *hi, SiftPartitionEntry *out) { pgshim_unreached("sift_manifest_route_check"); }
uint64 sift_part_appends(const RelFileLocator *locator, uint32 part_id) { pgshim_unreached("sift_part_appends"); }
SiftExtent * sift_part_blocks(const SiftPart *part, int *n) { pgshim_unreached("sift_part_blocks"); }
SiftGranuleDesc * sift_part_granule_dir(Relation rel, const SiftPart *part) { pgshim_unreached("sift_part_granule_dir"); }
void sift_part_lock_release(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE mode) { pgshim_unreached("sift_part_lock_release"); }
SiftPart * sift_part_open(Relation rel, BlockNumber header_blk, uint64 part_gen, uint32 part_id) { pgshim_unreached("sift_part_open"); }
SiftPart * sift_part_open_desc(Relation rel, const SiftPartDesc *d, uint32 part_id) { pgshim_unreached("sift_part_open_desc"); }
void sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, void *dst) { pgshim_unreached("sift_part_read_section_bytes"); }
const SiftSecDirEntry * sift_part_section(const SiftPart *part, uint16 tag) { pgshim_unreached("sift_part_section"); }
void sift_part_tail_commit_heads(Relation rel, const struct SiftPartitionEntry *entry, const SiftPartTailView *tv, const struct SiftManifestEdit *edit) { pgshim_unreached("sift_part_tail_commit_heads"); }
bool sift_part_tail_read_chain_at(const struct SiftStructRead *read, struct SiftPartitionEntry *entry, uint64 snap_manifest_ver, uint64 part_gen, SiftPartTailView *out) { pgshim_unreached("sift_part_tail_read_chain_at"); }
int sift_pend_del_append(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPendDelRec *recs, int n, uint16 waiting) { pgshim_unreached("sift_pend_del_append"); }
BlockNumber sift_pend_del_chain(Relation rel, uint64 part_id, BlockNumber below, const SiftPendDelRec *recs, int n, uint16 waiting) { pgshim_unreached("sift_pend_del_chain"); }
SiftPendDelRec * sift_pend_del_read_unsettled_ro(Relation rel, uint64 part_id, BlockNumber head, BlockNumber *settled, int *n, BlockNumber **pages, int *npages, SiftPendDelSnap *snap) { pgshim_unreached("sift_pend_del_read_unsettled_ro"); }
void sift_pend_del_release_trimmed(Relation rel, uint64 part_id, const uint8 *key_lo, BlockNumber settled, const BlockNumber *pages, int n, bool quiet) { pgshim_unreached("sift_pend_del_release_trimmed"); }
void sift_pend_del_release_until(Relation rel, uint64 part_id, BlockNumber head, BlockNumber stop) { pgshim_unreached("sift_pend_del_release_until"); }
BlockNumber sift_pend_del_settle(Relation rel, uint64 part_id, BlockNumber settled, const SiftPendDelRec *recs, int n) { pgshim_unreached("sift_pend_del_settle"); }
int sift_pend_del_settleable(Relation rel, uint64 part_id, const BlockNumber *pages, int npages, int nsettle, int *nrecs) { pgshim_unreached("sift_pend_del_settleable"); }
SiftChainStamp sift_pend_del_stamp(Relation rel, uint64 part_id, BlockNumber head, SiftPendDelScope scope) { pgshim_unreached("sift_pend_del_stamp"); }
bool sift_pend_del_tail_suffix(Relation rel, uint64 part_id, const SiftPendDelSnap *snap, const SiftPendDelRec *prefix, int nprefix, SiftPendDelRec **suffix, int *nsuffix) { pgshim_unreached("sift_pend_del_tail_suffix"); }
BlockNumber sift_pend_del_trim_settled(Relation rel, uint32 part_id, BlockNumber head, BlockNumber **released, int *nreleased) { pgshim_unreached("sift_pend_del_trim_settled"); }
uint16 sift_pend_del_wait_reason(Relation rel, bool slab_busy) { pgshim_unreached("sift_pend_del_wait_reason"); }
void sift_struct_read_begin(Relation rel, SiftStructRead *read) { pgshim_unreached("sift_struct_read_begin"); }
void sift_struct_read_end(SiftStructRead *read) { pgshim_unreached("sift_struct_read_end"); }
void sift_test_hold(int64 key) { pgshim_unreached("sift_test_hold"); }
void sift_test_phase_wait(int phase) { pgshim_unreached("sift_test_phase_wait"); }
void sift_tid_hash_probe(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint64 nrows, uint64 tid, SiftTidHashProbe *probe, SiftTidHashMatch match, void *arg) { pgshim_unreached("sift_tid_hash_probe"); }
