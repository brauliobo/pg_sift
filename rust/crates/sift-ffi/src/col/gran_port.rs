#![cfg(feature = "host-pg")]
use sift_pg_col::host::gran_port::GranPortHost;
use sift_pg_f2_storage::storage as f2s;

pub(super) const GRAN_PORT: GranPortHost = GranPortHost {
    sift_dsm_find: sift_pg_runtime::csys::dsmreg_entry::sift_dsm_find,
    #[cfg(feature = "testing")]
    sift_cfilt_stat_set_hook: f2s::codec::cfilt::types::sift_cfilt_stat_set_hook,
    #[cfg(feature = "testing")]
    sift_cfilt_stat_add: f2s::codec::cfilt::types::sift_cfilt_stat_add,
    #[cfg(feature = "testing")]
    sift_cfilt_stat_framed_begin: f2s::codec::cfilt::types::sift_cfilt_stat_framed_begin,
    #[cfg(feature = "testing")]
    sift_cfilt_stat_framed_end: f2s::codec::cfilt::types::sift_cfilt_stat_framed_end,
    #[cfg(feature = "testing")]
    sift_cfilt_stat_read_local: f2s::codec::cfilt::types::sift_cfilt_stat_read_local,
    sift_r3_join_fill: f2s::granule::part::join::sift_r3_join_fill,
    sift_cc_min: sift_pg_runtime::runtime::codec::sift_cc_min,
    sift_cc_max: sift_pg_runtime::runtime::codec::sift_cc_max,
    sift_cc_open_rows: sift_pg_runtime::runtime::codec::sift_cc_open_rows,
    sift_ctest_make: |def, p, out| unsafe {
        sift_pg_f1::core::ctest::sift_ctest_make(
            def.cast::<sift_pg_base::abi::sift_types::SiftColDef>().as_ref(),
            None,
            p.cast::<sift_pg_col::host::types::SiftColPredC>().as_ref(),
            out.cast::<sift_pg_f1::core::ctest::SiftCTestC>().as_mut(),
        );
    },
    sift_f2_iin_dict: |p, n, off, bytes, yes, maybe| unsafe {
        sift_pg_f2_agg::source::predicate_sets::sift_f2_iin_dict(
            p.cast::<sift_pg_runtime::root::col::abi::SiftColPred<u32>>().as_ref(),
            n,
            off,
            bytes,
            yes,
            maybe,
        )
    },
    sift_f2_rel: |rel| unsafe { f2s::root::rel::rel::sift_f2_rel(rel).cast() },
    sift_f2_store_open: |rel| unsafe { f2s::store::sift_f2_store_open(rel).cast() },
    sift_daymask_begin: |col, is_usec| f2s::meta::daymask::sift_daymask_begin(col, is_usec).cast(),
    sift_f2_key_marks_add_granule: |m, gcols, cnt| unsafe {
        f2s::part::marks::sift_f2_key_marks_add_granule(m.cast(), gcols.cast(), cnt);
    },
    sift_f2_key_marks_begin: |cols, sc, sf, ns| unsafe {
        f2s::part::marks::sift_f2_key_marks_begin(cols.cast(), sc, sf, ns).cast()
    },
    sift_f2_key_marks_cap_subgran: |m, cap| unsafe {
        f2s::part::marks::sift_f2_key_marks_cap_subgran(m.cast(), cap);
    },
    sift_f2_key_marks_enable_subgran: |m, tcol| unsafe {
        f2s::part::marks::sift_f2_key_marks_enable_subgran(m.cast(), tcol);
    },
    sift_f2_key_marks_finish: |m, ng, len_out| unsafe {
        f2s::part::marks::sift_f2_key_marks_finish(m.cast(), ng, len_out)
    },
    sift_preagg_v2_finish: |pa, len_out| unsafe { f2s::preagg::v2_add::sift_preagg_v2_finish(pa.cast(), len_out) },
    sift_skip_join: |rel, src, n, aux, out_buf| unsafe {
        f2s::root::scope_api::sift_skip_join(rel, src, n, aux.cast(), out_buf.cast())
    },
    sift_vers_v2_maybe_compact: |allow, vers, flags| unsafe {
        f2s::l0::vers_codec::sift_vers_v2_maybe_compact(allow, vers.cast(), flags)
    },
    sift_cc_decode: sift_pg_runtime::runtime::codec::sift_cc_decode,
    sift_cc_decode_range: sift_pg_runtime::runtime::codec::sift_cc_decode_range,
    sift_cc_decode_sel: sift_pg_runtime::runtime::codec::sift_cc_decode_sel,
    sift_cc_decode_strs_dict: sift_pg_runtime::runtime::codec::sift_cc_decode_strs_dict,
    sift_cc_decode_strs_into: sift_pg_runtime::runtime::codec::sift_cc_decode_strs_into,
    sift_cc_decode_u32: sift_pg_runtime::runtime::codec::sift_cc_decode_u32,
    sift_cc_strs_bytes: sift_pg_runtime::runtime::codec::sift_cc_strs_bytes,
    sift_chunk_put_tids: |body, tids, n, ref_, opt| unsafe {
        f2s::root::scope_api::sift_chunk_put_tids(body.cast(), tids, n, ref_.cast(), opt.cast());
    },
    sift_chunk_tids_head: |ck, nrows, w, out| unsafe {
        f2s::root::scope_api::sift_chunk_tids_head(ck.cast(), nrows, w, out);
    },
    sift_prefix_get_head: |b, end, px| unsafe { f2s::root::scope_api::sift_prefix_get_head(b, end, px.cast()) },
    sift_prefix_put_head: |s, px| unsafe {
        f2s::root::scope_api::sift_prefix_put_head(&mut *s.cast(), &*px.cast());
    },
    sift_granule_part_dict: |v, col, kind| unsafe {
        f2s::granule::codes::sift_granule_part_dict(v.cast(), col, kind).cast()
    },
    sift_tid_hash_build: |rows, level, gstart, ng, rpack, len| unsafe {
        f2s::part::tid::sift_tid_hash_build(rows.cast(), level, gstart, ng, rpack, len)
    },
    sift_tid_hash_build_add: |b, tids, n| unsafe { f2s::part::tid::sift_tid_hash_build_add(b.cast(), tids, n) },
    sift_tid_hash_build_begin: |b, nrows, ng, len| unsafe {
        f2s::part::tid::sift_tid_hash_build_begin(b.cast(), nrows, ng, len);
    },
    sift_tid_hash_build_end: |b, dir, ng| unsafe { f2s::part::tid::sift_tid_hash_build_end(b.cast(), dir.cast(), ng) },
};
