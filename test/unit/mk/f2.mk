# The tests of Format 2 and its helpers that include the sources they cover (SIFT_S49_STANDALONE) and link no library of src/: the symbols of the server they
# do not run link as stubs that trap (AUTOSTUB), so that a test that reaches one fails. col/f2/preagg_join links its source.
XFLAGS_BASE = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function

F2_TESTS = core/xid_cache col/f2/tier_cache col/f2/tier_curl col/f2/tier_policy table/f2/col_delta_merge table/f2/lock/mx_lowered col/f2/vis_snapshots table/f2/col_delta_cap table/f2/vac_order_scale col/f2/compact/epoch col/f2/compact/hybrid_class col/f2/pred_in_hash col/f2/proj/overlay col/f2/proj/scan_rowbuf_cx col/f2/part/idx col/f2/tier_coalesce col/f2/delta_move_decode

F2_TESTS += col/f2/build/stream_row_elems col/f2/build/stage_claims col/f2/build_summary
F2_TESTS += col/f2/preagg/wire_compat col/f2/preagg/family_meta_compat col/f2/preagg/v2_soa_fact col/f2/preagg/derived_repack col/f2/preagg/elem_priority
F2_TESTS += col/f2/scope/cow
F2_TESTS += col/f2/wide_visit
F2_TESTS += col/f2/f24_exact_validation col/f2/f24_d_compact_encodings

TESTS += col/f2/preagg_join col/f2/preagg_buckets col/f2/prefetch_plan $(F2_TESTS)
AUTOSTUB += col/f2/preagg_join col/f2/preagg_buckets $(F2_TESTS)
PREAGG_SKETCH =
PDL_BRIDGE =
PREAGG_BUILD = $(PDL_BRIDGE) postgres/buf/pg_buf_11.c $(PREAGG_SKETCH)

LIB_col/f2/preagg_join = $(PDL_BRIDGE) postgres/buf/pg_buf_11.c
XFLAGS_col/f2/preagg_join = -DSIFT_TESTING
LIB_col/f2/preagg_buckets = $(PDL_BRIDGE)
LIB_core/xid_cache = postgres/rt/runtime.c postgres/rt/sql.c
LIB_col/f2/prefetch_plan =
LIB_col/f2/vis_snapshots = postgres/buf/pg_buf_04.c postgres/buf/pg_buf_11.c postgres/rt/runtime.c postgres/rt/sql.c
$(foreach t,$(F2_TESTS),$(eval XFLAGS_$(t) = $(XFLAGS_BASE)))
XFLAGS_col/f2/tier_cache += -Wno-format-truncation
XFLAGS_col/f2/tier_coalesce += -Wno-format-truncation
XFLAGS_col/f2/tier_policy += -Wno-format-truncation
SCOPE_CUBE_BASE = $(F2_CUBE_READ)

LIB_col/f2/build/stream_row_elems = postgres/am/pg_am_01.c postgres/buf/pg_buf_06.c postgres/buf/pg_buf_11.c postgres/am/pg_am_06.c postgres/buf/pg_buf_16.c postgres/pg_mem.c

LIB_col/f2/build/stage_claims = postgres/am/pg_am_01.c postgres/buf/pg_buf_06.c postgres/buf/pg_buf_11.c postgres/buf/pg_buf_14.c $(PDL_BRIDGE) postgres/buf/pg_buf_04.c postgres/am/pg_am_06.c host_pg/col_granule_ext.c host_pg/col_granule_core.c postgres/buf/pg_buf_02.c postgres/buf/pg_buf_19.c postgres/pg_hooks.c postgres/rt/runtime.c postgres/rt/sql.c postgres/buf/pg_buf_16.c postgres/pg_mem.c

LIB_col/f2/preagg/wire_compat = $(PREAGG_BUILD)
LIB_col/f2/preagg/v2_soa_fact = $(PREAGG_BUILD)
LIB_col/f2/build_summary = postgres/am/pg_am_01.c postgres/buf/pg_buf_06.c postgres/am/pg_am_06.c postgres/pg_mem.c


TESTS += col/f2/sip_cost
AUTOSTUB += col/f2/sip_cost
LIB_col/f2/sip_cost = $(SIMD_CPU) $(AGG_KERNELS) agg/inset/host.c agg/inset/util_host.c postgres/rt/runtime.c postgres/rt/sql.c postgres/ast/pg_ast_01.c postgres/plan/pg_plan_02.c postgres/plan/pg_plan_08.c postgres/plan/pg_plan_04.c postgres/plan/pg_plan_03.c postgres/plan/pg_plan_05.c
FX_col/f2/sip_cost = $(SIMD_FX) $(B)/agg/sip_host.o


TESTS += agg/cost/card_int_range
AUTOSTUB += agg/cost/card_int_range
LIB_agg/cost/card_int_range = postgres/rt/runtime.c postgres/rt/sql.c postgres/ast/pg_ast_01.c postgres/plan/pg_plan_02.c postgres/plan/pg_plan_08.c postgres/plan/pg_plan_04.c postgres/plan/pg_plan_03.c

LIB_col/f2/tier_cache = col/f2/tier/cache.c col/f2/tier/cache_io.c postgres/buf/pg_buf_07.c col/f2/tier/filecache.c postgres/rt/runtime.c postgres/rt/sql.c $(CACHEBUDGET_LIB)
LIB_col/f2/tier_coalesce = $(LIB_col/f2/tier_cache)
LIB_col/f2/tier_curl = postgres/buf/pg_buf_07.c postgres/buf/pg_buf_16.c postgres/rt/runtime.c postgres/rt/sql.c
LIB_col/f2/tier_policy = $(CACHEBUDGET_LIB) postgres/rt/runtime.c postgres/rt/sql.c
$(B)/lib/host_pg/shm_dsmreg_pg.o: CFLAGS += -I$(B)/gen
$(B)/lib/host_pg/shm_dsmreg_pg.o: $(B)/gen/core/code_id.h

TESTS += col/f2/check_aux
AUTOSTUB += col/f2/check_aux
XFLAGS_col/f2/check_aux = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function
LIB_col/f2/check_aux = $(PREAGG_SKETCH) $(PDL_BRIDGE) postgres/buf/pg_buf_11.c

LIB_table/f2/col_delta_cap = postgres/buf/pg_buf_02.c postgres/buf/pg_buf_19.c
LIB_table/f2/lock/mx_lowered = postgres/rt/runtime.c postgres/rt/sql.c postgres/am/pg_am_09.c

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
LIB_col/f2/preagg/merge = $(PREAGG_BUILD) postgres/rt/runtime.c postgres/rt/sql.c

TESTS += col/f2/preagg/path
AUTOSTUB += col/f2/preagg/path
LIB_col/f2/preagg/path = $(PDL_BRIDGE)

LIB_col/f2/scope/cow = postgres/buf/pg_buf_01.c
LIB_col/f2/f24_exact_validation = $(SCOPE_CUBE_BASE) postgres/buf/pg_buf_14.c postgres/buf/pg_buf_01.c postgres/buf/pg_buf_10.c
LIB_col/f2/f24_d_compact_encodings = $(SCOPE_CUBE_BASE) postgres/buf/pg_buf_14.c

LIB_col/f2/preagg/family_meta_compat = postgres/buf/pg_buf_11.c $(PDL_BRIDGE)

CRC_TESTS = col/f2/check_aux col/f2/preagg/wire_compat col/f2/preagg/family_meta_compat
$(foreach t,$(CRC_TESTS),$(eval FX_$(t) += $(FX_CRC)))

CONTEXT_TESTS = col/f2/f24_d_compact_encodings col/f2/f24_exact_validation
$(foreach t,$(CONTEXT_TESTS),$(eval FX_$(t) += $(FX_CONTEXT)))

PREAGG_SOA_TESTS = col/f2/preagg_join col/f2/preagg/wire_compat col/f2/preagg/v2_soa_fact \
 col/f2/check_aux col/f2/preagg/dist_values col/f2/preagg/distinct \
 col/f2/preagg/elem_priority col/f2/preagg/merge
$(foreach t,$(PREAGG_SOA_TESTS),$(eval LIB_$(t) += $$(COL_KERNELS) $$(filter-out bm25/bitmap/bitmap.c,$$(BITMAP_KERNELS)))$(eval FX_$(t) += $$(CPU)))

PART_WRITE_STUB_TESTS = col/f2/build/stream_row_elems col/f2/build/stage_claims
$(foreach t,$(PART_WRITE_STUB_TESTS),$(eval FX_$(t) += $(B)/col/f2/part_write_stubs.o))

TESTS += col/f2/mstats_fences
LIB_col/f2/mstats_fences =
