# The tests of Format 2 and its helpers that include the sources they cover (SIFT_S49_STANDALONE) and link no library of src/: the symbols of the server they
# do not run link as stubs that trap (AUTOSTUB), so that a test that reaches one fails. col/f2/preagg_join links its source.
XFLAGS_BASE = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function

F2_TESTS = core/xid_cache col/f2/tier_cache col/f2/tier_curl col/f2/tier_policy table/f2/col_delta_merge table/f2/lock/mx_lowered col/f2/vis_snapshots col/f2/compact/adopt col/f2/del/delvec_big col/f2/tid_point_ceilings col/f2/vac_sparse table/f2/col_delta_cap table/f2/vac_order_scale col/f2/compact/epoch col/f2/compact/hybrid_class col/f2/compact/hybrid_inputs col/f2/pred_in_hash col/f2/proj/overlay col/f2/proj/scan_rowbuf_cx col/f2/part/idx col/f2/tier_coalesce col/f2/delta_move_decode

F2_TESTS += col/f2/build/stream_row_elems col/f2/build/stage_claims col/f2/build_regress col/f2/build_summary col/f2/build_stage_perf
F2_TESTS += col/f2/preagg/delta_fact col/f2/preagg/wire_compat col/f2/preagg/family_meta_compat col/f2/preagg/v2_soa_fact col/f2/preagg/derived_list_veto col/f2/preagg/derived_repack col/f2/preagg/elem_priority col/f2/preagg_hybrid_safety
F2_TESTS += col/f2/scope/cow
F2_TESTS += col/f2/compact/hybrid_dict col/f2/hybrid_join col/f2/wide_visit col/f2/delvec_preagg_keystore
F2_TESTS += col/f2/f24_exact_validation col/f2/f24_d_compact_encodings

TESTS += col/f2/preagg_join col/f2/preagg_buckets col/f2/prefetch_plan $(F2_TESTS)
AUTOSTUB += col/f2/preagg_join $(F2_TESTS)
PREAGG_SKETCH =
PDL_BRIDGE =
PREAGG_BUILD = $(PDL_BRIDGE) host_pg/f2_storage_leaf_pg.c $(PREAGG_SKETCH)

LIB_col/f2/preagg_join = $(PDL_BRIDGE) host_pg/f2_storage_leaf_pg.c
XFLAGS_col/f2/preagg_join = -DSIFT_TESTING
LIB_col/f2/preagg_buckets = $(PDL_BRIDGE)
LIB_core/xid_cache = host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c
LIB_col/f2/prefetch_plan =
LIB_col/f2/vis_snapshots = host_pg/f2_del_uniq_pg.c host_pg/f2_storage_leaf_pg.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c
LIB_col/f2/vac_sparse = host_pg/f2_storage_leaf_pg.c host_pg/f2_store_tier_pg_b.c host_pg/core_f2_pg_leaf.c host_pg/core_f2_pg_rt.c
$(foreach t,$(F2_TESTS),$(eval XFLAGS_$(t) = $(XFLAGS_BASE)))
XFLAGS_col/f2/tier_cache += -Wno-format-truncation
XFLAGS_col/f2/tier_coalesce += -Wno-format-truncation
XFLAGS_col/f2/tier_policy += -Wno-format-truncation
LIB_col/f2/del/delvec_big = host_pg/f1_pg_order_write.c host_pg/f2_del_uniq_pg.c host_pg/f2_storage_leaf_pg.c host_pg/f2_build_l0_pg.c host_pg/col_misc_gran_pg.c host_pg/col_granule_ext.c host_pg/core_f2_pg_leaf.c host_pg/core_f2_pg_rt.c host_pg/core_entry_pg.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c host_pg/primitives.c
LIB_col/f2/compact/adopt = host_pg/f2_storage_leaf_pg.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c host_pg/primitives.c
LIB_col/f2/tid_point_ceilings = host_pg/f2_storage_leaf_pg.c host_pg/core_entry_pg.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c
SCOPE_CUBE_BASE = $(F2_CUBE_READ)

LIB_col/f2/delvec_preagg_keystore = $(PREAGG_BUILD) host_pg/f1_pg_order_write.c host_pg/f2_del_uniq_pg.c host_pg/f2_storage_leaf_pg.c host_pg/f2_build_l0_pg.c host_pg/col_misc_gran_pg.c host_pg/col_granule_ext.c host_pg/col_keystore.c host_pg/core_f2_pg_leaf.c host_pg/core_f2_pg_rt.c host_pg/core_entry_pg.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c host_pg/primitives.c

LIB_col/f2/build/stream_row_elems = host_pg/f1_pg_order_write.c host_pg/f2_build_l0_pg.c host_pg/f2_storage_leaf_pg.c host_pg/col_misc_gran_pg.c host_pg/f2_root_pg_ext.c host_pg/primitives.c

LIB_col/f2/build/stage_claims = host_pg/f1_pg_order_write.c host_pg/f2_build_l0_pg.c host_pg/f2_storage_leaf_pg.c host_pg/f2_root_pg.c $(PDL_BRIDGE) host_pg/f2_del_uniq_pg.c host_pg/col_misc_gran_pg.c host_pg/col_granule_ext.c host_pg/col_granule_core.c host_pg/core_f2_pg_leaf.c host_pg/core_f2_pg_rt.c host_pg/core_entry_pg.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c host_pg/f2_root_pg_ext.c host_pg/primitives.c

LIB_col/f2/preagg/delta_fact = $(PREAGG_BUILD)
LIB_col/f2/preagg/wire_compat = $(PREAGG_BUILD)
LIB_col/f2/preagg/v2_soa_fact = $(PREAGG_BUILD)
LIB_col/f2/build_regress = $(PREAGG_BUILD) host_pg/f2_build_l0_pg.c host_pg/core_f2_pg_leaf.c host_pg/core_f2_pg_rt.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c host_pg/primitives.c

$(B)/col/f2/stream_tranche.o: $(B)/gen/core/code_id.h


LIB_col/f2/hybrid_join = $(CODEC_SRC) $(AGG_KERNELS) host_pg/f1_pg_order_write.c host_pg/f2_build_l0_pg.c host_pg/f2_store_tier_pg_b.c host_pg/f2_root_pg.c $(PDL_BRIDGE) host_pg/col_misc_gran_pg.c host_pg/col_granule_ext.c host_pg/col_granule_core.c host_pg/f2_storage_leaf_pg.c host_pg/core_f2_pg_leaf.c host_pg/core_f2_pg_rt.c host_pg/core_entry_pg.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c host_pg/f2_root_pg_ext.c host_pg/primitives.c
FX_col/f2/hybrid_join = $(CPU)
$(B)/col/f2/hybrid_join: LDFLAGS += -Wl,--wrap=sift_r3_part_write


LIB_col/f2/build_summary = host_pg/f1_pg_order_write.c host_pg/f2_build_l0_pg.c host_pg/col_misc_gran_pg.c host_pg/primitives.c
LIB_col/f2/build_stage_perf = host_pg/f1_pg_order_write.c host_pg/f2_build_l0_pg.c host_pg/col_misc_gran_pg.c host_pg/primitives.c


TESTS += col/f2/sip_cost
AUTOSTUB += col/f2/sip_cost
LIB_col/f2/sip_cost = $(SIMD_CPU) $(AGG_KERNELS) agg/inset/host.c agg/inset/util_host.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c host_pg/plan_bridge_pg.c host_pg/plan_bridge_pg_ext.c host_pg/plan_bridge_pg_sift.c host_pg/plan_bridge_pg_cte.c host_pg/plan_bridge_pg_jstar.c host_pg/plan_bridge_pg_scope.c host_pg/plan_maint_pg.c
FX_col/f2/sip_cost = $(SIMD_FX) $(B)/agg/sip_host.o


TESTS += agg/cost/card_int_range
AUTOSTUB += agg/cost/card_int_range
LIB_agg/cost/card_int_range = host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c host_pg/plan_bridge_pg.c host_pg/plan_bridge_pg_ext.c host_pg/plan_bridge_pg_sift.c host_pg/plan_bridge_pg_cte.c host_pg/plan_bridge_pg_jstar.c host_pg/plan_bridge_pg_scope.c

LIB_col/f2/compact/hybrid_dict = $(CODEC_SRC) $(AGG_KERNELS) host_pg/col_misc_gran_pg.c host_pg/col_granule_ext.c host_pg/col_granule_core.c host_pg/f2_store_tier_pg_b.c host_pg/f2_storage_leaf_pg.c host_pg/f2_root_pg_ext.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c
FX_col/f2/compact/hybrid_dict = $(CPU)

LIB_col/f2/compact/hybrid_inputs = host_pg/f1_pg_order_write.c host_pg/f2_store_tier_pg_b.c host_pg/f2_root_pg.c host_pg/f2_storage_leaf_pg.c host_pg/col_misc_gran_pg.c host_pg/core_f2_pg_leaf.c host_pg/core_f2_pg_rt.c host_pg/core_entry_pg.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c
$(B)/lib/col/f2/compact/plan_due.o: CFLAGS += -DSIFT_TESTING
LIB_col/f2/tier_cache = col/f2/tier/cache.c col/f2/tier/cache_io.c host_pg/f2_store_tier_pg_b.c col/f2/tier/filecache.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c $(CACHEBUDGET_LIB)
LIB_col/f2/tier_coalesce = $(LIB_col/f2/tier_cache)
LIB_col/f2/tier_curl = host_pg/f2_store_tier_pg_b.c host_pg/f2_pg_prims.c host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c
LIB_col/f2/tier_policy = $(CACHEBUDGET_LIB) host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c
$(B)/lib/host_pg/shm_dsmreg_pg.o: CFLAGS += -I$(B)/gen
$(B)/lib/host_pg/shm_dsmreg_pg.o: $(B)/gen/core/code_id.h

TESTS += col/f2/check_aux
AUTOSTUB += col/f2/check_aux
XFLAGS_col/f2/check_aux = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function
LIB_col/f2/check_aux = $(PREAGG_SKETCH) $(PDL_BRIDGE) host_pg/f2_storage_leaf_pg.c

LIB_col/f2/preagg_hybrid_safety = $(PREAGG_BUILD) host_pg/f2_store_tier_pg_b.c host_pg/f2_storage_leaf_pg.c


FX_col/f2/journal_flush = $(B)/col/f2/journal_flush_stubs.o $(FX_CRC)
LIB_table/f2/col_delta_cap = host_pg/core_f2_pg_leaf.c host_pg/core_f2_pg_rt.c
LIB_table/f2/lock/mx_lowered = host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c host_pg/table_f2_pg.c

TESTS += col/scope/journal_pending
AUTOSTUB += col/scope/journal_pending
LIB_col/scope/journal_pending = host_pg/core_entry_pg.c

TESTS += col/f2/preagg/dist_values
AUTOSTUB += col/f2/preagg/dist_values
LIB_col/f2/preagg/dist_values = $(PDL_BRIDGE)

TESTS += col/f2/preagg/distinct
AUTOSTUB += col/f2/preagg/distinct
LIB_col/f2/preagg/distinct = $(PDL_BRIDGE)


LIB_col/f2/preagg/elem_priority = $(PREAGG_BUILD)
LIB_col/f2/wide_visit = $(GRANULE_LIB)
FX_col/f2/wide_visit = $(GRANULE_FX)


TESTS += col/f2/preagg/merge
AUTOSTUB += col/f2/preagg/merge
XFLAGS_col/f2/preagg/merge = -DSIFT_TESTING
LIB_col/f2/preagg/merge = $(PREAGG_BUILD) host_pg/core_rt_pg.c host_pg/core_rt_pg_ext.c

TESTS += col/f2/preagg/path
AUTOSTUB += col/f2/preagg/path
LIB_col/f2/preagg/path = $(PDL_BRIDGE)

LIB_col/f2/scope/cow = host_pg/f2_scope_pg_a.c
LIB_col/f2/f24_exact_validation = $(SCOPE_CUBE_BASE) host_pg/f2_root_pg.c host_pg/f2_scope_pg_a.c host_pg/f2_scope_pg_b.c
LIB_col/f2/f24_d_compact_encodings = $(SCOPE_CUBE_BASE) host_pg/f2_root_pg.c

LIB_col/f2/preagg/family_meta_compat = host_pg/f2_storage_leaf_pg.c $(PDL_BRIDGE)

CRC_TESTS = col/f2/build_regress col/f2/check_aux col/f2/compact/hybrid_dict col/f2/del/delvec_big col/f2/delvec_preagg_keystore \
 col/f2/hybrid_join col/f2/preagg/wire_compat col/f2/preagg/family_meta_compat
$(foreach t,$(CRC_TESTS),$(eval FX_$(t) += $(FX_CRC)))

CONTEXT_TESTS = col/f2/f24_d_compact_encodings col/f2/f24_exact_validation \ \ \
$(foreach t,$(CONTEXT_TESTS),$(eval FX_$(t) += $(FX_CONTEXT)))

PREAGG_SOA_TESTS = col/f2/preagg_join col/f2/delvec_preagg_keystore col/f2/preagg/delta_fact \
 col/f2/preagg/wire_compat col/f2/preagg/v2_soa_fact col/f2/build_regress \
 col/f2/check_aux col/f2/preagg_hybrid_safety col/f2/preagg/dist_values \
 col/f2/preagg/distinct col/f2/preagg/elem_priority col/f2/preagg/merge
$(foreach t,$(PREAGG_SOA_TESTS),$(eval LIB_$(t) += $$(COL_KERNELS) $$(filter-out bm25/bitmap/bitmap.c,$$(BITMAP_KERNELS)))$(eval FX_$(t) += $$(CPU)))

PART_WRITE_STUB_TESTS = col/f2/del/delvec_big col/f2/delvec_preagg_keystore col/f2/build/stream_row_elems col/f2/build/stage_claims col/f2/hybrid_join
$(foreach t,$(PART_WRITE_STUB_TESTS),$(eval FX_$(t) += $(B)/col/f2/part_write_stubs.o))

TESTS += col/f2/mstats_fences
LIB_col/f2/mstats_fences =
