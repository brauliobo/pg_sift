//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_pb: PlanPbHooks;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_agg_topk_offset_cost(n: f64, k: f64, page: f64) -> f64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_arm_priced(ar: *mut core::ffi::c_void, sc: f64, nm: f64);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_arm_refused_by(ar: *mut core::ffi::c_void, w: u32, dt: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_arm_used(lv: core::ffi::c_int, ar: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_group_exprs_of(r: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_group_spill_cost(s: *mut core::ffi::c_void, g: f64, r: f64, nb: *mut f64) -> f64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_kind_takes(k: u32, t: u32) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_normal_cost(l: *mut sift_abi::HostRelOptInfo, k: f64) -> f64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_plan_base_relids(r: *mut core::ffi::c_void, l: *mut sift_abi::HostRelOptInfo) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_refuse(ar: *mut core::ffi::c_void, w: u32, dt: *mut core::ffi::c_void, sc: f64, nm: f64);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_text_qual_of(cl: *mut core::ffi::c_void, ri: u32, q: *mut core::ffi::c_void, co: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_base_lead_att(ri: u32, tb: bool, ix: *mut sift_abi::HostIndexOptInfo) -> i16;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_clause_prune(r: *mut sift_abi::HostPlannerInfo, cl: *mut core::ffi::c_void, ld: i16) -> f64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_quals_sel(r: *mut sift_abi::HostPlannerInfo, q: *mut core::ffi::c_void, vr: core::ffi::c_int) -> f64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_star_scan_keys(r: *mut core::ffi::c_void, ix: *mut core::ffi::c_void, ks: *mut core::ffi::c_void, nk: core::ffi::c_int, im: u32, n: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_table_prune(r: *mut sift_abi::HostPlannerInfo, ri: u32, cl: *mut core::ffi::c_void, ld: i16) -> f64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_two_dim_cost(ap: *mut core::ffi::c_void) -> f64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_two_shared_savings(ap: *mut core::ffi::c_void) -> f64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_var_clustered(r: *mut core::ffi::c_void, v: *mut core::ffi::c_void, ld: i16) -> f64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_win_compatible_order(wcs: *mut sift_abi::PgList, te: *mut core::ffi::c_void, bo: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_win_frame(wc: *mut core::ffi::c_void, rg: *mut core::ffi::c_void, hf: *mut core::ffi::c_void, fr: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_win_rolling_frame(wc: *mut core::ffi::c_void, o: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_window_alloc(sp: *mut core::ffi::c_void, np: core::ffi::c_int, no: core::ffi::c_int, nf: core::ffi::c_int);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_window_datum(s: *mut core::ffi::c_void, f: core::ffi::c_int, v: *mut core::ffi::c_void) -> u64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_window_open(cx: *mut core::ffi::c_void, sp: *mut core::ffi::c_void, sr: *mut core::ffi::c_void, cy: *mut core::ffi::c_void, em: *mut core::ffi::c_void, ea: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_window_step(r: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_datebin_raise(s: u32);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_numavg_datum(a: *mut core::ffi::c_void) -> u64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_text_qual_holds(q: *const core::ffi::c_void, p: *const u8, len: u32) -> bool;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_agg_fetch_cost(is_table: bool) -> f64;
}
