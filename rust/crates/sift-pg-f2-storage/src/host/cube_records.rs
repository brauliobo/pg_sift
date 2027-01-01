use super::{SiftScopeL2RootC, SiftScopePartMapEntryC};
use crate::storage::cube::core::SiftScopeRollupDefC;
use sift_f2_cube::{
    abi_types_core::*, abi_types_io::*, abi_types_meta::*, abi_types_refresh::*, host_abi_types::*,
    opt_dir::OptDirHeader,
};
use sift_f2_scope_store::chunk_planes::ScopePlaneSpan;
use sift_f2_scope_store::store_chunk_tree_abi_types::{CScopeChunkTreeHdr, CScopePackedRange, CScopeSubChunk};
use sift_f2_scope_store::store_common_abi_types::{CScopeEmSpan, CSiftScopeMemberKey};
use sift_f2_scope_store::store_records::CScopePartMapEntry;

crate::records! {
    super::SiftDerivedEpoch { src_gen, dv_gen, ndead, part_id, settled }
    sift_f2_preagg::wire::PreaggCubeDesc {
        ndims, nmeasures, ndistinct, flags, gran_dir_off, cells_off, dim_leaf, dim_kind,
        meas_kind, meas_leaf, dist_leaf, max_groups_per_gran, bin_meas, nsketches, enum_leaf, bin_cut,
    }
    sift_pg_base::abi::sift_types::CSiftPartDesc { part_gen, level, ext_flags, flags, header_blk, dv_blk, dv_nblocks, dv_gen, min_xid, max_xid, dv_max_xid, nrows, ndead, nbytes, key_lo, key_hi, time_min, time_max, tid_min, tid_max, col_delta_blk, col_delta_nblocks, col_delta_gen, ngranules, section_flags, dv_nrows, dv_time_min, dv_time_max, variant_exact_mask, member_min, member_max, member_bloom }
    CSiftScopeMemberKey { member, key }
    SiftScopeTopKBlockC { raw_off, stored_off }
    SiftScopeTopKBlock64C { raw_off, stored_off }
    SiftScopeCubeHeaderC { flags, nleaf_aggs, ndims, nrollups, raw_len, comp_len, row_count }
    SiftScopeDayBlockEntryC { key_ord, month_id, day_mask, len, off, raw_len, flags, pad }
    EmKeyC { entity_id, part_id, month_id, is_excl, pad }
    SiftEmDayMaskHdrC { day_mask, full_meas_mask, part_meas_mask, skip_mask }
    SiftScopeEntityMonthHeaderC {
        magic, nentries, nfences, npart_ids, fences_off, entries_off, cubes_off,
    }
    SiftScopeEntityMonthEntryC {
        entity_id, month_id, cube_len, cube_off, is_excl, day_mask_len, pad, part_slot,
    }
    SiftPairBlockV2C { first_member, data_off, data_len, nmembers, flags }
    SiftParShardFooterC {
        magic, flags, nkeys, nnodes, nyears, ndays, nexcl_keys, nexcl_years, nexcl_months,
        nexcl_dbs, l1_off, l1_len, l1_desc_off, l1_desc_len, l1_hi_off, l1_hi_len, topk_off,
        topk_len, mm_off, mm_len, l2_off, l2_len, root_off, root_len, year_off, year_len,
        year_desc_off, year_desc_len, day_off, day_len, day_desc_off, day_desc_len, excl_off,
        excl_len, excl_key_off, excl_key_len, excl_year_off, excl_year_len, excl_month_off,
        excl_month_len, excl_db_off, excl_db_len,
    }
    SiftScopeTrailerC { magic, nsec, dir_off }
    SiftScopeDimsMetaHdrC { ndims, nrollups, pad }
    SiftScopeGranRangeC { lo, hi }
    SiftScopeRowHitC { member, granule, pad }
    SiftMemberRunC { start, len, excl, uid }
    SiftMembershipC { hi, lo, run }
    SiftMpostRecC { part_id, member, gidx, pad }
    SiftMpostCoarseC { part_id, member_lo, member_hi }
    SiftMpostSpanC { global_base, local_base, ngranules }
    SiftMemberPostHdrC { magic, version, flags, nparts, reserved, parts_off, blocks_off, data_off }
    SiftMemberPostPartC {
        part_id, part_gen_hash, member_lo, member_hi, base_granule, ngranules, block_first,
        block_count, nmembers, flags, pad,
    }
    SiftMemberPostBlockC { first_member, data_off, data_len, nmembers, flags }
    SiftScopeTailC { time, row_ord, pad0 }
    ScopePartitionV3C {
        partition_id, generation_runs_off, generation_runs_count, key_directory_off, key_count,
    }
    CScopePartMapEntry { part_gen, base_granule_idx, ngranules }
    CScopePackedRange { raw_off, raw_len, blob_off, blob_len }
    CScopeSubChunk { off, len, crc }
    ScopePlaneSpan { off, nrec, width }
    CScopeEmSpan { raw_off, blob_off, cube_base, raw_len, blob_len, encoded_len, entries }
    CScopeChunkTreeHdr {
        magic, version, nchunks, hot_hdr_off, hot_hdr_len, hot_hdr_raw_len, hot_hdr_crc, cold_stream_off, raw_total_len,
        chunks_off, reserved,
    }
    ScopeGenerationRunV3C { local_base, part_gen, physical_first, granule_count }
    ScopeStreamV3C { logical_off, stored_off, raw_len, stored_len, crc32c, kind, flags }
    ScopeKeyPartRouteHdrC {
        magic, version, flags, nentries, nkeys_routed, entries_off, payload_bytes,
    }
    ScopeKeyPartEntryC { key_ord, cube_len, partition_id, cube_off }
    SiftScopePartContribHdrC { magic, nentries, dir_off }
    SiftScopePartContribEntryC { key_ord, cube_len, part_id, cube_off }
    SiftScopePartContribBlobHdrC { all_len, nmonths, months_len, days_len, excl_len, flags }
    SiftScopePartContribBoundsC {
        min_month, max_month, min_day, max_day, sub_blocks, sub_span_bytes,
    }
    SiftEntHomeC { entity_id, home }
    SiftEntRoutePartRecC { entity_id, home, part_gen }
    SiftEntRouteHeaderC {
        magic, version, flags, nentities, noverflow, nhome_keys, nfences, max_part_gen,
    }
    SiftEntRoutePartsHdrC { magic, nparts, nentries, pad }
    SiftEntRoutePartTripleC { entity_idx, home_idx, part_idx }
    SiftArrivalRangeC { first, final_ord }
    SiftScopeRingCandC { leaf, kind, pad, nrows, nnull }
    SiftScopeMonthMapHeaderC { ngranules, nmonths, pad }
    SiftScopeTopKDescC { ntopk_rings, nulls_last_mask, extra_leaf }
    SiftScopeL2ExtraTopKC { extra_count, extra_flags }
    SiftScopeParMergeItemC { key_lo, key_hi, weight }
    SiftHandoffLenC { shm_len, raw_len, disk_len }
    SiftScopeNewPartC { part_gen, ngranules, pad0, part_id, phys_first, pad1 }
    SiftScopeOptStreamStatsC {
        dset_stream_reads, dset_stream_bytes, lazy_group_reads, lazy_group_bytes, dset_packed_bytes,
        lazy_group_packed_bytes, fanout_folds, membership_spills,
    }
    SiftScopeMonthCellC { month_id, cube_off, cube_len }
    SiftScopeExclFooterC {
        nkeys, nyears, nmonths, ndayblocks, keys_off, years_off, months_off, dayblocks_off,
    }
    SiftScopeYearCellC { key_ord, year, cube_off, cube_len, pad }
    SiftScopeExclMonthCellC { month_id, cube_len, cube_off }
    SiftScopeTopKEntryC { time, loc }
    SiftScopeTopKEntryWideC { time, gidx, row_ord, pad }
    SiftScopeAbsorbedHdrC { magic, nentries, nrows }
    SiftScopeAbsorbedEntC { part_gen, granule, n, off }
    SiftScopeAbsorbedDeltasHdrC { magic, nparts, seen, ncells }
    SiftScopeAbsorbedDeltaC { part_gen, digest, off, n }
    SiftScopeAbsorbedCellC { granule, row, attnum, flags, pad, val }
    SiftScopeMemberKeyC { member, key }
    ScopeRootV3C {
        magic, version, flags, owner_gen, epoch, live_granules, directory_off, npartitions,
        nstreams, crc32c, reserved,
    }
    SiftScopeL1NodeC {
        node_id, key_ordinal, nrefs, nmonths, flags, member_lo, member_hi, time_min, time_max,
        row_count, ref_off, ref_len, bloom_off, bloom_len, all_cube_off, all_cube_len,
        month_dir_off, member_count, day_off, day_len, excl_off, excl_len,
    }
    SiftScopeDimDescC { leaf, kind, nflag_codes, wide_dict, flag_codes, pad2 }
    SiftScopeL0SliceEntryC { global_granule_idx, row_count, cube_off, cube_len, time_min, time_max }
    SiftScopeMetaHeaderC {
        magic, version, scope_ord, njournals, flags, member_leaf, time_leaf, nkeys, nl1_nodes,
        nl0_slices, nparts, total_granules, max_part_gen, schema_hash, meta_epoch, stamps, reserved,
        dset_filter_meas_p1, topk, reserved_tail,
    }
    SiftScopeOptStreamFooterC {
        magic, version, flags, nframes, nrestarts, restarts_off, lengths_off,
    }
    OptDirHeader { magic, version, flags, dset, group }
    SiftScopeL2RootC {
        scope_key, row_count, member_count, l1_first, l1_count, flags, time_min, time_max,
        all_cube_off, all_cube_len, month_dir_off, nmonths, topk_count, topk_off, monthmap_off,
        monthmap_len, reserved0, key_epoch, reserved1,
    }
    SiftScopePartMapEntryC { part_gen, base_granule_idx, ngranules }
    SiftScopeRollupDefC { nd, dim }
}
