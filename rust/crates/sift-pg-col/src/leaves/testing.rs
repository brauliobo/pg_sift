use super::{ErrorBuf, Handle, Status};
use core::ffi::c_char;

unsafe extern "C" {
    pub fn sift_cm_test_argument(p0: Handle, out: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_clear_floor(idx: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_column_count(idx: Handle, out: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_connect(ch: Handle, heap: Handle, pa: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_corrupt(p0: Handle, cmsg: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_create_schema(
        defs: Handle,
        i1: i64,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_damage_switch(
        u0: u64,
        raw: Handle,
        p3: Handle,
        idx: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_dir_parts(
        p0: Handle,
        p1: Handle,
        out_i0: *mut i64,
        out_p2: *mut Handle,
        out_p3: *mut Handle,
        out_p4: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_eq_selectivity(p0: Handle, out: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_flip_refused(
        p0: Handle,
        entry: Handle,
        off: u64,
        u1: u64,
        which: bool,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_float_output(d0: f64, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_format_one(p0: Handle, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_group_begin(
        u0: u64,
        b0: bool,
        i0: i64,
        i1: i64,
        i2: i64,
        i3: i64,
        out_p1: *mut Handle,
        out_p2: *mut Handle,
        out_u1: *mut u64,
        out_i4: *mut i64,
        out_i5: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_group_next(
        p0: Handle,
        outfn: u64,
        out_b0: *mut bool,
        out_u0: *mut u64,
        out_u2: *mut u64,
        out_u3: *mut u64,
        out_b1: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_has_dict(
        u0: u64,
        b0: bool,
        i1: i64,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_json_arg(p0: Handle, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_json_array(
        p0: Handle,
        out_p1: *mut Handle,
        out_p2: *mut Handle,
        out_p3: *mut Handle,
        out_p4: *mut Handle,
        out_p5: *mut Handle,
        out_i1: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_key_range(
        idx: Handle,
        top: Handle,
        ntop: i64,
        keys_buf: Handle,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_keyed_load(uv: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_memory_used(cx: Handle, out: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_numeric_input(p0: Handle, out: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_index_open(
        oid: u32,
        lock: i32,
        am_only: bool,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_parallel_query(
        u0: u64,
        i0: i64,
        sum_att: i64,
        i2: i64,
        i3: i64,
        i4: i64,
        parts: Handle,
        out: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_probe_journals(
        idx: Handle,
        i1: i64,
        i2: i64,
        out_i3: *mut i64,
        out_b0: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_read_parts(
        idx: Handle,
        b0: bool,
        out_i1: *mut i64,
        out_p2: *mut Handle,
        out_p3: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_record_keys(
        st: Handle,
        raw: Handle,
        slots: u64,
        out_u1: *mut u64,
        out_p3: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_reg_bool(
        name: *const c_char,
        desc: *const c_char,
        var: *mut bool,
        boot: bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_reg_int(
        name: *const c_char,
        desc: *const c_char,
        var: *mut i32,
        boot: i64,
        min: i64,
        max: i64,
        sighup: bool,
        unit_kb: bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_reg_real(
        name: *const c_char,
        desc: *const c_char,
        var: *mut f64,
        boot: f64,
        min: f64,
        max: f64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_reg_str(
        name: *const c_char,
        desc: *const c_char,
        show_id: i64,
        var: *mut *mut c_char,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_scan_info(
        idx: Handle,
        schema: *mut Handle,
        pagg: *mut Handle,
        callbacks: *mut Handle,
        ncols: *mut i64,
        shift: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_wait_scan(eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_scope_check(
        p0: Handle,
        idx: Handle,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_scope_floor(meta: Handle, i1: i64, floors: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_scope_members(
        heap: Handle,
        idx: Handle,
        kname: Handle,
        keys: Handle,
        i1: i64,
        out_p4: *mut Handle,
        out_u0: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_scope_rows(p1: Handle, b0: bool, rsi: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_scope_spec(
        idx: Handle,
        i2: i64,
        out_i1: *mut i64,
        out_p2: *mut Handle,
        out_i3: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_segment_bound(
        p1: Handle,
        lo: Handle,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_set_hash(u0: u64, idx: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_settle_begin(idx: Handle, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_settle_end(st: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_shift_partition(
        pk: u64,
        u1: u64,
        pn: Handle,
        idx: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_snapshot_key(
        p0: Handle,
        out_u0: *mut u64,
        out_u1: *mut u64,
        out_u2: *mut u64,
        out_i1: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_source_stats(
        p1: Handle,
        b0: bool,
        out_b1: *mut bool,
        out_d0: *mut f64,
        out_i1: *mut i64,
        out_p2: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_stats_column(stats: Handle, col: i32, dst: *mut f64);
    pub fn sift_cm_test_tomb_channel(
        p2: Handle,
        b0: bool,
        u0: u64,
        b1: bool,
        u1: u64,
        has_b3: bool,
        b3: bool,
        idx: Handle,
        out_u2: *mut u64,
        out_u3: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_tomb_info(p1: Handle) -> CmTestTombInfo;
    pub fn sift_cm_test_tomb_page(
        rel: Handle,
        u0: u64,
        b0: bool,
        b1: bool,
        out_b2: *mut bool,
        out_i1: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_unit_page(
        uv: Handle,
        uref: u64,
        i2: i64,
        p2: Handle,
        out: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_unit_room(out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_unknown_section(sp: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_update_dir(p1: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_value_output(
        p1: Handle,
        i1: i64,
        i2: i64,
        i3: i64,
        p2: Handle,
        len0: u64,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_visibility_count(
        rel: Handle,
        nblocks: u64,
        out_u1: *mut u64,
        out_u2: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_visibility_release(i1: i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_visibility_status(
        rel: Handle,
        u0: u64,
        out_i1: *mut i64,
        out_b2: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_test_wait(i1: i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_walk_begin(p1: Handle, log: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_walk_end(p1: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_test_walk_next(
        p1: Handle,
        buf: Handle,
        p4: Handle,
        out_p3: *mut Handle,
        out_u0: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
}

#[repr(C)]
pub struct CmTestTombInfo {
    pub entries: Handle,
    pub recent: Handle,
    pub nentries: u64,
    pub nrecent: u64,
    pub generation: u64,
}
