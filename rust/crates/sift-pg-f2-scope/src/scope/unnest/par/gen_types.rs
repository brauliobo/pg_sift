//! Plan/worker types and leader row fold for generalized parallel unnest (`unnest_par_gen`).

use core::ffi::c_void;
use core::ptr;

use sift_abi::agg::{SIFT_STR_NULL, SIFT_VEC_LEN, SIFT_VEC_WORDS};

use crate::f2::scope::unnest::run::abi::sift_agg_group_fold_rec;
use crate::shared::CSiftAggAccIn;
use crate::shared::CSiftAggStrIn;
use crate::shared::CSiftParGroupRow;
use crate::shared::CSiftParWordShape;
use crate::shared::CSiftStarDim;
use crate::shared::CSiftStrRef;
use crate::shared::CSiftStrView;
use crate::shared::CSiftVec;

pub const GROUP_SIGN_BIT: u64 = 1u64 << 63;
pub const GROUP_NULL_WORD: u64 = u64::MAX;
pub const SIFT_UNNEST_NONE: u32 = u32::MAX;
pub const UNNEST_BATCH_ROWS: u32 = sift_pg_agg_plan::plan::abi::unnest::SIFT_UN_BATCH as u32;
pub const UNNEST_PAIR_CAPACITY: usize = sift_pg_agg_exec::abi::par::SIFT_UN_PAIRS_MAX as usize;
pub use crate::f2::scope::common::{SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS};
pub use sift_pg_agg_exec::consts::SIFT_PAR_GROUP_MAX_KEYS;
pub const GROUP_SUM_SLOTS: usize = sift_pg_agg_exec::consts::SIFT_PAR_GROUP_MAX_SUM as usize;
pub use crate::abi::consts::{SIFT_ERR_ARENA_FULL, SIFT_ERR_SERIAL};
pub use crate::f2::scope::common::SIFT_AGG_MAX_KEYS;
pub use sift_pg_agg_exec::consts::SIFT_PAR_WORD_AGGS;

pub const UPS_ATTR: u8 = 1;
pub const UPS_ELEM: u8 = 2;
pub const UPS_DERIVE: u8 = 3;
pub const UPS_DIM: u8 = 4;
pub const UPS_DIM_KEXPR: u8 = 5;

#[derive(Copy, Clone, Debug, Default)]
pub struct CUnParSrc {
    pub kind: u8,
    pub slot: i32,
    pub pay: i32,
    pub typid: u32,
    pub is_str: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CUnParAgg {
    pub kind: u32,
    pub src: CUnParSrc,
    pub n_slot: i8,
    pub v_slot: i8,
    pub is_float: bool,
    pub is_wide: bool,
}

#[derive(Clone, Debug)]
pub struct UnParPlan {
    pub nk: usize,
    pub nsum: usize,
    pub naggs: usize,
    pub strs_mask: u64,
    pub key: [CUnParSrc; SIFT_PAR_GROUP_MAX_KEYS],
    pub agg: [CUnParAgg; SIFT_PAR_WORD_AGGS],
    pub ndims: usize,
    pub dim: [*const CSiftStarDim; SIFT_STAR_MAX_DIMS],
    pub dmode: [u32; SIFT_STAR_MAX_DIMS],
    pub dnkeys: [usize; SIFT_STAR_MAX_DIMS],
    pub dkey: [[CUnParSrc; SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
    pub dict_dim_mask: u32,
    pub parent_dim_mask: u32,
}

#[derive(Debug)]
pub struct UnParWorker {
    pub pidx: Vec<u32>,
    pub eidx: Vec<u32>,
    pub match_buf: Vec<Vec<u32>>,
    pub pmatch: Vec<Vec<u32>>,
    pub active: [u64; SIFT_VEC_WORDS],
    pub key: Vec<Vec<u64>>,
    pub str_buf: Vec<Vec<CSiftStrRef>>,
    pub arg: Vec<Vec<u64>>,
    pub dkey_i: Vec<Vec<i64>>,
    pub dkey_valid: [[u64; SIFT_VEC_WORDS]; SIFT_STAR_MAX_KEYS],
    pub dkey_s: Vec<Vec<CSiftStrView>>,
    pub dkey_v: [CSiftVec; SIFT_STAR_MAX_KEYS],
}

// SAFETY: Each `UnParWorker` is accessed exclusively by its own worker thread during `sift_rs_par_run`.
unsafe impl Send for UnParWorker {}

impl UnParWorker {
    pub fn new(nk: usize, nsum: usize, strs_mask: u64) -> Self {
        let mut key = Vec::with_capacity(SIFT_PAR_GROUP_MAX_KEYS);
        let mut str_buf = Vec::with_capacity(SIFT_PAR_GROUP_MAX_KEYS);
        for j in 0..SIFT_PAR_GROUP_MAX_KEYS {
            if j < nk && ((strs_mask >> j) & 1) != 0 {
                key.push(Vec::new());
                str_buf.push(vec![
                    CSiftStrRef {
                        p: ptr::null(),
                        len: 0
                    };
                    UNNEST_PAIR_CAPACITY
                ]);
            } else if j < nk.max(1) {
                key.push(vec![0u64; UNNEST_PAIR_CAPACITY]);
                str_buf.push(Vec::new());
            } else {
                key.push(Vec::new());
                str_buf.push(Vec::new());
            }
        }
        let mut arg = Vec::with_capacity(GROUP_SUM_SLOTS);
        for m in 0..GROUP_SUM_SLOTS {
            arg.push(if m < nsum {
                vec![0u64; UNNEST_PAIR_CAPACITY]
            } else {
                Vec::new()
            });
        }
        Self {
            pidx: vec![0u32; SIFT_VEC_LEN],
            eidx: vec![0u32; SIFT_VEC_LEN],
            match_buf: vec![vec![0u32; SIFT_VEC_LEN]; SIFT_STAR_MAX_DIMS],
            pmatch: vec![vec![0u32; SIFT_VEC_LEN]; SIFT_STAR_MAX_DIMS],
            active: [0u64; SIFT_VEC_WORDS],
            key,
            str_buf,
            arg,
            dkey_i: vec![vec![0i64; SIFT_VEC_LEN]; SIFT_STAR_MAX_KEYS],
            dkey_valid: [[0u64; SIFT_VEC_WORDS]; SIFT_STAR_MAX_KEYS],
            dkey_s: vec![vec![CSiftStrView::empty(); SIFT_VEC_LEN]; SIFT_STAR_MAX_KEYS],
            dkey_v: [unsafe { core::mem::zeroed() }; SIFT_STAR_MAX_KEYS],
        }
    }
}

#[inline]
pub fn str_view_ref(sv: &CSiftStrView) -> CSiftStrRef {
    let ptr = if sv.len <= 12 {
        ptr::addr_of!(sv.prefix).cast::<u8>()
    } else {
        unsafe { sv.u.ptr.cast::<u8>() }
    };
    CSiftStrRef {
        p: ptr,
        len: sv.len,
    }
}

/// Folds one drained parallel group row on the leader (`sift_f2_unnest_par_gen_fold`).
pub(crate) fn par_gen_fold(
    g: *mut c_void,
    sh: &CSiftParWordShape,
    plan: &UnParPlan,
    row_raw: *const c_void,
) {
    let row = unsafe { &*row_raw.cast::<CSiftParGroupRow>() };
    let mut key = [0i64; SIFT_AGG_MAX_KEYS];
    let mut str_in = [CSiftAggStrIn {
        p: ptr::null(),
        len: 0,
    }; SIFT_AGG_MAX_KEYS];
    let mut acc: [CSiftAggAccIn; SIFT_PAR_WORD_AGGS] = unsafe { core::mem::zeroed() };
    let mut nulls = 0u64;
    for i in 0..(sh.nk as usize) {
        let text = ((sh.gs.strs >> i) & 1) != 0;
        let is_null = if text {
            row.str_vals[i].len == SIFT_STR_NULL
        } else {
            row.key[i] == GROUP_NULL_WORD
        };
        nulls |= u64::from(is_null) << i;
        if text {
            str_in[i] = CSiftAggStrIn {
                p: row.str_vals[i].p.cast(),
                len: row.str_vals[i].len,
            };
        } else {
            key[i] = if is_null {
                0
            } else {
                (row.key[i] ^ GROUP_SIGN_BIT) as i64
            };
        }
    }
    for j in 0..plan.naggs {
        let pa = &plan.agg[j];
        acc[j].n = if pa.n_slot >= 0 {
            row.sum[pa.n_slot as usize] as i64
        } else {
            row.count as i64
        };
        if pa.v_slot >= 0 {
            let vs = pa.v_slot as usize;
            if pa.is_float {
                acc[j].n = row.sum[vs] as i64;
                acc[j].v0 = row.sum[vs + 1];
                acc[j].v1 = row.sum[vs + 2] as i64;
                acc[j].aux = row.sum[vs + 3] as i64;
                acc[j].fsum = true;
            } else if pa.is_wide {
                acc[j].v0 = row.sum[vs];
                acc[j].v1 = row.sum[vs + 1] as i64;
            } else {
                acc[j].v0 = row.sum[vs];
                acc[j].v1 = if (acc[j].v0 as i64) < 0 { -1 } else { 0 };
            }
        }
    }
    // SAFETY: non-throwing `sift_agg_group_fold_rec`.
    unsafe { sift_agg_group_fold_rec(g, key.as_ptr(), str_in.as_ptr(), nulls, acc.as_ptr()) };
}

pub use self::UNNEST_BATCH_ROWS as SIFT_UN_BATCH;
