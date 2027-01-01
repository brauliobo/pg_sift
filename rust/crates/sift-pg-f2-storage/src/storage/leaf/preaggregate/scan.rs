use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub fn sift_pg_f2store_builtin_ctzll(p_1: *mut c_void, u_0: u64, w_1: u32, s_1: i32, b_0: bool, b_1: bool, b_2: bool, b_3: bool);
    pub fn sift_pg_f2store_check_for_serializable_conflict_out_needed(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostSnap, b_0: *mut bool);
    pub fn sift_pg_f2store_agg_key_bin_107_0(p_0: *mut *mut c_void, u_0: u64);
    pub fn sift_pg_f2store_agg_correction_view_107_0(p_0: *mut c_void, p_1: *mut bool, p_2: *mut *mut c_void);
    pub fn sift_pg_f2store_preagg_cond_open(p_0: *mut *mut sift_abi::HostRel, p_1: *mut c_void);
    pub fn sift_pg_f2store_preagg_cd_read(p_0: *mut *mut sift_abi::HostRel, p_1: *mut c_void, p_2: *mut c_void);
    pub fn sift_pg_f2store_preagg_cd_granule_digest(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut *mut c_void, u_0: u64);
    pub fn sift_pg_f2store_preagg_packed_dv(p_0: *mut *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, u_0: u64, u_1: u64);
    pub fn sift_pg_f2store_f2_deletes_heard(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostSnap, b_0: *mut bool);
    #[link_name = "sift_pg_f2scan_stage_flush"]
    pub fn sift_pg_f2store_stage_flush(p_0: *mut sift_abi::HostRel);
    pub fn sift_pg_f2store_agg_note_preagg_used(u_0: u64);
    pub fn sift_pg_f2store_derived_cursor_open(p_0: *mut *mut sift_abi::HostRel, p_1: *mut c_void, p_2: *mut c_void);
    pub fn sift_pg_f2store_agg_qual_plan_optional(p_0: *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut *mut sift_abi::PgList, p_3: *mut *mut sift_abi::PgList, s_1: *mut i32, b_0: *mut bool);
    pub fn sift_pg_f2store_f2_pin_dv_granule(p_0: *mut sift_abi::HostRel, p_1: *mut c_void, p_2: *mut c_void, p_4: *mut *mut c_void, u_0: u64, u_1: u64, b_0: *mut bool);
    pub fn sift_pg_f2store_open(p_0: *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut c_void, p_3: *mut c_void, p_4: *mut *mut c_void, u_0: u64, u_1: u64);
    pub fn sift_pg_f2store_changes(p_0: *mut *mut c_void, u_0: u64);
    pub fn sift_pg_f2store_preagg_cd_prior_granule(p_0: *mut *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut c_void, p_3: *mut u64, u_0: u64, u_1: u64);
    pub fn sift_pg_f2store_agg_qual_scankeys(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::PgList, p_2: *mut sift_abi::PgList, p_3: *mut c_void, p_4: *mut *mut c_void, s_1: *mut i32, s_2: *mut i32);
    pub fn sift_pg_f2store_dvd_horizon_open(p_0: *mut c_void);
}
