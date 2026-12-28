use super::*;

pub(crate) struct TwoOuterFillOutputsArgs<'a0, 'a1> {
    pub(crate) p_raw: &'a0 StreamOuterPlan,
    pub(crate) arm_idx: u8,
    pub(crate) words: *const *mut CSiftVec,
    pub(crate) row: u16,
    pub(crate) dw: *const i64,
    pub(crate) kv: u32,
    pub(crate) av: *const CStreamParValue,
    pub(crate) av_valid: u32,
    pub(crate) out: &'a1 mut OuterOutputs,
}

pub(super) struct BuildKvecsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(super) p: &'a0 StreamOuterPlan,
    pub(super) groups: &'a1 [StreamOuterGroup],
    pub(super) gidx: Option<&'a2 [u16]>,
    pub(super) n: usize,
    pub(super) codes: *const c_void,
    pub(super) kvecs: &'a3 mut [CSiftVec; SIFT_AGG_MAX_KEYS],
    pub(super) kptrs: &'a4 mut [*mut c_void; SIFT_AGG_MAX_KEYS],
    pub(super) storage: &'a5 mut [core::mem::MaybeUninit<CSiftStrView>],
    pub(super) kvalid: &'a6 mut [[u64; VEC_WORDS]; SIFT_AGG_MAX_KEYS],
    pub(super) err: *mut SiftErrBuf,
}

pub(super) struct MergeIntoArgs<'a0, 'a1, 'a2> {
    pub(super) p: &'a0 StreamOuterPlan,
    pub(super) fold: *mut c_void,
    pub(super) groups: &'a1 [StreamOuterGroup],
    pub(super) gidx: Option<&'a2 [u16]>,
    pub(super) n: usize,
    pub(super) codes: *const c_void,
    pub(super) acc: *const c_void,
    pub(super) dist_agg: c_int,
    pub(super) dv: *mut c_void,
    pub(super) cells: u64,
    pub(super) err: *mut SiftErrBuf,
}

pub(crate) struct TwoOuterEmitTableArgs<'a3> {
    pub(crate) cells: u32,
    pub(crate) values: &'a3 [StreamOuterDistinct],
    pub(crate) err: *mut SiftErrBuf,
}

pub(crate) struct TwoParEvalFiltersArgs<'a0, 'a1, 'a2> {
    pub(crate) plan_raw: *const StreamPlan,
    pub(crate) bs_raw: *const CSiftBatchSel,
    pub(crate) args: *const *mut CSiftVec,
    pub(crate) keep_out: *mut u64,
    pub(crate) nraw_out: &'a0 mut u16,
    pub(crate) rows_out: *mut u16,
    pub(crate) fstart_out: *mut u16,
    pub(crate) fid_out: *mut i64,
    pub(crate) fvalid_out: *mut bool,
    pub(crate) coded: u32,
    pub(crate) keys: *const *mut CSiftVec,
    pub(crate) n_out: &'a1 mut u16,
    pub(crate) nf_out: &'a2 mut u16,
}

pub(crate) struct PgTwoParEvalFiltersArgs<'a0, 'a1, 'a2> {
    pub(crate) plan: *const c_void,
    pub(crate) bs: *const c_void,
    pub(crate) args: *const *mut CSiftVec,
    pub(crate) keep_out: *mut u64,
    pub(crate) nraw_out: &'a0 mut u16,
    pub(crate) rows_out: *mut u16,
    pub(crate) fstart_out: *mut u16,
    pub(crate) fid_out: *mut i64,
    pub(crate) fvalid_out: *mut bool,
    pub(crate) coded: u32,
    pub(crate) keys: *const *mut CSiftVec,
    pub(crate) n_out: &'a1 mut u16,
    pub(crate) nf_out: &'a2 mut u16,
    pub(crate) _err: *mut SiftErrBuf,
}

pub(crate) struct PgTwoParEmitResultArgs {
    pub(crate) emit_cb:
        unsafe extern "C" fn(*mut c_void, i32, u16, *const *mut CSiftVec, u32, *const usize, u32),
    pub(crate) emit_words_cb: unsafe fn(*mut c_void, i32, *const i64, u32, *const usize, u32),
    pub(crate) arg: *mut c_void,
    pub(crate) naggs: i32,
    pub(crate) averages: u32,
    pub(crate) is_words: bool,
    pub(crate) arm: i32,
    pub(crate) row: u16,
    pub(crate) keys_vecs: *const *mut CSiftVec,
    pub(crate) words: *const i64,
    pub(crate) key_valid: u32,
    pub(crate) agg_vals: *const CStreamParValue,
    pub(crate) agg_valid: u32,
    pub(crate) _err: *mut SiftErrBuf,
}

pub(crate) struct PgTwoParCallSerialArgs {
    pub(crate) serial_cb: unsafe fn(
        *mut c_void,
        *const c_void,
        *const *mut CSiftVec,
        *const *mut CSiftVec,
        *const [u64; VEC_WORDS],
    ),
    pub(crate) finish_fact_cb: unsafe fn(*mut c_void),
    pub(crate) arg: *mut c_void,
    pub(crate) nraw: u16,
    pub(crate) rows: *const u16,
    pub(crate) first: u16,
    pub(crate) end: u16,
    pub(crate) keys: *const *mut CSiftVec,
    pub(crate) args: *const *mut CSiftVec,
    pub(crate) keep: *const u64,
    pub(crate) do_finish: bool,
    pub(crate) rejected: *const bool,
    pub(crate) _err: *mut SiftErrBuf,
}
