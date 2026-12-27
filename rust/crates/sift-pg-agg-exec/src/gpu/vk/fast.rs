//! Vulkan fast-kernel program shape analysis and specialization pipeline cache
//! replacing `src/agg/vk/fast.c`.

use core::ffi::c_void;
use core::ptr;

use crate::gpu::vk::abi::{
    FAST_CACHE, FAST_NSC, FAST_PRED_MAX, FastShape, SIFT_VK_ACT_ACT_NOTFALSE, SIFT_VK_ACT_CAST,
    SIFT_VK_ACT_CMP, SIFT_VK_ACT_LOAD_COL, SIFT_VK_ACT_LOAD_CONST, SIFT_VK_ACT_MASK_AND,
    SIFT_VK_ACT_WORDS, SIFT_VK_AK_COUNT_STAR, SIFT_VK_CF_ALL_VALID, SIFT_VK_CMP_GE, SIFT_VK_CMP_GT,
    SIFT_VK_CMP_LE, SIFT_VK_CMP_LT, SIFT_VK_DENSE, SIFT_VK_HASH, SIFT_VK_MAXKEYS, SIFT_VK_NONE8,
    SIFT_VK_T_F64, SIFT_VK_T_I32, SIFT_VK_T_I64, SIFT_VK_UNGROUPED, SiftVk, SiftVkJob, VK_NULL,
    VK_SUCCESS, VkHandle, VkSpecializationInfo, VkSpecializationMapEntry,
};
use crate::gpu::vk::mem::fail;

const NU_MAX: usize = 15;
const FAGG_MAX: u32 = 8;
const NONE_IDX: u32 = 15;
const DENSE_WORD_BYTES: u64 = 10;

const SC_NU: usize = 0;
const SC_UC0: usize = 1;
const SC_UC1: usize = 2;
const SC_UF: usize = 3;
const SC_NPRED: usize = 4;
const SC_PCOL: usize = 5;
const SC_POP: usize = 6;
const SC_NAGG: usize = 7;
const SC_AKIND: usize = 8;
const SC_ACOL: usize = 9;
const SC_NKEYS: usize = 10;
const SC_KCOL: usize = 11;
const SC_WORDS: usize = 12;

struct Analysis {
    reg_col: [i32; 16],
    reg_f64: [bool; 16],
    reg_const: [bool; 16],
    reg_imm: [u64; 16],
    slot_set: [bool; 16],
    act_only: [bool; 16],
    leaves: [u32; 16],
    npred: usize,
    pred_col: [i32; FAST_PRED_MAX],
    pred_f64: [bool; FAST_PRED_MAX],
    pred_op: [u8; FAST_PRED_MAX],
    pred_imm: [u64; FAST_PRED_MAX],
    ucol: [i32; NU_MAX],
    uf64: [bool; NU_MAX],
    nu: usize,
}

impl Analysis {
    fn new() -> Self {
        let mut s = Self {
            reg_col: [-1; 16],
            reg_f64: [false; 16],
            reg_const: [false; 16],
            reg_imm: [0; 16],
            slot_set: [false; 16],
            act_only: [false; 16],
            leaves: [0; 16],
            npred: 0,
            pred_col: [0; FAST_PRED_MAX],
            pred_f64: [false; FAST_PRED_MAX],
            pred_op: [0; FAST_PRED_MAX],
            pred_imm: [0; FAST_PRED_MAX],
            ucol: [0; NU_MAX],
            uf64: [false; NU_MAX],
            nu: 0,
        };
        s.slot_set[0] = true;
        s
    }

    fn use_col(&mut self, col: i32, f64_ty: bool) -> i32 {
        for u in 0..self.nu {
            if self.ucol[u] == col && self.uf64[u] == f64_ty {
                return u as i32;
            }
        }
        if self.nu >= NU_MAX {
            return -1;
        }
        let u = self.nu;
        self.ucol[u] = col;
        self.uf64[u] = f64_ty;
        self.nu += 1;
        u as i32
    }

    fn use_reg(&mut self, r: usize) -> i32 {
        self.use_col(self.reg_col[r], self.reg_f64[r])
    }

    fn reg_loaded(&self, r: usize) -> bool {
        r < 16 && self.reg_col[r] >= 0
    }
}

const fn reverse_cmp(cmp: u32) -> u8 {
    match cmp {
        SIFT_VK_CMP_LT => SIFT_VK_CMP_GT as u8,
        SIFT_VK_CMP_GT => SIFT_VK_CMP_LT as u8,
        SIFT_VK_CMP_LE => SIFT_VK_CMP_GE as u8,
        SIFT_VK_CMP_GE => SIFT_VK_CMP_LE as u8,
        _ => cmp as u8,
    }
}

fn cmp_column_const(an: &mut Analysis, op: &[u32], ty: u32, fl: u32, a: usize, b: usize) -> bool {
    if a >= 16 || b >= 16 {
        return false;
    }
    let (col, imm, swap) = if (fl & 1) != 0 {
        (a, u64::from(op[4]) | (u64::from(op[5]) << 32), false)
    } else if an.reg_loaded(a) && an.reg_const[b] {
        (a, an.reg_imm[b], false)
    } else if an.reg_const[a] && an.reg_loaded(b) {
        (b, an.reg_imm[a], true)
    } else {
        return false;
    };
    if !an.reg_loaded(col) || (ty == SIFT_VK_T_F64) != an.reg_f64[col] {
        return false;
    }
    let idx = an.npred;
    an.pred_col[idx] = an.reg_col[col];
    an.pred_f64[idx] = an.reg_f64[col];
    an.pred_op[idx] = if swap {
        reverse_cmp(op[3])
    } else {
        op[3] as u8
    };
    an.pred_imm[idx] = imm;
    true
}

fn cast_reg(an: &mut Analysis, reg: usize, from: u32, to: u32) -> bool {
    if reg >= 16 || (!an.reg_loaded(reg) && !an.reg_const[reg]) {
        return false;
    }
    if from == SIFT_VK_T_I32 && to == SIFT_VK_T_I64 {
        return true;
    }
    if (from == SIFT_VK_T_I32 || from == SIFT_VK_T_I64) && to == SIFT_VK_T_F64 && an.reg_const[reg]
    {
        let d = (an.reg_imm[reg] as i64) as f64;
        an.reg_imm[reg] = d.to_bits();
        return true;
    }
    false
}

fn analyze_program(job: &SiftVkJob) -> Option<Analysis> {
    let mut an = Analysis::new();
    for i in 0..job.nops as usize {
        // SAFETY: caller guarantees `job.ops` holds `job.nops * SIFT_VK_ACT_WORDS` words.
        let op = unsafe {
            core::slice::from_raw_parts(job.ops.add(i * SIFT_VK_ACT_WORDS), SIFT_VK_ACT_WORDS)
        };
        let code = op[0] & 255;
        let ty = (op[0] >> 8) & 255;
        let tt = (op[0] >> 16) & 255;
        let fl = op[0] >> 24;
        let dst = (op[1] & 255) as usize;
        let a = ((op[1] >> 8) & 255) as usize;
        let b = ((op[1] >> 16) & 255) as usize;

        if dst >= 16 {
            return None;
        }
        match code {
            SIFT_VK_ACT_LOAD_COL => {
                if a >= job.ncols as usize {
                    return None;
                }
                an.reg_col[dst] = a as i32;
                an.reg_f64[dst] = ty == SIFT_VK_T_F64;
                an.reg_const[dst] = false;
            }
            SIFT_VK_ACT_LOAD_CONST => {
                an.reg_col[dst] = -1;
                an.reg_const[dst] = true;
                an.reg_imm[dst] = u64::from(op[4]) | (u64::from(op[5]) << 32);
            }
            SIFT_VK_ACT_CAST => {
                if dst != a || !cast_reg(&mut an, dst, ty, tt) {
                    return None;
                }
            }
            SIFT_VK_ACT_CMP => {
                if op[3] > SIFT_VK_CMP_GE
                    || an.npred >= FAST_PRED_MAX
                    || !cmp_column_const(&mut an, op, ty, fl, a, b)
                {
                    return None;
                }
                an.slot_set[dst] = true;
                an.act_only[dst] = false;
                an.leaves[dst] = 1u32 << an.npred;
                an.npred += 1;
            }
            SIFT_VK_ACT_MASK_AND => {
                if a >= 16
                    || b >= 16
                    || !an.slot_set[a]
                    || !an.slot_set[b]
                    || an.act_only[a]
                    || an.act_only[b]
                {
                    return None;
                }
                an.leaves[dst] = an.leaves[a] | an.leaves[b];
                an.slot_set[dst] = true;
                an.act_only[dst] = false;
            }
            SIFT_VK_ACT_ACT_NOTFALSE => {
                if a >= 16 || b >= 16 || !an.slot_set[a] || !an.slot_set[b] || an.act_only[b] {
                    return None;
                }
                an.slot_set[dst] = true;
                an.act_only[dst] = true;
                an.leaves[dst] = 0;
            }
            _ => return None,
        }
    }
    Some(an)
}

fn col_has_no_nulls(job: &SiftVkJob, slot: usize) -> bool {
    if job.gran.is_null() {
        return false;
    }
    for gr in unsafe { sift_pg_base::guard::opt_slice(job.gran, job.ngran as usize) } {
        let c = gr.col[slot];
        if c.is_null() {
            return false;
        }
        // SAFETY: non-null chunk pointer.
        if (unsafe { (*c).flags } & SIFT_VK_CF_ALL_VALID) == 0 {
            return false;
        }
    }
    true
}

#[inline]
fn pack(w: &mut u32, i: u32, v: u32) {
    *w |= (v & 15) << (4 * i);
}

fn dense_words(job: &SiftVkJob, shared_bytes: u32) -> u32 {
    if job.nkeys < 1 || job.nkeys > 2 {
        return 0;
    }
    let mut g = 1u64;
    for j in 0..job.nkeys as usize {
        g = g.saturating_mul(u64::from(job.dense_span[j]));
    }
    let words = g.saturating_mul(1 + 3 * u64::from(job.naggs));
    let mut w = 1024u32;
    while g > 0 && w <= 4096 && u64::from(w) * DENSE_WORD_BYTES <= u64::from(shared_bytes) {
        if words <= u64::from(w) {
            return w;
        }
        w *= 2;
    }
    0
}

/// Computes fast-kernel specialization shape for `job` (`fast_shape`).
///
/// # Safety
/// `job` and `fs` must be valid non-null pointers.
pub unsafe extern "C" fn fast_shape(
    job: *const SiftVkJob,
    shared_bytes: u32,
    fs: *mut FastShape,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (j, out) = (&*job, &mut *fs);
        *out = FastShape::default();
        if (j.mode != SIFT_VK_UNGROUPED && j.mode != SIFT_VK_DENSE && j.mode != SIFT_VK_HASH)
            || j.naggs > FAGG_MAX
            || j.nkeys as usize > SIFT_VK_MAXKEYS
        {
            return false;
        }
        let Some(mut an) = analyze_program(j) else {
            return false;
        };
        let mut where_leaves = 0u32;
        if j.where_slot != u32::from(SIFT_VK_NONE8) {
            let ws = j.where_slot as usize;
            if ws >= 16 || !an.slot_set[ws] || an.act_only[ws] {
                return false;
            }
            where_leaves = an.leaves[ws];
        }
        for p in 0..an.npred {
            if ((where_leaves >> p) & 1) != 0 {
                let u = an.use_col(an.pred_col[p], an.pred_f64[p]);
                if u < 0 {
                    return false;
                }
                let idx = out.sc[SC_NPRED];
                pack(&mut out.sc[SC_PCOL], idx, u as u32);
                pack(&mut out.sc[SC_POP], idx, u32::from(an.pred_op[p]));
                out.imm[idx as usize] = an.pred_imm[p];
                out.sc[SC_NPRED] = idx + 1;
            }
        }
        for a in 0..j.naggs as usize {
            let ag = &j.agg[a];
            let mut u = NONE_IDX;
            if ag.freg != SIFT_VK_NONE8 {
                return false;
            }
            if ag.kind != SIFT_VK_AK_COUNT_STAR {
                let vr = usize::from(ag.vreg);
                if !an.reg_loaded(vr) {
                    return false;
                }
                let uu = an.use_reg(vr);
                if uu < 0 {
                    return false;
                }
                u = uu as u32;
            }
            pack(&mut out.sc[SC_AKIND], a as u32, u32::from(ag.kind));
            pack(&mut out.sc[SC_ACOL], a as u32, u);
            if ag.kind == SIFT_VK_AK_COUNT_STAR
                || col_has_no_nulls(j, an.reg_col[usize::from(ag.vreg)] as usize)
            {
                out.cnt_rows |= 1u32 << a;
            }
        }
        for k in 0..j.nkeys as usize {
            let kr = usize::from(j.key_reg[k]);
            let u = if an.reg_loaded(kr) {
                an.use_reg(kr)
            } else {
                -1
            };
            if u < 0 {
                return false;
            }
            pack(&mut out.sc[SC_KCOL], k as u32, u as u32);
        }
        for u in 0..an.nu {
            let idx = if u < 8 { SC_UC0 } else { SC_UC1 };
            pack(&mut out.sc[idx], (u % 8) as u32, an.ucol[u] as u32);
            if an.uf64[u] {
                out.sc[SC_UF] |= 1u32 << u;
            }
        }
        out.sc[SC_NU] = an.nu as u32;
        out.sc[SC_NAGG] = j.naggs;
        out.sc[SC_NKEYS] = j.nkeys;
        out.sc[SC_WORDS] = if j.mode == SIFT_VK_DENSE {
            dense_words(j, shared_bytes)
        } else {
            0
        };
        j.mode != SIFT_VK_DENSE || out.sc[SC_WORDS] != 0
    }
}

/// Checks whether a job qualifies for specialized fast compute kernels (`sift_vk_job_is_fast`).
///
/// # Safety
/// `job` must be a valid non-null pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_job_is_fast(job: *const SiftVkJob, shared_bytes: u32) -> bool {
    let mut fs = FastShape::default();
    // SAFETY: forwards validated `job` and stack `fs`.
    unsafe { fast_shape(job, shared_bytes, &mut fs) }
}

fn make_fast_pipeline(vk: &mut SiftVk, pl: usize, sc: &[u32; FAST_NSC]) -> VkHandle {
    let mut map = [VkSpecializationMapEntry::default(); FAST_NSC];
    for (i, m) in map.iter_mut().enumerate() {
        *m = VkSpecializationMapEntry {
            constant_id: i as u32,
            offset: (i * 4) as u32,
            size: 4,
        };
    }
    let si = VkSpecializationInfo {
        map_entry_count: FAST_NSC as u32,
        p_map_entries: map.as_ptr(),
        data_size: FAST_NSC * 4,
        p_data: sc.as_ptr().cast::<c_void>(),
    };
    let cpi = crate::gpu::vk::pipe::compute_pipeline_ci(vk.shader_mod[pl], vk.pl, &si);
    let mut p = VK_NULL;
    let Some(create_pipes) = vk.fns.create_compute_pipes else {
        return VK_NULL;
    };
    // SAFETY: valid device, pipeline cache, and `VkComputePipelineCreateInfo`.
    let r = unsafe { create_pipes(vk.dev, vk.pipeline_cache, 1, &cpi, ptr::null(), &mut p) };
    if r != VK_SUCCESS {
        fail(vk, "vkCreateComputePipelines", r);
        return VK_NULL;
    }
    p
}

pub fn fast_pipeline(vk: &mut SiftVk, pl: usize, fs: &FastShape) -> VkHandle {
    let mut victim_idx: Option<usize> = None;
    for i in 0..FAST_CACHE {
        if !vk.fast[i].pipe.is_null() && vk.fast[i].pl == pl && vk.fast[i].sc == fs.sc {
            vk.clock += 1;
            vk.fast[i].used = vk.clock;
            return vk.fast[i].pipe;
        }
        let take = match victim_idx {
            None => true,
            Some(vi) => {
                vk.fast[i].pipe.is_null()
                    || (!vk.fast[vi].pipe.is_null() && vk.fast[i].used < vk.fast[vi].used)
            }
        };
        if take {
            victim_idx = Some(i);
        }
    }
    let vi = victim_idx.unwrap_or(0);
    if !vk.fast[vi].pipe.is_null()
        && let Some(destroy) = vk.fns.destroy_pipe
    {
        // SAFETY: destroys LRU fast pipeline handle.
        unsafe { destroy(vk.dev, vk.fast[vi].pipe, ptr::null()) };
    }
    let pipe = make_fast_pipeline(vk, pl, &fs.sc);
    vk.clock += 1;
    vk.fast[vi].pipe = pipe;
    vk.fast[vi].pl = pl;
    vk.fast[vi].sc = fs.sc;
    vk.fast[vi].used = vk.clock;
    pipe
}

pub fn free_fast(vk: &mut SiftVk) {
    if let Some(destroy) = vk.fns.destroy_pipe {
        for i in 0..FAST_CACHE {
            if !vk.fast[i].pipe.is_null() {
                // SAFETY: valid device and pipeline handle.
                unsafe { destroy(vk.dev, vk.fast[i].pipe, ptr::null()) };
            }
        }
    }
    vk.fast = [crate::gpu::vk::abi::FastPipe::default(); FAST_CACHE];
}
