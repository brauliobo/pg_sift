#include "postgres.h"
#include "table/f2/ffi.h"
#include "core/pg.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/xact.h"
#include "commands/progress.h"
#include "commands/vacuum.h"
#include "common/hashfn.h"
#include "fmgr.h"
#include "nodes/value.h"
#include "pgstat.h"
#include "postmaster/autovacuum.h"
#include "storage/buffile.h"
#include "storage/condition_variable.h"
#include "storage/fd.h"
#include "storage/lmgr.h"
#include "storage/proc.h"
#include "storage/sharedfileset.h"
#include "utils/inval.h"
#include "utils/resowner.h"
#include "utils/snapmgr.h"
#include "utils/wait_event.h"
#include "col/ffi.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/f2.h"
#include "col/f2/ffi.h"
#include "col/f2/scope/ffi.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/f2b_hooks_int.h"
#include "col/f2/scope/int.h"
#include "col/f2/store/store.h"
#include "col/f2/journal.h"
#include "col/f2/vacuum/ffi.h"
#include "col/granule/filter.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/f2/manifest/ffi.h"
#include "core/limits.h"
#include "core/maint/maint.h"
#include "core/maint/pacer.h"
#include "core/par/ffi.h"
#include "core/scan_types.h"
#include "core/shm/ffi.h"
#include "core/shm/port.h"
#include "core/sift.h"
#include "host_pg/ffi_pg.h"
#include "table/ffi.h"

static inline void
sift_scope_spill_init(SiftScopeSpill *s, BufFile *file, MemoryContext mcxt, const char *name)
{
	sift_scope_spill_init_blk(s, file, mcxt, name, sift_limit(scope_spill_blk, SIFT_SCOPE_SPILL_BLK),
							  SIFT_SCOPE_SPILL_SLOTS_DEFAULT);
}

#define PG_LEAF(signature, ...) \
    extern signature; signature { SiftStatus status; SIFT_HOST_TRY(error, status) { __VA_ARGS__ } SIFT_HOST_CATCH(); return status; }

PG_LEAF(SiftStatus sift_f2s_pg_call_added_cube(int64 i0, void *p0, void *p1, void *p2, void *p3, uint64 *out_u1,
											   SiftErrBuf *error),
		bool (*fn)(void *, int64, SiftScopeSpan, SiftScopeCubeAcc *);
		memcpy(&fn, &p0, sizeof(fn));
		(*out_u1) = fn(p1, i0, *(const SiftScopeSpan *) p2, (SiftScopeCubeAcc *) p3);)
PG_LEAF(SiftStatus sift_f2s_pg_owns(int64 i0, int64 i1, void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = ((SiftF2Scope *) p0)->entity.owns(((SiftF2Scope *) p0)->entity.arg, i0, i1);)
PG_LEAF(SiftStatus sift_f2s_pg_alloc_set_context_create_internal(void *p0, void *p1, uint64 u1, void **out_p2,
																 SiftErrBuf *error),
		(*out_p2) = (u1 != 0 ? AllocSetContextCreateInternal((MemoryContext) p0, (const char *) p1,
															 ALLOCSET_SMALL_SIZES)
							 : sift_mem_allocset_create((MemoryContext) p0, (const char *) p1));)
PG_LEAF(SiftStatus sift_f2s_pg_mem_allocset_exact_create(void *p0, void *p1, void **out_p2, SiftErrBuf *error), (*out_p2) = sift_mem_allocset_exact_create((MemoryContext) p0, (const char *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_cache_create_context_in(void *p0, void **out_p2, SiftErrBuf *error), (*out_p2) = sift_cache_create_context_in(CurrentMemoryContext, (const char *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_delete_release(void *p0, SiftErrBuf *error), sift_mem_delete_release((MemoryContext) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_memory_context_delete(void *p0, SiftErrBuf *error), MemoryContextDelete((MemoryContext) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_memory_context_reset(void *p0, SiftErrBuf *error), MemoryContextReset((MemoryContext) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_memory_context_alloc_huge(uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error),
		void *p = sift_pg_resize_huge(CurrentMemoryContext, NULL, (Size) u1);
		if (u2 != 0)
			memset(p, 0, (Size) u1);
		(*out_p0) = p;)
PG_LEAF(SiftStatus sift_f2s_pg_repalloc_huge(void *p0, uint64 u1, void **out_p0, SiftErrBuf *error), (*out_p0) = sift_pg_resize_huge(CurrentMemoryContext, p0, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_alloc(void *p0, void *p1, uint64 u1, void **out_p2, SiftErrBuf *error),
		(*out_p2) = p0 != NULL ? sift_mem_alloc((SiftMemTracker *) p0, (MemoryContext) p1, (Size) u1)
							   : MemoryContextAlloc((MemoryContext) p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_init(int64 i0, void *p0, void *p1, SiftErrBuf *error), sift_mem_init((SiftMemTracker *) p0, (const char *) p1, CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, (int) i0);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_init_sub(void *p0, void *p1, void *p2, uint64 u1, SiftErrBuf *error), sift_mem_init_sub((SiftMemTracker *) p0, (const char *) p1, (MemoryContext) p2, false, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_used_fuse_par_merge_worker(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = (uint64) sift_mem_used((SiftMemTracker *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_end(void *p0, SiftErrBuf *error), sift_mem_end((SiftMemTracker *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_init_string_info(void *p0, SiftErrBuf *error), initStringInfo((StringInfo) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_explain_property_uinteger(void *p0, void *p1, uint64 u1, SiftErrBuf *error), ExplainPropertyUInteger((const char *) p1, NULL, u1, (ExplainState *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_explain_property_text(void *p0, void *p1, void *p2, SiftErrBuf *error), ExplainPropertyText((const char *) p1, (const char *) p2, (ExplainState *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_explain_open_group(void *p0, void *p1, SiftErrBuf *error), ExplainOpenGroup((const char *) p1, (const char *) p1, true, (ExplainState *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_explain_close_group(void *p0, void *p1, SiftErrBuf *error), ExplainCloseGroup((const char *) p1, (const char *) p1, true, (ExplainState *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_new_file(void *p0, void *p1, void **out_p3, SiftErrBuf *error),
		MemoryContext old = p0 != NULL ? MemoryContextSwitchTo((MemoryContext) p0) : NULL;
		(*out_p3) = BufFileCreateTemp(false);
		if (old != NULL)
			MemoryContextSwitchTo(old);
		if (p1 != NULL)(void) sift_mem_used((SiftMemTracker *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_fs_create(void *p0, void *p1, void *p2, uint64 u1, void **out_p3, SiftErrBuf *error),
		MemoryContext old = p0 != NULL ? MemoryContextSwitchTo((MemoryContext) p0) : NULL;
		FileSet *fs = u1 != 0 ? &((SharedFileSet *) p1)->fs : (FileSet *) p1;
		(*out_p3) = BufFileCreateFileSet(fs, (const char *) p2);
		if (old != NULL) MemoryContextSwitchTo(old);)
PG_LEAF(SiftStatus sift_f2s_pg_fs_open(void *p0, void *p1, void *p2, uint64 u1, void **out_p3, SiftErrBuf *error),
		MemoryContext old = p0 != NULL ? MemoryContextSwitchTo((MemoryContext) p0) : NULL;
		FileSet *fs = u1 != 0 ? &((SharedFileSet *) p1)->fs : (FileSet *) p1;
		(*out_p3) = BufFileOpenFileSet(fs, (const char *) p2, O_RDONLY, false);
		if (old != NULL) MemoryContextSwitchTo(old);)
PG_LEAF(SiftStatus sift_f2s_pg_buffile_write(void *p0, void *p1, uint64 u1, SiftErrBuf *error), BufFileWrite((BufFile *) p0, p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_buf_file_read_exact(void *p0, void *p1, uint64 u1, SiftErrBuf *error), BufFileReadExact((BufFile *) p0, p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_buf_file_export_file_set(void *p0, uint64 u1, SiftErrBuf *error),
		BufFile *volatile p = *(BufFile **) p0;
		if (u1 == 2 && p != NULL)
			BufFileExportFileSet(p);
			if (u1 == 1)
			sift_buffile_close_unwind(&p);
		else if (p != NULL || u1 == 0)
			sift_buffile_close(&p);
		*(BufFile **) p0 = p;)
PG_LEAF(SiftStatus sift_f2s_pg_file_set_create(void *p0, void *p1, int64 *out_i0, SiftErrBuf *error), (*out_i0) = FileSetCreate((FileSet *) p0, (const char *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_file_set_open(void *p0, void *p1, int64 *out_i0, SiftErrBuf *error), (*out_i0) = FileSetOpen((FileSet *) p0, (const char *) p1, O_RDONLY);)
PG_LEAF(SiftStatus sift_f2s_pg_check_for_interrupts(int64 i0, int64 i1, void *p0, uint64 u1, uint64 u3,
													SiftErrBuf *error),
		CHECK_FOR_INTERRUPTS();
		if (u3 != 0 ? (FileWrite((File) i0, p0, (Size) u1, (off_t) i1, WAIT_EVENT_BUFFILE_WRITE) != (int) u1)
					: (FileRead((File) i0, p0, (Size) u1, (off_t) i1, WAIT_EVENT_BUFFILE_READ) != (int) u1))
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg(u3 != 0 ? "could not write scope pair page: %m"
																	  : "could not read scope pair page: %m")));)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_init(void *p0, void *p1, void *p2, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_init(w, (BufFile *) p1, (MemoryContext) p2, "scope summary");)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_append(void *p0, void *p1, uint64 u1, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_append(w, p1, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_seal(void *p0, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_seal(w);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_seek(void *p0, uint64 u1, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_seek(w, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_position(void *p0, void *p1, uint64 u1, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_position(w, (BufFile *) p1, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_read(void *p0, void *p1, uint64 u1, uint64 u2, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_read(w, u1, u2, p1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_free(void *p0, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_free(w);)
PG_LEAF(SiftStatus sift_f2s_pg_colz_require(int64 i0, void *p0, SiftErrBuf *error), sift_colz_require((int) i0, (const char *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_opt_stream_verify_v2(void *p0, void *p1, uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = sift_opt_stream_verify_v2((const SiftScopeSection *) p0, (const SiftScopeSection *) p1, (uint32) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_write(void *p0, void *p1, uint64 u1, SiftErrBuf *error), sift_spool_write((SiftSpool *) p0, p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_rewind(void *p0, SiftErrBuf *error), sift_spool_rewind((SiftSpool *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_read(void *p0, void *p1, uint64 u1, SiftErrBuf *error), sift_spool_read((SiftSpool *) p0, p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_budget(uint64 u1, void **out_p0, SiftErrBuf *error), (*out_p0) = sift_spool_budget((Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_close(void *p0, SiftErrBuf *error), sift_spool_close((SiftSpool *) p0);)
PG_LEAF(
	SiftStatus sift_f2s_pg_xid_to_fxid(int64 i0, void *p0, void *p1, void *p2, void *p3, void *p4, uint64 u1,
									   uint64 u2, uint64 u3, uint64 u4, uint64 u5, SiftErrBuf *error),
	Relation rel = (Relation) p0;
	SiftSecFill fill;
	SiftSecInput sec = {.tag = (uint16) u2, .flags = (uint16) u3, .data = p1, .len = u4, .fill_arg = p3};
	SiftPartIn in = {.part_gen = u1,
					 .granule_rows = SIFT_GRANULE_ROWS,
					 .inline_extent_cap = -1,
					 .min_xid = sift_xid_to_fxid(FrozenTransactionId),
					 .max_xid = sift_xid_to_fxid(FrozenTransactionId),
					 .bulk_tail = u5 != 0};
	if (i0 < 0) {
		memcpy(&fill, &p2, sizeof(fill));
		sec.fill = fill;
		in.sections = &sec;
		in.nsections = 1;
		*(SiftPartDesc *) p4 = sift_part_write(rel, &in);
	} else {
		BufferAccessStrategy ring = GetAccessStrategy(BAS_BULKWRITE), prev = sift_maint_ring;
		SiftPartDesc d = {0};
		in.flags = SIFT_PART_FLAG_SCOPE;
		in.nrows = (uint32) u2;
		in.sections = (const SiftSecInput *) p1;
		in.nsections = (int) i0;
		sift_maint_ring = ring;
		PG_TRY();
		{
			d = sift_part_write(rel, &in);
		}
		PG_CATCH();
		{
			sift_maint_ring = prev;
			FreeAccessStrategy(ring);
			sift_fsm_note_orphans(&rel->rd_locator);
			PG_RE_THROW();
		}
		PG_END_TRY();
		sift_maint_ring = prev;
		FreeAccessStrategy(ring);
		*(SiftPartDesc *) p2 = d;
	})
PG_LEAF(SiftStatus sift_f2s_pg_part_set_read_page_w5a_part_set_read_page(void *p0, void *p1, uint64 u1, uint64 u2,
																		 void **out_p1, uint64 *out_u2,
																		 SiftErrBuf *error),
		*out_u2 = u2;
		*out_p1 = p1;
		SiftPart *part = (SiftPart *) p0;
		if (u1 != 0)(((*out_p1) = part->read_page), ((*out_u2) = part->read_page_mask),
					 sift_part_set_read_page(part, palloc0(sizeof(*part->read_page)), 0));
		else sift_part_set_read_page(part, (SiftPartReadPage *) (*out_p1), (uint8) (*out_u2));)
PG_LEAF(SiftStatus sift_f2s_pg_manifest_new_gen(void *p0, uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = sift_manifest_new_gen((Relation) p0, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_manifest_read_parts(void *p0, void *p1, int64 *out_i0, void **out_p2,
												   SiftErrBuf *error),
		int np = 0;
		(*out_p2) = sift_manifest_read_parts((Relation) p0, (const SiftPartitionEntry *) p1, &np);
		(*out_i0) = np;)
PG_LEAF(SiftStatus sift_f2s_pg_manifest_read_range(void *p0, void *p1, SiftErrBuf *error), *(SiftManifestRead *) p1 = sift_manifest_read_range((Relation) p0, NULL, NULL);)
PG_LEAF(SiftStatus sift_f2s_pg_tail_write_preferred(int64 i0, void *p0, void *p1, void *p2, void *p3,
													SiftErrBuf *error),
		void (*cb)(void *);
		memcpy(&cb, &p2, sizeof(cb));
		sift_tail_write_preferred((Relation) p0, (const SiftExtent *) p1, (int) i0, cb, p3);)
PG_LEAF(SiftStatus sift_f2s_pg_horizon_u64(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = U64FromFullTransactionId(sift_horizon((Relation) p0));)
PG_LEAF(SiftStatus sift_f2s_pg_horizon_vacuum_read_begin(void *p0, SiftErrBuf *error), sift_horizon_vacuum_read_begin((Relation) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_xact_touch_bridge_pin_rel(void *p0, uint64 *out_u1, uint64 *out_u2,
														 SiftErrBuf *error),
		Relation rel = (Relation) p0;
		sift_xact_touch();
		sift_horizon_vacuum_read_pin(rel);
		memcpy(&(*out_u1), &rel->rd_lockInfo.lockRelId, sizeof(LockRelId));
		(*out_u2) = GetCurrentSubTransactionId();)
PG_LEAF(SiftStatus sift_f2s_pg_horizon_read_guard(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = sift_horizon_read_guard((Relation) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_vacuum_delay_point(SiftErrBuf *error), sift_vacuum_delay_point();)
PG_LEAF(SiftStatus sift_f2s_pg_f2_pace_pay(SiftErrBuf *error), sift_f2_pace_pay();)
