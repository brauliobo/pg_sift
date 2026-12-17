# The tests of Format 2 and its helpers that include the sources they cover (SIFT_S49_STANDALONE) and link no library of src/: the symbols of the server they
# do not run link as stubs that trap (AUTOSTUB), so that a test that reaches one fails. col/f2/preagg_join links its source.
XFLAGS_BASE = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function

F2_TESTS = col/f2/check_blocks core/xid_cache core/f2/fsm_corrupt_pages core/f2/fsm_reclaim_horizon core/f2/anchor_reinsert core/f2/extlist_many_edge core/writer_layout_chkpt core/tierdir_fsm col/f2/journal_flush col/f2/journal_spill core/f2/pace core/f2/fsm core/f2/manifest core/f2/split_settled col/f2/delta_locate col/f2/scaling col/f2/tier_guard col/f2/tier_cache col/f2/tier_curl col/f2/tier_s3 col/f2/tier_io_curl_safety col/f2/tier_policy col/f2/drop_plan col/f2/shard_dir col/f2/shard_io col/f2/neighbours col/f2/rowbuf_grow col/f2/check_and_build_caps col/f2/scan/stream_cap col/f2/del/pend_big table/f2/chain_cache_big table/f2/col_delta_compact table/f2/col_delta_merge table/f2/col_delta_batch table/f2/col_delta_sub_abort table/f2/rowlock_contend table/f2/lock/fast_intent table/f2/lock/touched table/f2/lock/oldest_held table/f2/lock/mx_lowered table/f2/lock/esc table/f2/lock/ovf table/f2/lock/ovf_limits table/f2/vacuum_tids table/f2/cluster_dead table/f2/col_delta_place table/f2/blob_spill table/f2/vacuum_xids table/f2/mvcc_any col/f2/vis_snapshots table/f2/gcache_unkept col/f2/track_cells table/f2/fetch_abort table/f2/fetch_subxip table/f2/lock/kept_end table/f2/lock/ovf_find table/f2/lock/release_batch table/f2/row/pack_build col/f2/uniq/shm col/f2/scope/twohop col/f2/scope/cur col/f2/gpu/plan col/f2/scope/probe col/f2/scope/probe_cache_oom col/f2/scope/lz4file col/f2/scope/unnamed col/f2/scope/over_dv col/f2/scope/over_cache col/f2/scope/added_keys col/f2/compact/adopt col/f2/del/bulk_big col/f2/del/delvec_big col/f2/tid_point_ceilings col/f2/vac_sparse table/f2/col_delta_cap table/f2/col_delta_tags table/f2/scan table/f2/vm_plan_budget table/f2/vm_orphan_unfit table/f2/vm_orphan_count table/f2/vm_scale table/f2/vm_clear_release table/f2/lock/ovf_scale table/f2/gcache_scale table/f2/vac_order_scale col/f2/cube/bloat col/f2/cube/ceilings col/f2/cube/pool col/f2/cube/merge col/f2/cube/merge_perf col/f2/cube/merge_mem col/f2/cube/merge_par_off64 col/f2/cube/merge_par col/f2/cube/emit_stream col/f2/cube/int_bloom_delta col/f2/cube/join_refs col/f2/cube/single_granule col/f2/cube/refresh col/f2/cube/part_refresh col/f2/cube/bounds col/f2/compact/epoch col/f2/compact/hybrid_class col/f2/compact/hybrid_inputs col/f2/compact/plan col/f2/pred_in_hash col/f2/gbuf_wide_slice col/f2/gbuf_dv_pin col/f2/gbuf_subxact col/f2/plan_cache_oom col/f2/proj/sort_limit col/f2/proj/overlay col/f2/proj/scan_rowbuf_cx col/f2/uniq/parts col/f2/gpu/unwrap col/f2/l0/batch_codec col/f2/l0/stage_sub_dels col/f2/l0/stage_drop_row col/f2/part/idx col/f2/part/pin_scan col/f2/tier_coalesce

TESTS    += col/f2/preagg_join col/f2/preagg_buckets col/f2/prefetch_plan $(F2_TESTS)
AUTOSTUB += $(F2_TESTS)
PREAGG_SKETCH = col/f2/preagg/sketch.c col/hll.c col/kll.c
PREAGG_SOA = col/f2/preagg/v2_soa.c col/f2/preagg/v2_soa_pack.c col/f2/preagg/v2_soa_codec.c
PREAGG_BUILD = col/f2/preagg/v2.c col/f2/preagg/engine.c col/f2/preagg/distinct.c $(PREAGG_SOA) $(PREAGG_SKETCH)

LIB_col/f2/preagg_join = core/par/arena.c col/f2/preagg/v2_read.c $(PREAGG_SOA) col/f2/preagg/decl.c
LIB_col/f2/preagg_buckets = col/f2/preagg/decl.c
LIB_col/f2/prefetch_plan = col/f2/prefetch/prefetch.c
LIB_col/f2/vis_snapshots = col/f2/del/delvec.c
LIB_col/f2/vac_sparse = col/f2/vac_sparse.c col/f2/tid/hash.c col/f2/vacuum/vm.c col/f2/del/delvec.c col/f2/col_delta/idx.c
$(foreach t,$(F2_TESTS),$(eval XFLAGS_$(t) = $(XFLAGS_BASE)))
XFLAGS_col/f2/tier_cache += -Wno-format-truncation
XFLAGS_col/f2/tier_coalesce += -Wno-format-truncation
XFLAGS_col/f2/tier_policy += -Wno-format-truncation
LIB_col/f2/del/delvec_big = col/f2/del/delvec_write.c col/f2/del/delvec_delta.c col/f2/del/delvec_append.c col/f2/del/delvec.c col/f2/del/delvec_v2.c core/extent.c core/f2/fsm/release_guard.c
LIB_col/f2/del/bulk_big = core/f2/fsm/release_guard.c
LIB_col/f2/compact/adopt = col/f2/compact/outputs.c
LIB_col/f2/tid_point_ceilings = col/f2/tid/hash.c col/f2/point_dir.c
LIB_col/f2/shard_dir = col/f2/l0/href.c
LIB_col/f2/shard_io = col/f2/l0/shard_dir.c col/f2/l0/shard_retire.c
LIB_table/f2/row/pack_build = core/par/arena.c
LIB_table/f2/vm_orphan_unfit = table/f2/vm/clear.c
LIB_table/f2/vm_scale = table/f2/vm/clear.c
LIB_col/f2/scope/cur = col/f2/scope/list_meas.c col/f2/scope/map_meas.c col/f2/cube/dset_filter.c
LIB_col/f2/scope/probe_cache_oom = core/visibility/snapkey.c core/cache_slot.c
LIB_col/f2/scope/lz4file = col/compress.c
LIB_col/f2/cube/pool = col/compress.c
LIB_col/f2/cube/emit_stream = col/f2/cube/pool.c col/f2/cube/opt_stream.c col/compress.c
LIB_col/f2/scope/over_dv = col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c
LIB_col/f2/scope/over_cache = core/visibility/snapkey.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c
LIB_col/f2/part/pin_scan = col/f2/part/read.c col/granule/part/read.c col/granule/part/vers_codec.c
LIB_col/f2/rowbuf_grow = col/f2/batch.c
LIB_col/f2/l0/batch_codec = col/f2/batch.c core/range.c $(GRANULE_LIB) col/granule/part/write.c col/granule/part/vers_codec.c
FX_col/f2/l0/batch_codec  = $(GRANULE_FX)
LIB_col/f2/check_and_build_caps = col/f2/batch.c
LIB_table/f2/lock/kept_end = table/f2/lock/ovf.c table/f2/lock/spill.c
LIB_table/f2/lock/oldest_held = table/f2/lock/ovf.c
LIB_table/f2/lock/release_batch = table/f2/lock/ovf.c table/f2/lock/touched.c table/f2/lock/spill.c
LIB_col/f2/scope/twohop = col/f2/cube/pairmap.c
SCOPE_CUBE_META = col/f2/cube/object.c col/f2/cube/list_meas.c col/f2/cube/part_contrib.c col/f2/cube/native_v3.c col/f2/cube/native_v3_read.c col/f2/cube/mpost.c col/f2/cube/mpost_read.c col/f2/rdep.c col/f2/cube/opt_stream.c col/f2/cube/pair_ckpt.c
LIB_col/f2/cube/bloat = $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/compress.c col/f2/cube/build.c col/f2/cube/build_end.c col/f2/cube/build_run.c col/f2/cube/build_time.c col/f2/cube/evict.c col/f2/cube/join.c col/f2/cube/join_coal.c col/f2/cube/merge.c core/par/arena.c
LIB_col/f2/cube/ceilings = $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/compress.c col/f2/cube/build.c col/f2/cube/build_end.c col/f2/cube/build_run.c col/f2/cube/build_time.c col/f2/cube/evict.c col/f2/cube/join.c col/f2/cube/join_coal.c col/f2/cube/merge.c core/par/arena.c
LIB_col/f2/cube/merge = $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/compress.c col/f2/cube/build.c col/f2/cube/build_end.c col/f2/cube/build_run.c col/f2/cube/build_time.c col/f2/cube/evict.c col/f2/cube/join.c col/f2/cube/join_coal.c col/f2/cube/merge.c core/par/arena.c
LIB_col/f2/cube/merge_perf = $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/compress.c col/f2/cube/build.c col/f2/cube/build_end.c col/f2/cube/build_run.c col/f2/cube/build_time.c col/f2/cube/evict.c col/f2/cube/join.c col/f2/cube/join_coal.c col/f2/cube/merge.c col/f2/scope/lz4file.c core/par/arena.c
LIB_col/f2/cube/merge_mem = $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/compress.c col/f2/cube/build.c col/f2/cube/build_end.c col/f2/cube/build_run.c col/f2/cube/build_time.c col/f2/cube/evict.c col/f2/cube/join.c col/f2/cube/join_coal.c col/f2/cube/merge.c core/par/arena.c
LIB_col/f2/cube/merge_par_off64 = $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/compress.c col/f2/cube/build.c col/f2/cube/build_end.c col/f2/cube/build_run.c col/f2/cube/build_time.c col/f2/cube/evict.c col/f2/cube/join.c col/f2/cube/join_coal.c col/f2/cube/delta.c col/f2/cube/merge.c core/par/arena.c
LIB_col/f2/cube/merge_par = col/f2/cube/pairmap.c col/f2/cube/ent_month_read.c
LIB_col/f2/cube/int_bloom_delta = $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/compress.c col/f2/cube/build.c col/f2/cube/build_end.c col/f2/cube/build_run.c col/f2/cube/build_time.c col/f2/cube/evict.c col/f2/cube/delta.c col/f2/cube/refresh.c col/f2/cube/dirty.c col/f2/cube/dirty_sub.c col/f2/cube/join.c col/f2/cube/join_coal.c col/f2/cube/merge.c core/par/arena.c
LIB_col/f2/cube/join_refs = $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/compress.c col/f2/cube/build.c col/f2/cube/build_end.c col/f2/cube/build_run.c col/f2/cube/build_time.c col/f2/cube/evict.c col/f2/cube/join.c col/f2/cube/join_coal.c col/f2/cube/merge.c core/par/arena.c
LIB_col/f2/cube/single_granule = $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/compress.c col/f2/cube/build.c col/f2/cube/build_end.c col/f2/cube/build_run.c col/f2/cube/build_time.c col/f2/cube/evict.c col/f2/cube/join.c col/f2/cube/join_coal.c col/f2/cube/merge.c core/par/arena.c
LIB_col/f2/cube/bounds = $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/compress.c col/f2/cube/build.c col/f2/cube/build_end.c col/f2/cube/build_run.c col/f2/cube/build_time.c col/f2/cube/evict.c col/f2/cube/join.c col/f2/cube/join_coal.c col/f2/cube/merge.c core/par/arena.c
LIB_col/f2/cube/refresh = $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/compress.c col/f2/cube/build.c col/f2/cube/build_end.c col/f2/cube/build_run.c col/f2/cube/build_time.c col/f2/cube/evict.c col/f2/cube/join.c col/f2/cube/join_coal.c col/f2/cube/merge.c col/f2/cube/delta.c col/f2/cube/refresh.c col/f2/cube/dirty.c col/f2/cube/dirty_sub.c col/f2/cube/repair_plan.c col/f2/cube/assemble.c core/par/arena.c
LIB_col/f2/cube/part_refresh = $(LIB_col/f2/cube/refresh)

TESTS += col/f2/delvec_preagg_keystore
AUTOSTUB += col/f2/delvec_preagg_keystore
XFLAGS_col/f2/delvec_preagg_keystore = $(XFLAGS_BASE)
LIB_col/f2/delvec_preagg_keystore = core/par/arena.c col/f2/preagg/plan.c $(PREAGG_BUILD) col/f2/preagg/v2_read.c col/f2/preagg/elem.c col/f2/preagg/decl.c col/f2/preagg/delta.c col/f2/del/delvec_delta.c col/f2/del/delvec_write.c col/f2/del/delvec.c col/f2/del/delvec_append.c col/f2/del/delvec_v2.c col/keystore/run.c col/f1/dict/dict.c col/f1/dict/order.c col/f1/dict/parse.c col/f1/dict/serialize.c col/f1/enc/enc.c col/compress.c core/f2/fsm/release_guard.c

TESTS += col/f2/build/stream_row_elems
AUTOSTUB += col/f2/build/stream_row_elems
XFLAGS_col/f2/build/stream_row_elems = $(XFLAGS_BASE)
LIB_col/f2/build/stream_row_elems = core/par/arena.c col/f2/build/stream_write.c col/granule/part/write.c col/granule/part/vers_codec.c

TESTS += col/f2/build/stage_claims
AUTOSTUB += col/f2/build/stage_claims
XFLAGS_col/f2/build/stage_claims = $(XFLAGS_BASE)
LIB_col/f2/build/stage_claims = col/f2/build/stage.c col/f2/build/stage_merge.c col/f2/build/stage_slice.c col/f2/build/stage_cursor.c \
                                col/f2/build/loser.c col/f2/rowbuf/rowbuf.c col/f2/rowbuf/sort.c col/f2/key/enc.c col/compress.c core/range.c col/f2/batch.c col/f2/build/stream_write.c

TESTS += col/f2/preagg/delta_fact
AUTOSTUB += col/f2/preagg/delta_fact
XFLAGS_col/f2/preagg/delta_fact = $(XFLAGS_BASE)
LIB_col/f2/preagg/delta_fact = $(PREAGG_BUILD) col/f2/preagg/delta.c

TESTS += col/f2/preagg/v2_dist_lazy
AUTOSTUB += col/f2/preagg/v2_dist_lazy
XFLAGS_col/f2/preagg/v2_dist_lazy = $(XFLAGS_BASE)
LIB_col/f2/preagg/v2_dist_lazy = col/f2/preagg/engine.c $(PREAGG_SOA) $(PREAGG_SKETCH)

TESTS += col/f2/preagg/wire_compat
AUTOSTUB += col/f2/preagg/wire_compat
XFLAGS_col/f2/preagg/wire_compat = $(XFLAGS_BASE)
LIB_col/f2/preagg/wire_compat = col/f2/preagg/v2.c col/f2/preagg/v2_read.c $(PREAGG_SOA) col/f2/preagg/decl.c col/f2/preagg/distinct.c col/f2/preagg/engine.c $(PREAGG_SKETCH) col/f2/check_aux.c col/granule/part/vers_codec.c col/compress.c

TESTS += col/f2/build_regress
AUTOSTUB += col/f2/build_regress
XFLAGS_col/f2/build_regress = $(XFLAGS_BASE)
LIB_col/f2/build_regress = $(PREAGG_BUILD) col/f2/build/stream_aux.c col/f2/build/stage_cursor.c col/f2/build/loser.c col/f2/rowbuf/sort.c core/f2/bulk_run.c

TESTS += col/f2/stream_tranche
AUTOSTUB += col/f2/stream_tranche
XFLAGS_col/f2/stream_tranche = $(XFLAGS_BASE) -I$(B)/gen
LIB_col/f2/stream_tranche = col/f2/build/stream_aux.c col/f2/build/stream_finish.c col/f2/build/par.c col/f2/build/stage.c col/f2/key/marks.c col/f2/key/enc.c col/f2/batch.c col/f2/rowbuf/rowbuf.c col/f2/rowbuf/reorder.c col/f2/rowbuf/sort.c core/range.c

TESTS += col/f2/f24_blocked_wide_rowpack
AUTOSTUB += col/f2/f24_blocked_wide_rowpack
XFLAGS_col/f2/f24_blocked_wide_rowpack = $(XFLAGS_BASE)
LIB_col/f2/f24_blocked_wide_rowpack = col/compress.c core/par/arena.c
$(B)/col/f2/stream_tranche.o: $(B)/gen/core/code_id.h

TESTS += col/f2/hybrid_join
AUTOSTUB += col/f2/hybrid_join
XFLAGS_col/f2/hybrid_join = $(XFLAGS_BASE)
LIB_col/f2/hybrid_join = core/par/arena.c $(CODEC_SRC) col/granule/enc.c col/granule/enc_alp.c col/granule/enc_frame.c col/granule/put.c col/granule/enc_str.c col/granule/promo.c col/granule/promo_prefix.c col/granule/tid.c col/granule/granule.c col/granule/dec.c col/granule/dec_alprd.c col/granule/dec_alp.c col/granule/dec_fsst.c col/granule/dec_a.c col/granule/codes.c col/granule/point_decode.c col/granule/vec.c col/f2/view.c col/granule/cfilt/str_simd.c col/like/simd.c col/like/x86.c col/like/neon.c col/f2/compact/hybrid_dict.c col/f2/compact/hybrid_encode.c col/f2/compact/epoch.c col/f2/marks.c col/granule/part/join.c col/granule/part/vers_codec.c col/f2/part/agg_totals.c col/f2/rowbuf/cluster.c col/f2/rowbuf/rowbuf.c col/f2/rowbuf/reorder.c core/range.c col/f2/key/enc.c col/f2/key/marks.c col/f2/stats.c col/f2/tid/hash.c col/f2/aux_budget.c
FX_col/f2/hybrid_join = $(CPU)

TESTS += col/f2/scope/pack
AUTOSTUB += col/f2/scope/pack
LIB_col/f2/scope/pack = col/f2/scope/chunk_em.c col/f2/scope/chunk_plane_spans.c col/f2/scope/chunk_pack.c col/f2/scope/chunk_part.c col/f2/scope/chunk_tree.c col/f2/scope/pack_par.c $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/compress.c core/par/arena.c

TESTS += col/f2/scope/subchunk_cache
AUTOSTUB += col/f2/scope/subchunk_cache
XFLAGS_col/f2/scope/subchunk_cache = $(XFLAGS_BASE)
LIB_col/f2/scope/subchunk_cache = col/f2/scope/chunk_em.c col/f2/scope/chunk_plane_spans.c col/f2/scope/chunk_pack.c col/f2/scope/chunk_part.c col/f2/scope/pack_par.c $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/f2/cube/join.c col/f2/cube/join_coal.c col/compress.c core/par/arena.c

TESTS += col/f2/scope/chunk_reuse
AUTOSTUB += col/f2/scope/chunk_reuse
XFLAGS_col/f2/scope/chunk_reuse = $(XFLAGS_BASE)
LIB_col/f2/scope/chunk_reuse = col/f2/scope/chunk_em.c col/f2/scope/chunk_plane_spans.c col/f2/scope/chunk_part.c col/f2/scope/chunk_tree.c $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/f2/cube/build.c col/f2/cube/build_end.c col/f2/cube/build_run.c col/f2/cube/build_time.c col/f2/cube/evict.c col/f2/cube/join.c col/f2/cube/join_coal.c col/f2/cube/merge.c col/f2/cube/refresh.c col/f2/cube/dirty.c col/f2/cube/dirty_sub.c col/f2/cube/repair_plan.c col/f2/cube/assemble.c col/compress.c core/par/arena.c

TESTS += col/f2/scope/chunk_part_4gb
AUTOSTUB += col/f2/scope/chunk_part_4gb
XFLAGS_col/f2/scope/chunk_part_4gb = -D_GNU_SOURCE -Wno-unused-function
LIB_col/f2/scope/chunk_part_4gb = col/f2/scope/chunk_em.c col/f2/scope/chunk_plane_spans.c col/f2/scope/chunk_part.c col/f2/scope/chunk_tree.c $(SCOPE_CUBE_META) col/f2/cube/sdict.c col/f2/cube/emit.c col/f2/cube/emit_stream.c col/f2/cube/topk.c col/f2/cube/heap.c col/f2/cube/ring_io.c col/f2/cube/route.c col/f2/cube/route_parts.c col/f2/cube/map_meas.c col/f2/cube/cubewire.c col/f2/cube/cube.c col/f2/cube/same.c col/f2/cube/dset_filter.c col/f2/cube/dim.c col/f2/cube/dayblock.c col/f2/cube/dayblock_sparse.c col/f2/cube/dayblock_emit.c col/f2/cube/ent_month.c col/f2/cube/ent_month_part.c col/f2/cube/ent_month_read.c col/f2/cube/pairmap.c col/f2/cube/pool.c col/f2/cube/build.c col/f2/cube/build_end.c col/f2/cube/build_run.c col/f2/cube/build_time.c col/f2/cube/evict.c col/f2/cube/join.c col/f2/cube/join_coal.c col/f2/cube/refresh.c col/f2/cube/dirty.c col/f2/cube/dirty_sub.c col/f2/cube/repair_plan.c col/f2/cube/assemble.c col/compress.c core/par/arena.c

TESTS += col/f2/build_summary
AUTOSTUB += col/f2/build_summary
XFLAGS_col/f2/build_summary = $(XFLAGS_BASE)
LIB_col/f2/build_summary = col/f2/build/p1_summary.c col/f2/build/p1_codecs.c

TESTS += col/f2/build_stage_perf
AUTOSTUB += col/f2/build_stage_perf
XFLAGS_col/f2/build_stage_perf = $(XFLAGS_BASE)
LIB_col/f2/build_stage_perf = col/f2/build/p1_summary.c col/f2/build/p1_codecs.c col/f2/build/stage_slice.c col/f2/build/stage_cursor.c col/compress.c col/f2/key/enc.c core/range.c

TESTS += col/granule/part/limits
AUTOSTUB += col/granule/part/limits
LIB_col/granule/part/limits = core/par/arena.c $(CODEC_SRC) col/granule/enc.c col/granule/enc_alp.c col/granule/enc_frame.c col/granule/enc_str.c col/granule/promo.c col/granule/promo_prefix.c col/granule/tid.c col/granule/dec.c col/granule/dec_alprd.c col/granule/dec_alp.c col/granule/granule.c
FX_col/granule/part/limits = $(CPU)

TESTS += col/f2/sip_cost
AUTOSTUB += col/f2/sip_cost
LIB_col/f2/sip_cost = $(SIMD_CPU) $(AGG_KERNELS) agg/sip.c agg/cost/price.c agg/cost/model.c agg/cost/spill.c
FX_col/f2/sip_cost = $(SIMD_FX) $(B)/agg/sip_host.o

TESTS += col/f2/card_zones_skip
AUTOSTUB += col/f2/card_zones_skip
XFLAGS_col/f2/card_zones_skip = $(XFLAGS_BASE)
LIB_col/f2/card_zones_skip = col/f2/scan/zones.c col/f2/compact/hybrid_splice.c col/f2/aux_budget.c col/f2/stats.c col/f2/agg/card_mstats.c

TESTS += col/f2/compact/hybrid_dict
AUTOSTUB += col/f2/compact/hybrid_dict
XFLAGS_col/f2/compact/hybrid_dict = $(XFLAGS_BASE)
LIB_col/f2/compact/hybrid_dict = core/par/arena.c $(CODEC_SRC) col/granule/enc.c col/granule/enc_alp.c col/granule/enc_frame.c col/granule/put.c col/granule/enc_str.c col/granule/promo.c col/granule/promo_prefix.c col/granule/tid.c col/granule/granule.c col/granule/dec.c col/granule/dec_alprd.c col/granule/dec_alp.c col/granule/dec_fsst.c col/granule/dec_a.c col/granule/codes.c col/granule/point_decode.c col/granule/vec.c col/f2/view.c col/granule/cfilt/str_simd.c col/like/simd.c col/like/x86.c col/like/neon.c
FX_col/f2/compact/hybrid_dict = $(CPU)

TESTS += col/f2/compact/hybrid_splice
AUTOSTUB += col/f2/compact/hybrid_splice
XFLAGS_col/f2/compact/hybrid_splice = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function
LIB_col/f2/compact/hybrid_splice = $(PREAGG_BUILD) col/f2/key/enc.c col/f2/key/marks.c col/f2/aux_budget.c col/f2/stats.c col/granule/enc_str.c core/par/arena.c

TESTS += col/f2/check_aux
AUTOSTUB += col/f2/check_aux
XFLAGS_col/f2/check_aux = -D_GNU_SOURCE -Wno-unused-function
LIB_col/f2/check_aux = col/f2/key/enc.c col/f2/key/marks.c col/f2/stats.c $(PREAGG_SKETCH)

TESTS += col/f2/preagg_hybrid_safety
AUTOSTUB += col/f2/preagg_hybrid_safety
XFLAGS_col/f2/preagg_hybrid_safety = -D_GNU_SOURCE -DSIFT_TESTING -Wno-unused-function
LIB_col/f2/preagg_hybrid_safety = core/par/arena.c $(PREAGG_BUILD) col/f2/preagg/v2_read.c col/f2/preagg/delta.c

TESTS += col/f2/cube/sdict_grow
AUTOSTUB += col/f2/cube/sdict_grow

LIB_core/f2/extlist_many_edge = core/f2/fsm/release_guard.c
LIB_core/f2/fsm_corrupt_pages = core/f2/manifest/tree_io.c core/f2/meta.c core/page_io.c
LIB_core/f2/fsm_reclaim_horizon = core/f2/fsm/lists.c core/f2/fsm/struct_queue.c core/maint/standby.c $(LIB_core/f2/fsm_corrupt_pages)
LIB_table/f2/col_delta_cap = table/f2/col_delta/dir_cov.c
LIB_core/f2/manifest = core/f2/chain_io.c
LIB_core/tierdir_fsm = core/f2/chain_io.c
LIB_core/f2/fsm = core/f2/fsm/lists.c

TESTS += col/scope/journal_pending
AUTOSTUB += col/scope/journal_pending
LIB_col/scope/journal_pending = core/cache_slot.c

TESTS += col/f2/preagg/dist_values
AUTOSTUB += col/f2/preagg/dist_values
LIB_col/f2/preagg/dist_values = core/par/arena.c col/f2/preagg/v2_read.c $(PREAGG_SOA) col/f2/preagg/decl.c

TESTS += col/f2/preagg/elem_priority
AUTOSTUB += col/f2/preagg/elem_priority
XFLAGS_col/f2/preagg/elem_priority = $(XFLAGS_BASE)
LIB_col/f2/preagg/elem_priority = col/f2/preagg/plan.c $(PREAGG_BUILD) col/f2/preagg/v2_read.c col/f2/preagg/elem.c col/f2/preagg/decl.c

TESTS += col/f2/wide_visit
AUTOSTUB += col/f2/wide_visit
XFLAGS_col/f2/wide_visit = $(XFLAGS_BASE)
LIB_col/f2/wide_visit = $(GRANULE_LIB)
FX_col/f2/wide_visit = $(GRANULE_FX)

TESTS += table/f2/dirty_skew
AUTOSTUB += table/f2/dirty_skew
XFLAGS_table/f2/dirty_skew = $(XFLAGS_BASE)

TESTS += col/f2/defaults_and_paths_guards
AUTOSTUB += col/f2/defaults_and_paths_guards
XFLAGS_col/f2/defaults_and_paths_guards = $(XFLAGS_BASE)

TESTS += col/f2/cube/ent_month
AUTOSTUB += col/f2/cube/ent_month
LIB_col/f2/cube/ent_month = $(filter-out col/f2/cube/ent_month.c,$(LIB_col/f2/cube/merge))

TESTS += col/f2/preagg/merge
AUTOSTUB += col/f2/preagg/merge
LIB_col/f2/preagg/merge = $(PREAGG_BUILD) col/f2/preagg/v2_read.c col/f2/preagg/decl.c

TESTS += col/f2/preagg/path
AUTOSTUB += col/f2/preagg/path
LIB_col/f2/preagg/path = col/f2/preagg/path.c col/f2/preagg/decl.c

TESTS += col/f2/scope/cow
AUTOSTUB += col/f2/scope/cow
XFLAGS_col/f2/scope/cow = $(XFLAGS_BASE)

TESTS += col/f2/f24_exact_validation
AUTOSTUB += col/f2/f24_exact_validation
XFLAGS_col/f2/f24_exact_validation = $(XFLAGS_BASE)
LIB_col/f2/f24_exact_validation = col/f2/cube/mpost.c col/f2/cube/mpost_read.c col/f2/rdep.c col/f2/cube/part_contrib.c col/f2/cube/pool.c col/compress.c col/f2/cube/native_v3.c col/f2/cube/native_v3_read.c col/f2/lookup/deps.c col/f2/scope/lineage.c

TESTS += col/f2/f24_d_compact_encodings
AUTOSTUB += col/f2/f24_d_compact_encodings
XFLAGS_col/f2/f24_d_compact_encodings = $(XFLAGS_BASE)
LIB_col/f2/f24_d_compact_encodings = col/granule/part/vers_codec.c col/f2/lookup/deps.c col/f2/cube/mpost.c col/f2/cube/mpost_read.c col/f2/rdep.c col/f2/cube/part_contrib.c col/f2/cube/pool.c col/compress.c
