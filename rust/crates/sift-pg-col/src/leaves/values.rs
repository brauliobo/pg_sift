use super::{ErrorBuf, Handle, Status};

unsafe extern "C" {

    pub fn sift_cm_col_image_numeric(len: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_dc_dict_set_built(p0: Handle, cb: Handle, p2: Handle);
    pub fn sift_cm_dc_pin_register(
        mcxt: Handle,
        ent_id: u64,
        unpin_cb: Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_dc_register(
        p0: Handle,
        p1: Handle,
        p2: Handle,
        p3: Handle,
        p4: Handle,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_dc_rel_exists(
        spc_oid: u64,
        rel_number: u64,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_jb_get_key(
        cont: Handle,
        key: Handle,
        len: i64,
        jbv_buf: Handle,
        p3: Handle,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_jb_iter_init(cont: Handle, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_jb_iter_next(
        it_io: Handle,
        jbv_buf: Handle,
        p2: Handle,
        out: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_jsonb_desc_attr_info(typid: u64) -> bool;
    pub fn sift_cm_jsonb_present_mask(info: u64, col: i64, out: *mut bool);
    pub fn sift_cm_jsonb_shred_ensure(p1: Handle, p0: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_jsonb_shred_row_fill(
        b0: bool,
        u0: u64,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_numeric_scale(p0: Handle, out: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_recheck_numeric_int8(p0: Handle, out_i0: *mut i64, out_b0: *mut bool);
    pub fn sift_cm_recheck_value_text(p0: Handle, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_shape_decide(
        p2: Handle,
        p0: Handle,
        i1: i64,
        unary: bool,
        fn_info: Handle,
        operand: u64,
        negate: bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_shape_elem_key(typid: u64, operand: u64, out: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_shape_fmgr_init(
        mcxt: Handle,
        shape: i64,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_shape_inet_info(
        u0: u64,
        out_b0: *mut bool,
        out_i1: *mut i64,
        out_u1: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_shape_range_deser(
        u0: u64,
        out_b0: *mut bool,
        out_b1: *mut bool,
        out_b2: *mut bool,
        out_b3: *mut bool,
        out_i3: *mut i64,
        out_i1: *mut i64,
        out_i2: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_shape_range_elem_oid(typid: u64, out: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_shred_call_pay_fn(
        p0: Handle,
        p1: Handle,
        out_p2: *mut Handle,
        out_u0: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_shred_ctx_create(
        small: bool,
        parent: Handle,
        cached: bool,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_shred_held_int(len: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_types_att_info(
        p0: Handle,
        out_u0: *mut u64,
        out_i0: *mut i64,
        out_p1: *mut Handle,
    );
    pub fn sift_cm_types_datum_to_values(
        p0: Handle,
        p1: Handle,
        u0: u64,
        attlen: i64,
        attbyval: bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_types_format_type(typid: u64, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_types_key_numeric(key: i64, scale: i64, out: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_types_numeric_datum_detoast(
        u0: u64,
        out_p0: *mut Handle,
        out_u1: *mut u64,
        out_u2: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_types_numeric_fits(
        value: u64,
        scale: i64,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_types_numeric_image(
        value: u64,
        b0: bool,
        out_p0: *mut Handle,
        out_i1: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_types_numeric_is_nan(value: u64, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_types_numeric_is_special_or_scale(
        value: u64,
        expected_scale: i64,
        out: *mut bool,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_types_numeric_key_slow(
        value: u64,
        i1: i64,
        round: i64,
        out: *mut i64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_types_numeric_wide_key(
        value: u64,
        i1: i64,
        round: i64,
        out: *mut Handle,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_types_values_to_datum(
        p0: Handle,
        p1: Handle,
        cx: Handle,
        typlen: i64,
        out: *mut u64,
        eb: ErrorBuf,
    ) -> Status;
    pub fn sift_cm_types_w128_numeric(txt: Handle, out: *mut u64, eb: ErrorBuf) -> Status;
}
