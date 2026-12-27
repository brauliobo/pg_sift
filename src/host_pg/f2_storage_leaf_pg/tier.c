#include "host_pg/f2_storage_leaf_pg/internal.h"

extern SiftStatus sift_pg_f2_stor_op3_io(SiftF2StorReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op3(SiftF2StorReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op4(SiftF2StorReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_stor_op5(SiftF2StorReq *r, SiftErrBuf *err);
typedef struct StWideCtx {
	Relation	rel;
	const SiftF2HostOps *host;
	SiftExtVec *v;
} StWideCtx;
static void
st_drop_row_cb(const SiftRowBuf *rb, int col, int row, void *arg)
{
	if (rb->xpay && rb->xpay[col] && rb->xpay[col][row])
		((StWideCtx *) arg)
			->host->release_wide_ref(((StWideCtx *) arg)->rel, rb->xpay[col][row], rb->xplen[col][row],
									 ((StWideCtx *) arg)->v);
}
static bool
st_drop_cols_cb(const SiftGranuleView *v pg_attribute_unused(), int col pg_attribute_unused(), uint16 row pg_attribute_unused(), const char *ref, uint32 len, void *arg) {
	((StWideCtx *) arg)->host->release_wide_ref(((StWideCtx *) arg)->rel, ref, len, ((StWideCtx *) arg)->v);
	return false;
}
static pg_attribute_always_inline void
st_op_part_tier(uint32 op, SiftF2StorReq *r) {
	int32		k = r->i32s[0];
	Relation	rel = (Relation) r->p[0];
	if (op == 3) {
		if (k == 0 || k == 1) {
			const SiftF2HostOps *host = ST_C(SiftF2Store, r->p[4])->host;
			if (host && host->release_wide_ref) {
				StWideCtx	ctx = {.rel = rel, .host = host, .v = ST_M(SiftExtVec, r->p[2])};
				k == 0 ? sift_rowbuf_visit_top_tag(ST_C(SiftRowBuf, r->p[1]), SIFT_COLTAG_WIDE_BLOB, r->i32s[1],
												   r->i32s[1] + 1, st_drop_row_cb, &ctx)
					   : (void) sift_granule_visit_wide(ST_C(SiftGranuleView, r->p[1]), 0, r->i32s[1],
														ST_C(bool, r->p[3]), r->i32s[2], r->i32s[3],
														st_drop_cols_cb, &ctx);
			}
		}
		else if (k >= 2 && k <= 5)
			r->u64s[0] = k == 2	  ? (uint64) (uintptr_t) ST_C(SiftF2Store, r->p[1])
										->host->build_col_remap(ST_C(SiftF2Store, r->p[1]), rel,
																ST_C(SiftPart, r->p[2]), CurrentMemoryContext)
						 : k == 3 ? (uint64) (uintptr_t) ST_C(SiftF2Store, r->p[1])
										->host->build_col_map(ST_C(SiftF2Store, r->p[1]), rel,
															  ST_C(SiftPart, r->p[2]), (MemoryContext) r->p[4])
						 : k == 4 ? (uint64) ST_C(SiftF2Store, r->p[1])
										->host->read_wide_blob(rel, ST_C(char, r->p[2]), r->u32s[0], JSONBOID, -1,
															   (MemoryContext) r->p[3])
								  : (uint64) ST_C(SiftF2Store, r->p[1])
										->host->needs_heap_vet(ST_C(SiftF2Store, r->p[1]),
															   ST_C(SiftColMetaPageData, r->p[2]));
		else if (k == 6 || k == 7)
			k == 6 ? sift_derived_request_for_base(rel) : sift_manifest_merge(rel, r->u64s[0], ST_C(uint8, r->p[1]), r->u64s[1], ST_C(uint8, r->p[2]));
	}
	else if (op == 30) {
		if (k == 10 || k == 12)
			k == 10 ? sift_ios_exec_slices(rel, ST_C(SiftBlockReq, r->p[1]), r->u32s[0], ST_C(SiftCopySlice, r->p[2]), ST_M(char, r->p[3]), SIFT_PT_DATA, r->u64s[0], r->u32s[1], (SiftIoMode) r->i32s[1]) : sift_colz_require(r->i32s[1], "wide block");
		else if (k == 8) {
			Buffer		buf = sift_blk_read(rel, r->u32s[0], SIFT_BUF_LOCK_SHARE);
			sift_page_expect(rel, BufferGetPage(buf), r->u32s[0], SIFT_PT_DATA, r->u64s[0], r->u32s[1]);
			memcpy(r->p[1], SiftPageGetData(BufferGetPage(buf)), SIFT_PAGE_PAYLOAD);
			UnlockReleaseBuffer(buf);
		}
		else if (k == 9) {
			const SiftPart *part = ST_C(SiftPart, r->p[1]);
			if (r->i32s[1] == 0)
				sift_ios_begin_range(ST_M(SiftExtentReadStream, r->p[2]), rel, part->extents, part->pagestart, part->hdr.total_extents, r->u64s[0], r->u64s[1], SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id, part->io_mode);
			else if (r->i32s[1] == 1) {
				Buffer		buf = sift_ios_next(ST_M(SiftExtentReadStream, r->p[2]), NULL);
				r->i32s[2] = BufferIsValid(buf);
				if (r->i32s[2]) {
					memcpy(r->p[3], SiftPageGetData(BufferGetPage(buf)), SIFT_PAGE_PAYLOAD);
					r->u32s[0] = BufferGetBlockNumber(buf);
					UnlockReleaseBuffer(buf);
				}
			}
			else
				sift_ios_end(ST_M(SiftExtentReadStream, r->p[2]));
		}
		else if (k == 11)
			sift_ios_wide_read_block(&(SiftBlockCacheKey){.locator = rel->rd_locator,
														  .header_blk = r->u32s[0],
														  .part_id = r->u32s[1],
														  .part_gen = r->u64s[0],
														  .stream_id = r->u32s[2],
														  .block_idx = r->u32s[3],
														  .cacheable = r->i32s[1] != 0,
														  .cache_put = r->i32s[2] != 0},
									 r->u32s[4], r->u32s[5], ST_M(char, r->p[1]),
									 (uint32 (*)(void *, char *, uint32)) r->p[2], r->p[3]);
	}
	else if (op == 4) {
		if (k == 0)
			SIFT_POINT(ST_C(char, r->p[0]));
		else if (k == 1 || k == 3 || k == 8 || k == 10 || k == 14)
			k == 1	 ? ((void (*)(void *, uint64, uint64, char *)) r->p[0])(r->p[1], r->u64s[0], r->u64s[1],
																			ST_M(char, r->p[2]))
			: k == 3 ? sift_preagg_cell_counts_build_sec((uint16) r->u32s[0], ST_M(SiftSecInput, r->p[0]),
														 ST_M(int, r->p[1]))
			: k == 8 ? sift_bulk_run_write(ST_M(SiftBulkRun, r->p[0]), r->u32s[0], (Page) r->p[1])
			: k == 10
				? sift_page_expect(rel, (Page) r->p[1], r->u32s[0], (uint16) r->u32s[1], r->u64s[0], r->u32s[2])
			: r->i32s[1] == 0 ? (void) (r->p[0] = sift_spool_budget(r->u64s[0]))
			: r->i32s[1] == 1 ? sift_spool_write(ST_M(SiftSpool, r->p[0]), r->p[1], (Size) r->u64s[0])
			: r->i32s[1] == 2 ? sift_spool_read(ST_M(SiftSpool, r->p[0]), r->p[1], (Size) r->u64s[0])
			: r->i32s[1] == 3 ? sift_spool_rewind(ST_M(SiftSpool, r->p[0]))
							  : sift_buffile_close((BufFile *volatile *) r->p[0]);
		else if (k == 2 || k == 4 || k == 5)
			r->i32s[1] = k == 2 ? (ST_C(SiftPartAdmission, r->p[1])->before_write
									   ? ST_C(SiftPartAdmission, r->p[1])
											 ->before_write(rel, r->u64s[0], ST_C(SiftPartAdmission, r->p[1])->arg)
									   : sift_maint_step_can_write_since(sift_f2_step_budget(), r->u64s[0], true,
																		 ST_C(SiftPartAdmission, r->p[1])->started))
						 : k == 4 ? sift_bulk_run_eligible(rel)
								  : sift_fsm_try_bulk_extent(rel, r->u32s[0], ST_M(SiftExtent, r->p[1]));
		else if (k == 6) {
			SiftPartBulkWriter *w = palloc(sizeof(*w));
			SiftBulkRun *run = r->i32s[2] ? sift_bulk_run_start_fresh(rel, ST_C(SiftExtent, r->p[1]), r->i32s[1]) : r->i32s[3] ? sift_bulk_run_begin(rel, ST_C(SiftExtent, r->p[1]), r->i32s[1]) : NULL;
			if (!run)
				sift_bulk_extend(rel, ST_C(SiftExtent, r->p[1]), r->i32s[1]);
			sift_bulk_begin(w, rel);
			r->p[2] = w;
			r->p[3] = run;
		}
		else if (k == 7) {
			r->i32s[1] = r->p[1] && sift_bulk_run_fresh(ST_M(SiftBulkRun, r->p[1]), r->u32s[0]);
			r->p[2] = (char *) (r->i32s[1] ? sift_bulk_run_page(ST_M(SiftBulkRun, r->p[1])) : sift_bulk_page(ST_M(SiftPartBulkWriter, r->p[0]), r->u32s[0]));
		}
		else if (k == 9) {
			sift_bulk_end(ST_M(SiftPartBulkWriter, r->p[0]));
			if (r->p[1])
				sift_bulk_run_end(ST_M(SiftBulkRun, r->p[1]));
		}
		else if (k == 11) {
			off_t		o = 0;
			BufFileTell((BufFile *) r->p[0], &r->i32s[1], &o);
			BufFileWrite((BufFile *) r->p[0], r->p[1], (Size) r->u64s[0]);
			r->i64s[0] = (int64) o;
		}
		else if (k == 12) {
			int32		s = r->i32s[1];
			if (s == 0 || s == 1 || s == 2)
				r->p[1] = s == 0 ? (void *) DatumGetJsonbP(PointerGetDatum(r->p[0])) : s == 1 ? (void *) sift_dyn_deserialize(r->p[0], r->u64s[0]) : (void *) sift_dyn_builder_create(ST_C(SiftDynConfig, r->p[0]));
			else if (s == 3)
				sift_dyn_builder_free(ST_M(SiftDynBuilder, r->p[0]));
			else if (s == 4) {
				MemoryContext cur = CurrentMemoryContext;
				SiftDynPart *dp = sift_dyn_builder_finish(ST_M(SiftDynBuilder, r->p[0]));
				MemoryContextSwitchTo((MemoryContext) r->p[1]);
				r->p[2] = r->i32s[2] ? sift_dyn_serialize_zones(dp, &r->u64s[0]) : sift_dyn_serialize(dp, &r->u64s[0]);
				MemoryContextSwitchTo(cur);
				sift_dyn_part_free(dp);
			}
			else
				sift_dyn_builder_add_jsonb(ST_M(SiftDynBuilder, r->p[0]), ST_M(Jsonb, r->p[1]));
		}
		else if (k == 13) {
			Jsonb	   *jb = ST_M(Jsonb, r->p[1]);
			JsonbValue	v;
			JsonbExtractScalar(&jb->root, &v)
				? sift_dyn_builder_put_jbv(ST_M(SiftDynBuilder, r->p[0]), ST_C(char, r->p[2]), r->u32s[0], &v)
				: sift_dyn_builder_put_raw_json(ST_M(SiftDynBuilder, r->p[0]), ST_C(char, r->p[2]), r->u32s[0],
												JsonContainerIsArray(&jb->root) ? SIFT_DYN_ARRAY : SIFT_DYN_OBJECT,
												(const char *) &jb->root, VARSIZE_ANY_EXHDR(jb));
		}
	}
	else if (op == 5) {
		SiftTierPolicy pol;
		SiftTierErr terr = {0};
		char		key[160];
		if (k == 0)
			r->p[1] = (void *) sift_tier_refs(rel, &r->i32s[1]);
		else if (k == 1) {
			sift_tier_policy_by_id(rel, ST_C(SiftTierPartRef, r->p[1])->policy_id, &pol);
			sift_tier_ref_key(key, sizeof(key), pol.scope_id, ST_C(SiftTierPartRef, r->p[1]));
			r->i32s[1] = (int32) sift_tier_check_object(sift_tier_backend(&pol), key, ST_C(SiftTierPartRef, r->p[1]), &terr);
			strlcpy(ST_M(char, r->p[2]), terr.msg, (Size) r->u64s[0]);
		}
		else if (k == 2) {
			strlcpy(terr.msg, ST_C(char, r->p[0]), sizeof(terr.msg));
			sift_tier_raise((SiftTierStatus) r->i32s[1], &terr, ST_C(char, r->p[1]));
		}
		else if (k == 3) {
			SiftTierPartRef ref;
			SiftTierRemote *rem = NULL;
			SiftTierStatus tst;
			if (!sift_tier_ref_find(rel, r->u64s[0], &ref))
				SIFT_DAMAGE_DATA(rel, errmsg("sift index \"%s\": part %llu is in object storage and the tier directory has no ref for it", RelationGetRelationName(rel), (unsigned long long) r->u64s[0]));
			sift_tier_policy_by_id(rel, ref.policy_id, &pol);
			sift_tier_ref_key(key, sizeof(key), pol.scope_id, &ref);
			if ((tst = sift_tier_remote_open(&(SiftTierVia) {.be = sift_tier_backend(&pol), .cache = sift_tier_cache(&pol)}, key, &ref, &rem, &terr)) != SIFT_TIER_OK)
				sift_tier_raise(tst, &terr, "cannot open a part in object storage");
			*r = (SiftF2StorReq) {.p = {rel, (void *) rem->image, rem}, .u32s = {rem->hdr.header_len, rem->ref.part_id}};
		}
		else if (k == 4 || k == 5) {
			sift_tier_policy_by_id(rel, k == 4 ? ST_M(SiftTierRemote, r->p[1])->ref.policy_id : r->u32s[0], &pol);
			{
				SiftTierVia via = {.be = sift_tier_backend(&pol), .cache = sift_tier_cache(&pol)};
				if (k == 4) {
					SiftTierStatus tst =
						r->i32s[1] == 0
							? (r->p[2] = sift_tier_pf_open(&via, ST_M(SiftTierRemote, r->p[1])), SIFT_TIER_OK)
						: r->i32s[1] == 2 ? sift_tier_remote_read_ranges(&via, ST_M(SiftTierRemote, r->p[1]),
																		 ST_C(SiftByteRange, r->p[2]), r->i32s[2],
																		 ST_M(char, r->p[3]), &terr)
										  : sift_tier_remote_read(&via, ST_M(SiftTierRemote, r->p[1]), r->u64s[0],
																  r->u64s[1], r->p[2], &terr);
					if (tst != SIFT_TIER_OK)
						sift_tier_raise(tst, &terr, r->i32s[1] == 2 ? "cannot read ranges of a part in object storage" : "cannot read a part in object storage");
				}
				else if (via.be->ops->get_batch) {
					char		names[SIFT_TIER_FETCH_BATCH][160];
					const char *keys[SIFT_TIER_FETCH_BATCH];
					SiftTierStatus tst;
					for (int i = 0; i < r->i32s[1]; i++)
						sift_tier_ref_key(names[i], sizeof(names[i]), pol.scope_id, &ST_C(SiftTierPartRef, r->p[1])[i]);
					for (int i = 0; i < r->i32s[1]; i++)
						keys[i] = names[i];
					if ((tst = sift_tier_cache_prime(via.cache, via.be, keys, ST_C(SiftTierPartRef, r->p[1]), r->i32s[1], &terr)) != SIFT_TIER_OK)
						sift_tier_raise(tst, &terr, "cannot open parts in object storage");
				}
			}
		}
	}
}


ST_OP_WRAP(sift_pg_f2_stor_op3_io, st_op_part_tier(30, r))
ST_OP_WRAP(sift_pg_f2_stor_op3, st_op_part_tier(3, r))
ST_OP_WRAP(sift_pg_f2_stor_op4, st_op_part_tier(4, r))
ST_OP_WRAP(sift_pg_f2_stor_op5, st_op_part_tier(5, r))
