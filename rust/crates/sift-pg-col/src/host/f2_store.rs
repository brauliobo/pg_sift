use core::ffi::c_char;
#[cfg(feature = "host-pg")]
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;
use sift_abi::{SiftErrBuf, SiftStatus};
host_group! { f2_store: F2StoreHost {
    #[cfg(feature = "host-pg")]
    raw sift_f2d_current_mcxt() -> *mut HostMemCtx;
    raw sift_rs_cc_buf_free(ptr: *mut u8, len: usize, cap: usize);
    raw find_member(
        n: *const crate::host::types::CSiftShredNode,
        key: *const c_char,
        len: i32,
        pos: *mut i32
    ) -> *mut crate::host::types::CSiftShredMember;
    raw sift_rs_shred_spec_parse(
        text: *const c_char,
        one_level: bool,
        out_spec: *mut *mut crate::host::types::CSiftShredSpec,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw pg_mcxt_delete(cx: *mut sift_abi::HostMemCtx);
    #[cfg(feature = "host-pg")]
    raw pg_mcxt_reset(cx: *mut sift_abi::HostMemCtx);
    #[cfg(feature = "host-pg")]
    raw_c sift_epoch_parse(spec: *const c_char, kind: *mut u32, mult: *mut u32) -> *const c_char;
    #[cfg(feature = "host-pg")]
    raw sift_r3_dv_mask64(
        g: *const crate::host::types::CDvGran,
        snap: Option<&sift_abi::HostSnap>,
        words128: *mut u64,
        out: *mut u16,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_stage_has_pending(rel: *mut sift_abi::HostRel) -> bool;
    raw sift_mstats_set_ndv_exact(b: *mut crate::host::types::SiftMStatsBuilder, c: i32, ndv: u32);
    #[cfg(feature = "host-pg")]
    raw resolve_identity(
        heap: &sift_abi::HostRel,
        index: &sift_abi::HostRel,
        referenced_key: i16,
        inspect_header: bool
    ) -> core::result::Result<crate::host::types::CJournalIdentity, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    checked sift_r3_gpu_admit_part_pg(
        walk_p: *mut c_void,
        part_idx: i32,
        d: *const crate::host::types::CPartDesc,
        _cls: i32,
        _xmin_val: u64,
        plan_cx: &HostMemCtx,
        out: *mut crate::f2::gpu_plan::CR3AdmittedPart,
        why_out: *mut *const c_char,
        ok_out: *mut bool);
    #[cfg(feature = "host-pg")]
    checked sift_r3_gpu_key_prune_begin(
        q: &crate::f2::gpu_plan::GpuColumns<'_>,
        plan_cx: &HostMemCtx,
        kp_out: &mut *mut c_void,
        possible_out: &mut bool,
        has_in_vals_out: &mut bool,
        nkey_out: &mut i32);
    #[cfg(feature = "host-pg")]
    checked sift_r3_gpu_needs_heap_vet(
        q: &crate::f2::gpu_plan::GpuColumns<'_>,
        vet_out: &mut bool);
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_part_spans(
        q: &crate::f2::gpu_plan::GpuColumns<'_>,
        part: *const crate::host::types::CSiftPart,
        kp_p: *const c_void,
        plan_cx: &HostMemCtx,
        spans_out: *mut *mut [u32; 2],
        nspans_out: *mut i32,
        err: &mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    checked sift_r3_gpu_plan_begin_walk(
        q: &crate::f2::gpu_plan::GpuColumns<'_>,
        mcxt: Option<&HostMemCtx>,
        plan_cx: &HostMemCtx,
        vet: bool,
        walk_out: *mut *mut c_void,
        view_out: *mut *const sift_abi::handles::SiftPlanSnapshot,
        manifest_out: *mut u64,
        npartitions_out: *mut i32,
        xmin_out: *mut u64);
    #[cfg(feature = "host-pg")]
    checked sift_r3_gpu_plan_desc_at(
        walk_p: *mut c_void,
        part_idx: i32,
        j: i32,
        kp_p: *const c_void,
        has_in_vals: bool,
        has_cd: bool,
        desc_out: *mut *const crate::host::types::CPartDesc,
        skip_out: *mut bool);
    #[cfg(feature = "host-pg")]
    checked sift_r3_gpu_plan_part_begin(
        walk_p: *mut c_void,
        part_idx: i32,
        nparts_out: &mut i32,
        has_l0_out: &mut bool,
        has_cd_out: &mut bool);
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_plan_part_end(walk_p: *mut c_void);
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_plan_walk_end(walk_p: *mut c_void);
    #[cfg(feature = "host-pg")]
    raw sift_r3_gpu_release_pin(slot_ptr: *mut c_void);
    #[cfg(feature = "host-pg")]
    checked sift_f2d_prefetch_blocks_try(
        rel: &sift_abi::HostRel,
        blks: &[u32]);
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_damage_data(rel: &sift_abi::HostRel, part_gen: u64, err: &mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_resolve_index_col(
        index: &sift_abi::HostRel,
        relation: Option<&sift_abi::handles::SiftColRel>,
        c: sift_sketches::kll::KllSpecCol<'_>) -> Result<(u32, i32), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_can_sketch(heap: u32) -> Result<bool, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_exec_exact(
        sql: &core::ffi::CStr,
        scalar: bool,
        ps_datum: usize) -> Result<Option<usize>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_heap_qualname(heap: u32) -> Result<String, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_index_sketch(
        t: &crate::f2::kll_sql::CR3KllTarget,
        sk: &mut sift_pg_core::kll::SiftKll) -> Result<bool, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_out_of_range(p: f64, err: &mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_quote_ident(ident: &core::ffi::CStr) -> Result<String, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_resolve_target(
        relid: u32,
        col: &core::ffi::CStr,
        t: &mut crate::f2::kll_sql::CR3KllTarget) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_kll_sql_type_mismatch(col: &core::ffi::CStr, err: &mut SiftErrBuf) -> SiftStatus;
} }
