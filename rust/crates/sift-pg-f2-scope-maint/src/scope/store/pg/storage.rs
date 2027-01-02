use core::ffi::{c_char, c_int, c_void};
use sift_abi::handles::{
    ColView, SiftByteRange, SiftCDict, SiftColPred, SiftConnKeys, SiftConnPred, SiftDerivedLinkHeader,
    SiftDictPredCache, SiftF2ColMap, SiftF2ScopeCell, SiftF2Store, SiftGranuleView, SiftKeyMap, SiftKeyStore,
    SiftListLookupDecl, SiftParBarrier, SiftParLeader, SiftParMember, SiftPart, SiftPartDict, SiftPartTailView,
    SiftPreaggGroupHdr, SiftPreaggPart, SiftScopeOptions, SiftScopeSpec, SiftXlog,
};
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_col::gran::{chunk_api, tramps as gran_tramps};
use sift_pg_col::ks_catalog;
use sift_pg_f2_storage::storage::abi::{SIFT_DICT_KIND_STR, consts::SIFT_IOS_MAINT_SEQ};
use sift_pg_sys::pg::{self, ExprState, ScanKeyData, Tuplesortstate};
#[cfg(feature = "testing")]
#[inline]
pub(super) unsafe extern "C" fn sift_f2s_pg_relation_open(
    u1: u64,
    out_p0: *mut *mut HostRel,
    error: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(error, || {
            *out_p0 = sift_pg_base::pg::server::relation_open(u1 as u32, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK);
        })
    }
}
sift_pg_base::pg_try_status_fns! {
    pub(super) sift_f2s_pg_index_open(u1: u64, out_p0: *mut *mut HostRel) => *out_p0 = sift_pg_base::pg::server::index_open(u1 as u32, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK);
    pub(super) sift_f2s_pg_pull_var_clause(p0: *const sift_abi::PgNode, out_p1: *mut *mut sift_abi::PgList) => *out_p1 = sift_pg_base::pg::server::pull_var_clause(p0.cast_mut(), 0);
    pub(super) sift_f2s_pg_lappend_int(i0: i64, p0: *mut sift_abi::PgList) => { let slot = p0.cast::<*mut sift_abi::PgList>(); *slot = sift_pg_base::pg::server::lappend_int(*slot, i0 as core::ffi::c_int); };
    pub(super) sift_f2s_pg_lappend(p0: *mut sift_abi::PgList, p1: *mut c_void) => { let slot = p0.cast::<*mut sift_abi::PgList>(); *slot = sift_pg_base::pg::server::lappend(*slot, p1); };
    pub(super) sift_f2s_pg_lappend_oid(p0: *mut sift_abi::PgList, u1: u64) => { let slot = p0.cast::<*mut sift_abi::PgList>(); *slot = sift_pg_base::pg::server::lappend_oid(*slot, u1 as u32); };
    pub(super) sift_f2s_pg_dsa_free(p0: *mut sift_abi::PgDsaArea, u1: u64) => sift_pg_base::pg::server::dsa_free(p0, u1);
    pub(super) sift_f2s_pg_tuplesort_performsort(p0: *mut Tuplesortstate) => sift_pg_base::pg::server::tuplesort_performsort(p0);
    pub(super) sift_f2s_pg_tuplesort_end(p0: *mut Tuplesortstate) => sift_pg_base::pg::server::tuplesort_end(p0);
    pub(super) sift_f2s_pg_relation_get_index_list(p0: *mut HostRel, out_p1: *mut *mut sift_abi::PgList) => *out_p1 = sift_pg_base::pg::externs::RelationGetIndexList(p0);
    pub(super) sift_f2s_pg_relation_get_index_predicate(p0: *mut HostRel, out_p1: *mut *mut sift_abi::PgList) => *out_p1 = sift_pg_agg_plan::plan::host::exec::leaf::RelationGetIndexPredicate(p0.cast()).cast();
    pub(super) sift_f2s_pg_relation_get_index_expressions(p0: *mut HostRel, out_p1: *mut *mut sift_abi::PgList) => *out_p1 = sift_pg_agg_plan::plan::host::exec::leaf::RelationGetIndexExpressions(p0.cast()).cast();
    pub(super) sift_f2s_pg_derived_request_delayed(p0: *mut HostRel) => crate::preagg::pdl::derived_am::sift_derived_request_delayed(&*p0);
    pub(super) sift_f2s_pg_part_granule_dir(p0: *mut HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, out_p2: *mut *mut sift_abi::ffi::CSiftGranuleDesc) => *out_p2 = chunk_api::sift_part_granule_dir(p0, p1.cast()).cast();
    pub(super) sift_f2s_pg_part_read_granule_cols(p0: *mut HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, p2: *const bool, p3: *const sift_abi::ffi::CSiftGranuleDesc, u1: u64, out_p4: *mut *mut c_char) => *out_p4 = chunk_api::sift_part_read_granule_cols(p0, p1.cast(), u1 as u32, p2, p3.cast_mut().cast());
    pub(super) sift_f2s_pg_part_read_granule_into(rel: *mut HostRel, part: *mut sift_pg_col::host::types::CSiftPart, want: *const bool, gd: *const sift_abi::ffi::CSiftGranuleDesc, rec: *mut c_char, u1: u64) => chunk_api::sift_part_read_granule_into(rel, part.cast(), u1 as u32, want, gd.cast(), rec);
    pub(super) sift_f2s_pg_part_read_ranges(i0: i64, p0: *mut HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, p2: *const SiftByteRange, p3: *mut c_char) => sift_pg_f2_storage::storage::part::base::api::sift_part_read_ranges(p0, p1.cast(), p2.cast(), i0 as c_int, p3, SIFT_IOS_MAINT_SEQ);
    pub(super) sift_f2s_pg_part_read_nonnull_rows(i0: i64, p0: *mut HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, p2: *const sift_abi::ffi::CSiftGranuleDesc, p3: *mut u16, u1: u64, out_u2: *mut u64) => *out_u2 = chunk_api::sift_part_read_nonnull_rows(p0, p1.cast(), p2.cast(), i0 as c_int, p3, u1 as u16) as u64;
    pub(super) sift_f2s_pg_part_read_vers(p0: *mut HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, p2: *const sift_abi::ffi::CSiftGranuleDesc, u1: u64, out_p3: *mut *mut sift_abi::ffi::CSiftRowVer) => *out_p3 = chunk_api::sift_part_read_vers(p0, p1.cast(), p2.cast(), u1 as u32).cast();
    pub(super) sift_f2s_pg_part_read_tstride(p0: *mut HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, u1: u64, out_i0: *mut i64, out_p2: *mut *mut sift_abi::ffi::CSiftTimeStride) => {
        let mut n: c_int = 0;
        *out_p2 = chunk_api::sift_part_read_tstride(p0, p1.cast(), u1 as u32, &mut n).cast();
        *out_i0 = i64::from(n);
    };
    pub(super) sift_f2s_pg_part_read_tids(p0: *mut HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, p2: *const sift_abi::ffi::CSiftGranuleDesc, u1: u64, out_p3: *mut *mut u64) => *out_p3 = chunk_api::sift_part_read_tids(p0, p1.cast(), p2.cast(), u1 as u32);
    pub(super) sift_f2s_pg_part_dict_load(i0: i64, p0: *mut HostRel, p1: *mut sift_pg_col::host::types::CSiftPart, out_p2: *mut *mut SiftPartDict) => *out_p2 = chunk_api::sift_part_dict_load(p0, p1.cast(), i0 as c_int, c_int::from(SIFT_DICT_KIND_STR)).cast_mut().cast();
    pub(super) sift_f2s_pg_tier_host_prime(i0: i64, p0: *mut HostRel, p1: *const sift_pg_base::abi::CSiftPartDesc) => sift_pg_f2_storage::storage::tier::build_anchor::sift_tier_host_prime(&*p0, p1.cast(), i0 as c_int);
    pub(super) sift_f2s_pg_granule_open_part(rel: *mut HostRel, part: *mut sift_pg_col::host::types::CSiftPart, rec: *const c_char, gd: *const sift_abi::ffi::CSiftGranuleDesc, view: *mut crate::scope::store::cfg::structs::CGranuleView, u1: u64) => view.cast::<sift_pg_col::host::types::CGranuleView>().write(chunk_api::sift_granule_open_part(rel, part.cast(), rec, u1 as u32, gd.cast()));
    pub(super) sift_f2s_pg_granule_tids(p0: *const SiftGranuleView, p1: *mut u64) => gran_tramps::sift_granule_tids(p0.cast(), p1);
    pub(super) sift_f2s_pg_granule_ints(i0: i64, p0: *const SiftGranuleView, p1: *mut i64, p2: *mut bool) => chunk_api::sift_granule_ints(p0.cast(), i0 as c_int, p1, p2);
    pub(super) sift_f2s_pg_granule_f8(i0: i64, p0: *const SiftGranuleView, p1: *mut f64, p2: *mut bool) => chunk_api::sift_granule_f8(p0.cast(), i0 as c_int, p1, p2);
    pub(super) sift_f2s_pg_granule_strs(i0: i64, p0: *const SiftGranuleView, p1: *mut sift_pg_base::abi::CSiftStrCell) => chunk_api::sift_granule_strs(p0.cast(), i0 as c_int, p1);
    pub(super) sift_f2s_pg_granule_str_codes(i0: i64, p0: *const SiftGranuleView, p1: *mut u32, p2: *mut bool, p3: *mut sift_pg_base::abi::SiftGranuleDict, out_u1: *mut u64) => *out_u1 = chunk_api::sift_granule_str_codes(p0.cast(), i0 as c_int, p1, p2, p3.cast()) as u64;
    pub(super) sift_f2s_pg_granule_point_strs(i0: i64, p0: *const SiftGranuleView, p1: *const u16, p2: *mut sift_pg_base::abi::CSiftStrCell, u1: u64) => chunk_api::sift_granule_point_strs(p0.cast(), i0 as c_int, p1, u1 as u16, p2);
    pub(super) sift_f2s_pg_granule_point_ints(i0: i64, p0: *const SiftGranuleView, p1: *const u16, p2: *mut i64, p3: *mut bool, u1: u64) => chunk_api::sift_granule_point_ints(p0.cast(), i0 as c_int, p1, u1 as u16, p2, p3);
    pub(super) sift_f2s_pg_granule_point_f8(i0: i64, p0: *const SiftGranuleView, p1: *const u16, p2: *mut f64, p3: *mut bool, u1: u64) => chunk_api::sift_granule_point_f8(p0.cast(), i0 as c_int, p1, u1 as u16, p2, p3);
    pub(super) sift_f2s_pg_granule_tags(i0: i64, p0: *const SiftGranuleView, p1: *mut u8) => { let _ = chunk_api::sift_granule_tags(p0.cast(), i0 as c_int, p1); };
    pub(super) sift_f2s_pg_derived_part_id(p0: *mut HostRel, out_u1: *mut u64) => *out_u1 = u64::from(crate::preagg::pdl::derived_am::sift_derived_part_id(&*p0));
    pub(super) sift_f2s_pg_dict_pred_prepare(p0: *const SiftColPred, p1: *const SiftPartDict, out_p2: *mut *mut SiftDictPredCache, out_u1: *mut u64) => {
        if p1.is_null() {
            (*out_p2, *out_u1) = (core::ptr::null_mut(), u64::MAX);
        } else {
            let dt = &*p1.cast::<crate::scope::store::cfg::structs::CPartDict>();
            let dc = gran_tramps::sift_dict_pred_prepare(p0.cast(), dt.n, dt.off, dt.bytes);
            *out_p2 = dc.cast();
            *out_u1 = if dc.is_null() { u64::MAX } else { (*dc.cast::<sift_pg_col::host::types::CR3DictPredCache>()).n_matches as u64 };
        }
    };
    pub(super) sift_f2s_pg_keystore_open(u1: u64, out_p0: *mut *mut SiftKeyStore) => {
        let ks = ks_catalog::sift_keystore_open(u1 as u32, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK);
        ks_catalog::sift_keystore_refresh(ks);
        *out_p0 = ks.cast();
    };
    pub(super) sift_f2s_pg_keystore_close(p0: *mut SiftKeyStore) => ks_catalog::sift_keystore_close(p0.cast());
    pub(super) sift_f2s_pg_keystore_word_codes(p0: *mut SiftKeyStore, p1: *const i64, p2: *mut i64, p3: *mut u32, p4: *mut u32, p5: *mut bool, u1: u64, u2: u64, out_u3: *mut u64) => *out_u3 = u64::from(ks_catalog::sift_keystore_word_codes(p0.cast(), p1, u1 as u32, p2.cast(), p3, p4, p5, u2 as u32));
    pub(super) sift_f2s_pg_keystore_find(i0: i64, p0: *mut HostRel, out_u1: *mut u64) => *out_u1 = u64::from(ks_catalog::sift_keystore_find(p0.as_ref(), i0 as i16));
    pub(super) sift_f2s_pg_part_page_block(p0: *const SiftPart, u1: u64, out_u2: *mut u64) => *out_u2 = u64::from(sift_pg_f2_storage::storage::part::base::api::sift_part_page_block(p0.cast(), u1));
    pub(super) sift_f2s_pg_buffer_get_block_number(i0: i64, p0: *mut SiftXlog, out_p1: *mut *mut c_char, out_p2: *mut *mut c_char, out_u1: *mut u64) => {
        let x = &*p0.cast::<sift_pg_f2_storage::manifest::pg_io::CSiftXlog>();
        let idx = i0 as usize;
        *out_u1 = u64::from(pg::BufferGetBlockNumber(x.buf[idx]));
        *out_p1 = x.page[idx].cast();
        *out_p2 = pg::BufferGetPage(x.buf[idx]).cast();
    };
    pub(super) sift_f2s_pg_null_test(p0: *const sift_abi::PgList, out_i0: *mut i64, out_u1: *mut u64, out_u2: *mut u64) => {
        let pred = p0.cast::<pg::List>();
        if !pred.is_null() && (*pred).length == 1 {
            let n = (*(*pred).elements).ptr_value.cast::<pg::Node>();
            if !n.is_null() && (*n).type_ == pg::NodeTag::T_NullTest {
                let t = &*n.cast::<pg::NullTest>();
                if !t.argisrow && !t.arg.is_null() && (*t.arg.cast::<pg::Node>()).type_ == pg::NodeTag::T_Var {
                    *out_u1 = 1;
                    *out_i0 = i64::from((*t.arg.cast::<pg::Var>()).varattno);
                    *out_u2 = u64::from(t.nulltesttype == pg::NullTestType::IS_NULL);
                }
            }
        }
    };
}
sift_pg_base::pg_status! {
    pub(super) fn sift_f2s_pg_f2s_lock_heap_nowait(p0: *mut sift_abi::HostRel, out_p1: *mut *mut sift_abi::HostRel, out_u1: *mut u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_table_open_collect_derived_vec(u1: u64, out_p0: *mut *mut sift_abi::HostRel);
    pub(super) fn sift_f2s_pg_scope_fact_oid(p0: *mut sift_abi::HostRel, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_conn_relation_oid(p0: *const core::ffi::c_char, p1: *const core::ffi::c_char, u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_relid_relam(u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_derived_base_oid(p0: *mut sift_abi::HostRel, u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_am_oid_is_derived(u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_list_lookup_option(p0: *mut sift_abi::HostRel, out_p1: *mut *mut SiftListLookupDecl);
    pub(super) fn sift_f2s_pg_catalog_ams(out_u1: *mut u64, out_u2: *mut u64, out_u3: *mut u64, out_u4: *mut u64);
    pub(super) fn sift_f2s_pg_predicate_implied_by(p0: *const sift_abi::PgList, p1: *const sift_abi::PgList, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_derived_predicate_ok(p0: *const sift_abi::PgList, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_scope_resolve(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostRel, u1: u64);
    pub(super) fn sift_f2s_pg_scope_journals_validate();
    pub(super) fn sift_f2s_pg_scope_keystores(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostRel);
    pub(super) fn sift_f2s_pg_scope_take(i0: i64, p0: *mut sift_abi::HostRel, p1: *mut HostSnap, p2: *mut sift_abi::ffi::CSiftConnStamp, out_i1: *mut i64);
    pub(super) fn sift_f2s_pg_scope_vouch(i0: i64, p0: *mut sift_abi::HostRel, p1: *const sift_abi::ffi::CSiftConnStamp, p2: *mut HostSnap, out_i1: *mut i64);
    pub(super) fn sift_f2s_pg_scope_changed(i0: i64, p0: *mut sift_abi::HostRel, p1: *const sift_abi::ffi::CSiftConnStamp, p2: *mut HostSnap, p3: *const i64, p4: *mut sift_pg_base::abi::engine::CSiftKeyMap, p5: *mut SiftConnKeys, u1: u64, u2: u64, out_i1: *mut i64);
    pub(super) fn sift_f2s_pg_scope_has_journal(i0: i64, p0: *mut sift_abi::HostRel, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_scope_relation(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostRel, p2: *const SiftScopeSpec, out_i1: *mut i64, out_i2: *mut i64, out_p3: *mut *mut sift_abi::HostRel);
    pub(super) fn sift_f2s_pg_scope_relation_index(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostRel, p2: *const SiftScopeSpec, out_i1: *mut i64, out_i2: *mut i64, out_p3: *mut *mut sift_abi::HostRel, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_split_identifier_string(p0: *const core::ffi::c_char, out_p1: *mut *mut sift_abi::PgList, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_stage_has_pending(p0: *mut sift_abi::HostRel, p1: *mut HostSnap, out_i0: *mut i64);
    pub(super) fn sift_f2s_pg_tbl_f2_fold_col_deltas(p0: *mut sift_abi::HostRel, u1: u64);
    pub(super) fn sift_f2s_pg_build_col_map(p0: *const SiftF2Store, p1: *mut sift_abi::HostRel, p2: *mut sift_pg_col::host::types::CSiftPart, out_p3: *mut *mut SiftF2ColMap);
    pub(super) fn sift_f2s_pg_pag_group(i0: i64, p0: *const SiftPreaggPart, p1: *mut core::ffi::c_char, u1: u64, out_i1: *mut i64, out_p2: *mut *mut SiftPreaggGroupHdr, out_u2: *mut u64, out_u3: *mut u64);
    pub(super) fn sift_f2s_pg_pag_measure(i0: i64, i1: i64, p0: *const SiftPreaggPart, p1: *mut SiftPreaggGroupHdr, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_col_delta_data_head(p0: *mut sift_abi::HostRel, p1: *const SiftPartTailView, u1: u64, u2: u64, out_u3: *mut u64);
    pub(super) fn sift_f2s_pg_col_delta_disk_reader(p0: *mut sift_abi::HostRel, u1: u64, u2: u64, u3: u64, out_u4: *mut u64, out_u5: *mut u64, out_u6: *mut u64, out_u7: *mut u64);
    pub(super) fn sift_f2s_pg_rowbuf_cell(i0: i64, i1: i64, p0: *const sift_abi::HostRowBuf, p1: *mut SiftF2ScopeCell);
    pub(super) fn sift_f2s_pg_keymap_bytes(i0: i64, p0: *mut sift_pg_base::abi::engine::CSiftKeyMap, p1: *mut SiftKeyStore, out_p2: *mut *mut core::ffi::c_char, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_keystore_find_code(p0: *mut sift_pg_base::abi::engine::CSiftKeyMap, p1: *mut SiftKeyStore, p2: *const core::ffi::c_char, u1: u64, out_i0: *mut i64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_cdict_intern(p0: *mut SiftCDict, p1: *const core::ffi::c_char, u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_derived_identity(p0: *mut sift_abi::HostRel, p1: *mut sift_pg_table::types::CSiftF2Store, p2: *mut sift_abi::HostRel, p3: *mut SiftDerivedLinkHeader);
    pub(super) fn sift_f2s_pg_col_meta_read_transform_find_lineage_ref(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::ffi::CSiftManifestScopeRef, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_run_in_subxact(p0: *mut c_void, p1: *mut sift_abi::HostRel, u1: u64, u2: u64, out_u3: *mut u64);
    pub(super) fn sift_f2s_pg_par_pool_start(i0: i64, p0: *mut c_void, p1: *mut c_void, p2: *mut c_void);
    pub(super) fn sift_f2s_pg_dsa_allocate(p0: *mut sift_abi::PgDsaArea, p1: *const c_void, u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_par_barrier_await(i0: i64, i1: i64, p0: *mut SiftParMember, p1: *mut SiftParBarrier, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_par_enter(out_p0: *mut *mut SiftParLeader);
    pub(super) fn sift_f2s_pg_register_snapshot_w6b_par_setup(i0: i64, p0: *mut SiftParLeader, p1: *mut HostSnap, u1: u64, u2: u64, out_u3: *mut u64);
    pub(super) fn sift_f2s_pg_par_launch(i0: i64, p0: *mut SiftParLeader, p1: *const core::ffi::c_char, p2: *mut sift_abi::HostRel, p3: *mut SiftParMember, out_i1: *mut i64, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_scope_am_options(p0: *mut sift_abi::HostRel, p1: *mut SiftScopeOptions);
    pub(super) fn sift_f2s_pg_create_executor_state(p0: *const sift_abi::PgList, p1: *mut sift_abi::PgTupleDesc, out_p2: *mut *mut sift_abi::PgExecutorState, out_p3: *mut *mut ExprState, out_p4: *mut *mut sift_abi::PgExprContext, out_p5: *mut *mut sift_abi::HostSlot);
    pub(super) fn sift_f2s_pg_exec_clear_tuple(p0: *mut sift_abi::HostSlot, p1: *mut sift_abi::PgExprContext, out_p2: *mut *mut HostMemCtx);
    pub(super) fn sift_f2s_pg_pred_match(i0: i64, i1: i64, i2: i64, i3: i64, rel: *mut sift_abi::HostRel, store: *mut sift_pg_table::types::CSiftF2Store, p1: *mut sift_abi::HostSlot, p2: *const SiftGranuleView, p3: *const ColView);
    pub(super) fn sift_f2s_pg_exec_store_virtual_tuple(p0: *mut sift_abi::HostSlot, p1: *mut ExprState, p2: *mut sift_abi::PgExprContext, p3: *mut HostMemCtx, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_tuplesort_begin_datum(i0: i64, out_p0: *mut *mut Tuplesortstate);
    pub(super) fn sift_f2s_pg_scope_note_map_sort_put(p0: *mut Tuplesortstate, p1: *const c_void, u1: u64);
    pub(super) fn sift_f2s_pg_tuplesort_getdatum(p0: *mut Tuplesortstate, p1: *mut c_void, out_u1: *mut u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_scope_key_eq_init(i0: i64, p0: *mut ScanKeyData, u1: u64, u2: u64, u3: u64);
    pub(super) fn sift_f2s_pg_scope_key_datum(i0: i64, p0: *mut sift_pg_base::abi::engine::CSiftKeyMap, u1: u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_scope_key_code(p0: *mut sift_pg_base::abi::engine::CSiftKeyMap, u1: u64, u2: u64, out_i0: *mut i64);
    pub(super) fn sift_f2s_pg_transaction_id_precedes(i0: i64, p0: *mut sift_abi::HostRel, u1: u64, u2: u64, out_u4: *mut u64);
    pub(super) fn sift_f2s_pg_f2s_pred_with_nonnull(i0: i64, i1: i64, p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostRel, p2: *mut sift_abi::HostRel, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_conn_probe_begin_on(i0: i64, p0: *mut sift_abi::HostRel, p1: *mut HostSnap, p2: *mut SiftKeyMap, p3: *mut SiftConnPred, p4: *const i64, p5: *mut c_void, u1: u64, u2: u64, u3: u64);
    pub(super) fn sift_f2s_pg_conn_pred_test(p0: *mut SiftConnPred, p1: *mut sift_abi::HostSlot, out_u1: *mut u64);
    pub(super) fn sift_f2s_pg_slot_getattr(i0: i64, i1: i64, p0: *mut sift_abi::HostSlot, out_u1: *mut u64, out_u2: *mut u64, out_u3: *mut u64, out_u4: *mut u64, out_u5: *mut u64);
    pub(super) fn sift_f2s_pg_xlog_start(p0: *mut sift_abi::HostRel, p1: *mut SiftXlog);
    pub(super) fn sift_f2s_pg_xlog_register(p0: *mut SiftXlog, p1: *mut sift_abi::HostRel, u1: u64, out_p2: *mut *mut core::ffi::c_char, out_p3: *mut *mut core::ffi::c_char);
    pub(super) fn sift_f2s_pg_page_expect(p0: *mut sift_abi::HostRel, p1: *const core::ffi::c_char, p2: *const SiftPart, u1: u64, u2: u64);
    pub(super) fn sift_f2s_pg_xlog_done(p0: *mut SiftXlog);
    pub(super) fn sift_f2s_pg_xlog_catch_release(p0: *mut SiftXlog, u1: u64);
    pub(super) fn sift_f2s_pg_mem_allocset_create(p0: *mut sift_abi::HostRel, u1: u64, u2: u64, u3: u64);
}
