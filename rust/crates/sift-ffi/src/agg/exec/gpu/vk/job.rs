//! Vulkan job planning, batch staging, submission, double-buffered execution, and top-N
//! replacing `src/agg/vk/{job,run}.c`.

use core::ptr;

#[allow(unused_imports)]
use crate::agg::exec::gpu::vk::abi::{
    AGG_WGS_MAX, BATCH_GRAN_MAX, Buf, CTL_CAP, DEC_WGS, DJ_MAX, FastShape, HOUT_CHUNK,
    HT_RETAIN_MAX, K_DEVICE, K_READBACK, NSLOT, OUT_RETAIN_MAX, PL_COMPACT, PL_DECODE, PL_DENSE,
    PL_FAST_DENSE, PL_FAST_HASH, PL_FAST_UNGROUPED, PL_HASH, PL_HT_TOPK, PL_LZ4, PL_TOPN,
    PL_UNGROUPED, SIFT_VK_AK_MAX, SIFT_VK_AK_MAX_F, SIFT_VK_AK_MIN, SIFT_VK_AK_MIN_F,
    SIFT_VK_CANCELLED, SIFT_VK_CF_ALL_NULL, SIFT_VK_CF_ALL_VALID, SIFT_VK_CF_LZ4,
    SIFT_VK_DC_ALL_NULL, SIFT_VK_DC_ALL_VALID, SIFT_VK_DEC_SCR_BYTES, SIFT_VK_DECODE,
    SIFT_VK_DENSE, SIFT_VK_DJ_WORDS, SIFT_VK_FAIL, SIFT_VK_FIN_COUNT, SIFT_VK_FIN_DENSE_COUNT,
    SIFT_VK_FIN_GROUPS, SIFT_VK_FIN_TOPK, SIFT_VK_FL_NULLS, SIFT_VK_FL_SORT_FLOAT,
    SIFT_VK_FL_THETA, SIFT_VK_HASH, SIFT_VK_J_AGGFREG, SIFT_VK_J_AGGKIND, SIFT_VK_J_AGGVREG,
    SIFT_VK_J_CAND_CAP, SIFT_VK_J_CNT_ROWS, SIFT_VK_J_DEAD, SIFT_VK_J_DENSE_G,
    SIFT_VK_J_DENSE_KMIN, SIFT_VK_J_DENSE_SPAN, SIFT_VK_J_DT, SIFT_VK_J_FAST_IMM, SIFT_VK_J_FLAGS,
    SIFT_VK_J_GT, SIFT_VK_J_HDR_WORDS, SIFT_VK_J_HT_MASK, SIFT_VK_J_HT_MAXLOAD,
    SIFT_VK_J_HT_STRIDE, SIFT_VK_J_KEYREG, SIFT_VK_J_NAGGS, SIFT_VK_J_NCOLS, SIFT_VK_J_NGRAN,
    SIFT_VK_J_NKEYS, SIFT_VK_J_NOPS, SIFT_VK_J_OPS, SIFT_VK_J_POOL, SIFT_VK_J_SORTREG,
    SIFT_VK_J_THETA, SIFT_VK_J_TOPN_DESC, SIFT_VK_J_TOPN_NULLS, SIFT_VK_J_WHERE, SIFT_VK_LOST,
    SIFT_VK_MAX_DENSE_WORDS, SIFT_VK_MAXAGGS, SIFT_VK_MAXCOLS, SIFT_VK_MAXKEYS, SIFT_VK_NEED_BYTES,
    SIFT_VK_NONE8, SIFT_VK_NONFINITE, SIFT_VK_OK, SIFT_VK_OP_WORDS, SIFT_VK_OVERFLOW,
    SIFT_VK_PARTIAL, SIFT_VK_PROG_ERROR, SIFT_VK_RES_ACC_OFF, SIFT_VK_RES_DEC_OFF, SIFT_VK_RES_ERR,
    SIFT_VK_RES_HTUSED, SIFT_VK_RES_NCAND, SIFT_VK_RES_NCOMP, SIFT_VK_RES_OVF, SIFT_VK_RETRY_WORDS,
    SIFT_VK_SLAB_BYTES, SIFT_VK_TIMEOUT, SIFT_VK_TOPN, SIFT_VK_UNGROUPED, SiftVk, SiftVkChunk,
    SiftVkGranule, SiftVkJob, SiftVkResult, TAB_BYTES_MAX, UNW_CAP, UP_CAP,
    VK_ACCESS_SHADER_READ_BIT, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_TRANSFER_READ_BIT,
    VK_ACCESS_TRANSFER_WRITE_BIT, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
    VK_BUFFER_USAGE_TRANSFER_DST_BIT, VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
    VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT, VK_NULL, VK_PIPELINE_BIND_POINT_COMPUTE,
    VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
    VK_PIPELINE_STAGE_TRANSFER_BIT, VK_QUERY_RESULT_64_BIT, VK_SHADER_STAGE_COMPUTE_BIT,
    VK_STYPE_COMMAND_BUFFER_BEGIN_INFO, VK_STYPE_MEMORY_BARRIER, VK_STYPE_SUBMIT_INFO, VK_SUCCESS,
    VK_TIMEOUT, VK_TRUE, VkBufferCopy, VkCommandBufferBeginInfo, VkHandle, VkMemoryBarrier,
    VkSubmitInfo, WAIT_SLICE_NS, WAIT_TOTAL_MS,
};
#[allow(unused_imports)]
use crate::agg::exec::gpu::vk::cache::{
    cache_find_idx, cache_insert, cache_remove_key, cache_touch, job_release, job_resident,
    reap_tabs, revive, sift_vk_fit_cache, tab_find, tab_store, tab_touch, tab_verify,
};
use crate::agg::exec::gpu::vk::fast::{fast_pipeline, fast_shape};
#[allow(unused_imports)]
use crate::agg::exec::gpu::vk::mem::{
    account_job_host, buf_free, buf_new, fail, host_alloc_fits, job_host_budget, now_ms,
    sift_vk_sums_finite, sigs_block, sigs_restore, write_cstr,
};
#[allow(unused_imports)]
use crate::agg::exec::gpu::vk::pipe::{bind_buffers, ensure_res, ensure_work};

const TAB_GRAN_MAX: u32 = 16384;

pub(crate) type CancelFn = Option<unsafe extern "C" fn() -> bool>;

pub(crate) struct Plan {
    pub(crate) retry_words: u32,
    pub(crate) acc_words: u32,
    pub(crate) groups: u32,
    pub(crate) stride: u32,
    pub(crate) ht_mask: u32,
    pub(crate) ht_maxload: u32,
    pub(crate) ht_bytes: u64,
    pub(crate) out_bytes: u64,
    pub(crate) cand_cap: u32,
    pub(crate) flags: u32,
    pub(crate) have_theta: bool,
    pub(crate) theta: i64,
    pub(crate) fast: bool,
    pub(crate) shape: FastShape,
    pub(crate) kern: VkHandle,
    pub(crate) compile_ms: f64,
    pub(crate) tab: Option<usize>,
    pub(crate) tab_host: Vec<u32>,
    pub(crate) tab_host_bytes: u64,
    pub(crate) gen0: u64,
}

impl Default for Plan {
    fn default() -> Self {
        Self {
            retry_words: 0,
            acc_words: 0,
            groups: 0,
            stride: 0,
            ht_mask: 0,
            ht_maxload: 0,
            ht_bytes: 0,
            out_bytes: 0,
            cand_cap: 0,
            flags: 0,
            have_theta: false,
            theta: 0,
            fast: false,
            shape: FastShape::default(),
            kern: VK_NULL,
            compile_ms: 0.0,
            tab: None,
            tab_host: Vec::new(),
            tab_host_bytes: 0,
            gen0: 0,
        }
    }
}

#[derive(Copy, Clone, Default)]
pub(crate) struct Batch {
    pub(crate) slot_idx: usize,
    pub(crate) g0: u32,
    pub(crate) ng: u32,
    pub(crate) njobs: u32,
    pub(crate) id: u64,
    pub(crate) chunks_resident: u32,
    pub(crate) chunks_uploaded: u32,
    pub(crate) bytes_uploaded: u64,
    pub(crate) bytes_lz4: u64,
    pub(crate) stage_ms: f64,
    pub(crate) tab_buf: VkHandle,
    pub(crate) tab_src: u64,
    pub(crate) tab_dst: u64,
    pub(crate) tab_bytes: u64,
}

#[derive(Copy, Clone, Eq, PartialEq)]
pub(crate) enum BuildStatus {
    Ok,
    NoRoom,
    NeedBytes,
    Fail,
}

fn pow2_ge(x: u64) -> u32 {
    let mut p = 4096u32;
    while u64::from(p) < x && p < (1u32 << 30) {
        p <<= 1;
    }
    p
}

fn plan_finish(job: &SiftVkJob, p: &mut Plan) -> bool {
    if job.finish == SIFT_VK_FIN_GROUPS {
        return true;
    }
    p.out_bytes = 0;
    if job.finish == SIFT_VK_FIN_TOPK {
        let rec_b = u64::from(p.stride - 1) * 8;
        p.cand_cap = (SIFT_VK_SLAB_BYTES / rec_b).min(u64::from(p.ht_maxload)) as u32;
        p.out_bytes = u64::from(p.cand_cap) * rec_b;
        return job.topk.k > 0 && (1..=2).contains(&job.topk.ncomp);
    }
    if job.finish == SIFT_VK_FIN_DENSE_COUNT {
        if !(2..=3).contains(&job.nkeys) {
            return false;
        }
        let mut g = 1u64;
        for j in 0..(job.nkeys - 1) as usize {
            g = g.saturating_mul(u64::from(job.dense_span[j]));
        }
        p.groups = g as u32;
        p.out_bytes = g * 8;
        return g > 0 && g <= u64::from(SIFT_VK_MAX_DENSE_WORDS);
    }
    job.nkeys >= 1
}

fn hash_bytes(job: &SiftVkJob, p: &Plan) -> u64 {
    let out = if job.finish == SIFT_VK_FIN_TOPK {
        u64::from(p.ht_maxload) * u64::from(p.stride - 1) * 8
    } else {
        p.out_bytes
    };
    p.ht_bytes + out + u64::from(p.retry_words) * 8
}

fn size_hash(job: &SiftVkJob, room: u64, p: &mut Plan) -> bool {
    let est = if job.est_groups != 0 {
        job.est_groups
    } else {
        4096
    };
    p.stride = job.nkeys + 3 + 3 * job.naggs;
    let mut slots = u64::from(pow2_ge(est * 2));
    while slots >= 4096 {
        p.ht_mask = (slots as u32) - 1;
        p.ht_maxload = ((slots / 4) * 3) as u32;
        p.ht_bytes = slots * u64::from(p.stride) * 8;
        p.out_bytes = u64::from(p.ht_maxload) * u64::from(p.stride - 1) * 8;
        if !plan_finish(job, p) {
            return false;
        }
        if hash_bytes(job, p) <= room {
            return true;
        }
        slots >>= 1;
    }
    false
}

/// Estimates VRAM table bytes for a hash job (`sift_vk_job_tables`).
///
/// # Safety
/// `job` must be a valid non-null pointer.
pub(crate) unsafe fn sift_vk_job_tables(job: *const SiftVkJob) -> u64 {
    // SAFETY: caller guarantees valid `job`.
    let j = unsafe { &*job };
    let mut p = Plan::default();
    if j.mode == SIFT_VK_HASH && size_hash(j, u64::MAX, &mut p) {
        hash_bytes(j, &p)
    } else {
        0
    }
}

fn pick_kernel(vk: &mut SiftVk, job: &SiftVkJob, p: &mut Plan) -> bool {
    const KERNEL_OF: [usize; 4] = [PL_UNGROUPED, PL_DENSE, PL_HASH, PL_TOPN];
    const FAST_OF: [usize; 3] = [PL_FAST_UNGROUPED, PL_FAST_DENSE, PL_FAST_HASH];
    p.kern = vk.pipe[KERNEL_OF[job.mode as usize]];
    // SAFETY: `job` and `p.shape` are valid references.
    if vk.no_fast || !unsafe { fast_shape(job, vk.caps.shared_bytes, &mut p.shape) } {
        return true;
    }
    let t0 = now_ms();
    p.kern = fast_pipeline(vk, FAST_OF[job.mode as usize], &p.shape);
    p.compile_ms = now_ms() - t0;
    p.fast = !p.kern.is_null();
    p.fast
}

pub(crate) fn plan_job(vk: &mut SiftVk, job: &SiftVkJob, p: &mut Plan) -> bool {
    *p = Plan::default();
    let n = job.naggs;
    if job.ncols as usize > SIFT_VK_MAXCOLS
        || n as usize > SIFT_VK_MAXAGGS
        || job.nkeys as usize > SIFT_VK_MAXKEYS
        || job.nops > 64
        || job.ngran == 0
    {
        write_cstr(&mut vk.err, "the job is out of the limits of the kernels");
        return false;
    }
    if job.mode == SIFT_VK_UNGROUPED {
        p.acc_words = 1 + 3 * n;
    } else if job.mode == SIFT_VK_DENSE {
        if !(1..=2).contains(&job.nkeys) {
            write_cstr(&mut vk.err, "a dense job has one or two keys");
            return false;
        }
        let mut g = 1u64;
        for j in 0..job.nkeys as usize {
            g = g.saturating_mul(u64::from(job.dense_span[j]));
        }
        p.groups = g as u32;
        p.stride = 1 + 3 * n;
        let max_g = u64::from(SIFT_VK_MAX_DENSE_WORDS / p.stride);
        if g == 0 || g > max_g {
            write_cstr(&mut vk.err, "the dense groups do not fit the result");
            return false;
        }
        p.acc_words = p.groups * p.stride;
    } else if job.mode == SIFT_VK_HASH {
        if job.nkeys < 1 {
            write_cstr(&mut vk.err, "a hash job has a key");
            return false;
        }
        let mut room = vk.caps.vram_budget_free / 4;
        if vk.envelope != 0 && room > vk.caps.table_bytes {
            room = vk.caps.table_bytes;
        }
        let max_sbr = u64::from(vk.props.max_storage_buffer_range());
        if room > max_sbr {
            room = max_sbr;
        }
        if job.partial {
            p.retry_words = job.ngran * SIFT_VK_RETRY_WORDS;
        }
        if !size_hash(job, room, p) {
            write_cstr(
                &mut vk.err,
                "the hash job does not fit the device memory or the finish limits",
            );
            return false;
        }
    } else if job.mode == SIFT_VK_TOPN {
        p.cand_cap = if job.max_cand != 0 {
            job.max_cand
        } else {
            1 << 20
        };
        p.out_bytes = u64::from(p.cand_cap) * 16;
        if p.out_bytes > job_host_budget(vk, Some(job)) {
            write_cstr(
                &mut vk.err,
                "the top-N candidates exceed the host memory budget",
            );
            return false;
        }
        p.flags = (if job.sort_float {
            SIFT_VK_FL_SORT_FLOAT
        } else {
            0
        }) | (if job.topn_nulls { SIFT_VK_FL_NULLS } else { 0 });
    }
    let tables = if job.mode == SIFT_VK_HASH {
        hash_bytes(job, p)
    } else {
        p.out_bytes
    };
    let req_tables = job.tables.max(tables);
    // SAFETY: `vk` is a valid mutable pointer.
    if !unsafe { sift_vk_fit_cache(vk, req_tables) } {
        write_cstr(&mut vk.err, "no room for the cache the job leaves it");
        return false;
    }
    p.gen0 = vk.evict_gen;
    p.tab = tab_find(vk, job);
    if job.tab.rel != 0 && job.ngran != 0 && job.ncols != 0 && p.tab.is_none() {
        let tbytes = u64::from(job.ngran) * u64::from(job.ncols) * 32;
        if tbytes <= UP_CAP.min(TAB_BYTES_MAX) && host_alloc_fits(vk, Some(job), tbytes, 0) {
            p.tab_host = vec![0u32; (job.ngran as usize) * (job.ncols as usize) * 8];
            p.tab_host_bytes = tbytes;
            account_job_host(vk, tbytes as i64);
        }
    }
    pick_kernel(vk, job, p)
}

pub(crate) fn plan_free(vk: &mut SiftVk, p: &mut Plan) {
    if !p.tab_host.is_empty() {
        account_job_host(vk, -(p.tab_host_bytes as i64));
        p.tab_host.clear();
        p.tab_host_bytes = 0;
    }
}

#[inline]
const fn round2(x: u32) -> u32 {
    (x + 1) & !1
}

fn dcol_words(c: &SiftVkChunk) -> (u32, u32) {
    let dw = if c.w != 0 {
        round2((c.nrows * c.w).div_ceil(4))
    } else {
        0
    };
    let vw = if (c.flags & (SIFT_VK_CF_ALL_VALID | SIFT_VK_CF_ALL_NULL)) != 0 {
        0
    } else {
        round2(c.nrows.div_ceil(32))
    };
    (dw + vw, vw)
}

fn set_desc(c: &SiftVkChunk, woff: u32, vw: u32) -> [u32; 8] {
    let dw = if c.w != 0 {
        round2((c.nrows * c.w).div_ceil(4))
    } else {
        0
    };
    let voff = if (c.flags & SIFT_VK_CF_ALL_NULL) != 0 {
        SIFT_VK_DC_ALL_NULL
    } else if vw == 0 {
        SIFT_VK_DC_ALL_VALID
    } else {
        woff + dw
    };
    let base_u = c.base as u64;
    [
        woff,
        voff,
        base_u as u32,
        (base_u >> 32) as u32,
        c.w,
        c.nrows,
        0,
        0,
    ]
}

unsafe fn stage_chunk(
    vk: &mut SiftVk,
    slot_idx: usize,
    c: &SiftVkChunk,
    desc: &mut [u32; 8],
    b: &mut Batch,
) -> bool {
    let (words, vw) = dcol_words(c);
    let len8 = (u64::from(c.len) + 7) & !7u64;
    let raw8 = (u64::from(c.rawlen) + 7) & !7u64;
    let lz4 = (c.flags & SIFT_VK_CF_LZ4) != 0;
    if b.njobs >= DJ_MAX
        || vk.slot[slot_idx].up + len8 > UP_CAP
        || (lz4 && vk.slot[slot_idx].unw + raw8 > UNW_CAP)
    {
        return false;
    }
    let mut woff = 0u32;
    let Some(eidx) = cache_insert(vk, &c.key, if words != 0 { words } else { 2 }, &mut woff) else {
        return false;
    };
    vk.slot[slot_idx].pend.push(c.key);
    let d = set_desc(c, woff, vw);
    vk.ent[eidx].desc = d;
    *desc = d;
    let up = vk.slot[slot_idx].up;
    let unw = vk.slot[slot_idx].unw;
    // SAFETY: `dj.map` holds `DJ_MAX * 16` u32s; `stage.map` holds `UP_CAP` bytes.
    unsafe {
        let dj = vk.slot[slot_idx]
            .dj
            .map
            .cast::<u32>()
            .add(b.njobs as usize * SIFT_VK_DJ_WORDS as usize);
        ptr::write_bytes(dj, 0, SIFT_VK_DJ_WORDS as usize);
        ptr::copy_nonoverlapping(
            c.bytes.cast::<u8>(),
            vk.slot[slot_idx].stage.map.cast::<u8>().add(up as usize),
            c.len as usize,
        );
        let base_u = c.base as u64;
        let dw = if c.w != 0 {
            round2((c.nrows * c.w).div_ceil(4))
        } else {
            0
        };
        let vals = [
            up as u32,
            c.len,
            if lz4 { (UP_CAP + unw) as u32 } else { 0 },
            c.rawlen,
            c.enc,
            c.flags,
            c.nrows,
            c.nnonnull,
            c.vlen,
            woff,
            if d[1] == SIFT_VK_DC_ALL_VALID || d[1] == SIFT_VK_DC_ALL_NULL {
                d[1]
            } else {
                woff + dw
            },
            c.w,
            base_u as u32,
            (base_u >> 32) as u32,
        ];
        ptr::copy_nonoverlapping(vals.as_ptr(), dj, vals.len());
    }
    vk.slot[slot_idx].up += len8;
    b.bytes_uploaded += u64::from(c.len);
    if lz4 {
        vk.slot[slot_idx].unw += raw8;
        b.bytes_lz4 += u64::from(c.len);
    }
    b.njobs += 1;
    b.chunks_uploaded += 1;
    true
}

#[allow(clippy::too_many_arguments)]
fn fill_header(
    job: &SiftVkJob,
    p: &Plan,
    h: &mut [u32],
    ng: u32,
    gt: u32,
    dt: u32,
    ops: u32,
    pool: u32,
    dead: u32,
) {
    h[..SIFT_VK_J_HDR_WORDS as usize].fill(0);
    h[SIFT_VK_J_NGRAN] = ng;
    h[SIFT_VK_J_NCOLS] = job.ncols;
    h[SIFT_VK_J_NOPS] = job.nops;
    h[SIFT_VK_J_NAGGS] = job.naggs;
    h[SIFT_VK_J_NKEYS] = job.nkeys;
    h[SIFT_VK_J_WHERE] = job.where_slot;
    h[SIFT_VK_J_FLAGS] = p.flags | if p.have_theta { SIFT_VK_FL_THETA } else { 0 };
    h[SIFT_VK_J_GT] = gt;
    h[SIFT_VK_J_DT] = dt;
    h[SIFT_VK_J_OPS] = ops;
    h[SIFT_VK_J_POOL] = pool;
    h[SIFT_VK_J_DEAD] = dead;
    for j in 0..SIFT_VK_MAXKEYS {
        h[SIFT_VK_J_KEYREG + j] = if j < job.nkeys as usize {
            u32::from(job.key_reg[j])
        } else {
            u32::from(SIFT_VK_NONE8)
        };
    }
    for a in 0..SIFT_VK_MAXAGGS {
        h[SIFT_VK_J_AGGKIND + a] = if a < job.naggs as usize {
            u32::from(job.agg[a].kind)
        } else {
            0
        };
        h[SIFT_VK_J_AGGVREG + a] = if a < job.naggs as usize {
            u32::from(job.agg[a].vreg)
        } else {
            u32::from(SIFT_VK_NONE8)
        };
        h[SIFT_VK_J_AGGFREG + a] = if a < job.naggs as usize {
            u32::from(job.agg[a].freg)
        } else {
            u32::from(SIFT_VK_NONE8)
        };
    }
    for j in 0..2 {
        let km = job.dense_kmin[j] as u64;
        h[SIFT_VK_J_DENSE_KMIN + 2 * j] = km as u32;
        h[SIFT_VK_J_DENSE_KMIN + 2 * j + 1] = (km >> 32) as u32;
        h[SIFT_VK_J_DENSE_SPAN + j] = job.dense_span[j];
    }
    h[SIFT_VK_J_DENSE_G] = p.groups;
    h[SIFT_VK_J_HT_MASK] = p.ht_mask;
    h[SIFT_VK_J_HT_STRIDE] = p.stride;
    h[SIFT_VK_J_HT_MAXLOAD] = p.ht_maxload;
    let th = p.theta as u64;
    h[SIFT_VK_J_THETA] = th as u32;
    h[SIFT_VK_J_THETA + 1] = (th >> 32) as u32;
    h[SIFT_VK_J_TOPN_DESC] = u32::from(job.topn_desc);
    h[SIFT_VK_J_TOPN_NULLS] = u32::from(job.topn_nulls);
    h[SIFT_VK_J_CAND_CAP] = p.cand_cap;
    h[SIFT_VK_J_SORTREG] = job.sort_reg;
    if !p.fast {
        return;
    }
    h[SIFT_VK_J_CNT_ROWS] = p.shape.cnt_rows;
    for i in 0..8 {
        h[SIFT_VK_J_FAST_IMM + 2 * i] = p.shape.imm[i] as u32;
        h[SIFT_VK_J_FAST_IMM + 2 * i + 1] = (p.shape.imm[i] >> 32) as u32;
    }
}

struct Mark {
    up: u64,
    unw: u64,
    bytes_up: u64,
    pub(crate) bytes_lz4: u64,
    jobs: u32,
    pend: usize,
    resident: u32,
    uploaded: u32,
}

fn mark_undo(vk: &mut SiftVk, slot_idx: usize, b: &mut Batch, m: &Mark) {
    let to_rm: Vec<_> = vk.slot[slot_idx].pend.drain(m.pend..).collect();
    for k in to_rm {
        cache_remove_key(vk, &k);
    }
    vk.slot[slot_idx].up = m.up;
    vk.slot[slot_idx].unw = m.unw;
    b.njobs = m.jobs;
    b.chunks_resident = m.resident;
    b.chunks_uploaded = m.uploaded;
    b.bytes_uploaded = m.bytes_up;
    b.bytes_lz4 = m.bytes_lz4;
}

unsafe fn fill_row(
    vk: &mut SiftVk,
    slot_idx: usize,
    g: &SiftVkGranule,
    nc: usize,
    row: &mut [[u32; 8]; SIFT_VK_MAXCOLS],
    b: &mut Batch,
) -> BuildStatus {
    for (c, slot) in row.iter_mut().enumerate().take(nc) {
        *slot = [0, SIFT_VK_DC_ALL_NULL, 0, 0, 0, 0, 0, 0];
        let ch = g.col[c];
        if ch.is_null() {
            continue;
        }
        // SAFETY: non-null chunk pointer.
        let chunk = unsafe { &*ch };
        if let Some(eidx) = cache_find_idx(vk, &chunk.key) {
            *slot = vk.ent[eidx].desc;
            cache_touch(vk, eidx);
            b.chunks_resident += 1;
        } else if chunk.bytes.is_null() {
            return BuildStatus::NeedBytes;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        } else if !unsafe { stage_chunk(vk, slot_idx, chunk, slot, b) } {
            return BuildStatus::NoRoom;
        }
    }
    BuildStatus::Ok
}

fn batch_gmax(job: &SiftVkJob, p: &Plan, n: u32) -> u32 {
    let words = CTL_CAP / 4;
    let fixed = u64::from(SIFT_VK_J_HDR_WORDS)
        + u64::from(job.nops) * SIFT_VK_OP_WORDS as u64
        + u64::from(job.npool)
        + 256;
    let per = 4 + u64::from(job.ncols) * 8;
    let lim = if p.tab.is_some() {
        u64::from(TAB_GRAN_MAX)
    } else {
        u64::from(BATCH_GRAN_MAX)
    };
    if fixed >= words {
        return 0;
    }
    let fit = ((words - fixed) / per).min(lim);
    fit.min(u64::from(n)) as u32
}

pub(crate) unsafe fn batch_build(
    vk: &mut SiftVk,
    slot_idx: usize,
    job: &SiftVkJob,
    p: &mut Plan,
    g0: u32,
    g1: u32,
    b: &mut Batch,
) -> BuildStatus {
    let nc = job.ncols;
    let gmax = batch_gmax(job, p, g1 - g0);
    let gt_w = SIFT_VK_J_HDR_WORDS;
    let dt_w = gt_w + gmax * 4;
    let op_w = dt_w + gmax * nc * 8;
    let pool_w = op_w + job.nops * SIFT_VK_OP_WORDS as u32;
    let dead_w = pool_w + job.npool;
    let cap = (CTL_CAP / 4) as u32;
    let t0 = now_ms();

    *b = Batch {
        slot_idx,
        g0,
        id: vk.batch,
        ..Batch::default()
    };
    vk.slot[slot_idx].up = 0;
    vk.slot[slot_idx].unw = 0;
    vk.slot[slot_idx].pend.clear();
    if gmax == 0 {
        write_cstr(&mut vk.err, "the control words of the batch do not fit");
        return BuildStatus::Fail;
    }
    let ctl_ptr = vk.slot[slot_idx].ctl.map.cast::<u32>();
    // SAFETY: `ctl_ptr` points to mapped `CTL_CAP` buffer.
    unsafe {
        if job.nops > 0 {
            ptr::copy_nonoverlapping(
                job.ops,
                ctl_ptr.add(op_w as usize),
                job.nops as usize * SIFT_VK_OP_WORDS as usize,
            );
        }
        if job.npool > 0 {
            ptr::copy_nonoverlapping(job.pool, ctl_ptr.add(pool_w as usize), job.npool as usize);
        }
    }
    if let Some(tidx) = p.tab {
        tab_touch(vk, tidx);
    }
    let mut ndead = 0u32;
    let mut ng = 0u32;
    for i in 0..gmax {
        // SAFETY: `g0 + i < job.ngran`.
        let g = unsafe { &*job.gran.add((g0 + i) as usize) };
        if !g.dead.is_null() && dead_w + (ndead + 1) * 256 > cap {
            break;
        }
        if p.tab.is_none() {
            let mark = Mark {
                up: vk.slot[slot_idx].up,
                unw: vk.slot[slot_idx].unw,
                bytes_up: b.bytes_uploaded,
                bytes_lz4: b.bytes_lz4,
                jobs: b.njobs,
                pend: vk.slot[slot_idx].pend.len(),
                resident: b.chunks_resident,
                uploaded: b.chunks_uploaded,
            };
            let mut row = [[0u32; 8]; SIFT_VK_MAXCOLS];
            // SAFETY: `g` is a valid granule reference.
            let fs = unsafe { fill_row(vk, slot_idx, g, nc as usize, &mut row, b) };
            if fs != BuildStatus::Ok {
                mark_undo(vk, slot_idx, b, &mark);
            }
            if fs == BuildStatus::NeedBytes {
                return fs;
            }
            if fs != BuildStatus::Ok {
                break;
            }
            let flat: &[u32] =
                // SAFETY: `[[u32; 8]; 16]` has contiguous `u32` layout.
                unsafe { core::slice::from_raw_parts(row.as_ptr().cast::<u32>(), nc as usize * 8) };
            // SAFETY: within mapped `ctl` buffer.
            unsafe {
                ptr::copy_nonoverlapping(
                    flat.as_ptr(),
                    ctl_ptr.add(dt_w as usize + i as usize * nc as usize * 8),
                    flat.len(),
                );
            }
            if !p.tab_host.is_empty() {
                let dst_off = ((g0 + i) as usize) * nc as usize * 8;
                p.tab_host[dst_off..dst_off + flat.len()].copy_from_slice(flat);
            }
        }
        let dead_off = if !g.dead.is_null() {
            // SAFETY: `g.dead` holds 256 u32s (1024 bytes).
            unsafe {
                ptr::copy_nonoverlapping(
                    g.dead,
                    ctl_ptr.add(dead_w as usize + ndead as usize * 256),
                    256,
                );
            }
            let off = ndead * 256;
            ndead += 1;
            off
        } else {
            SIFT_VK_DC_ALL_VALID
        };
        // SAFETY: `gt_w + i * 4` is within mapped `ctl` buffer.
        unsafe {
            let gt = ctl_ptr.add(gt_w as usize + i as usize * 4);
            *gt = g.nrows;
            *gt.add(1) = dead_off;
            *gt.add(2) = g.id;
            *gt.add(3) = 0;
        }
        ng += 1;
    }
    if ng == 0 {
        write_cstr(
            &mut vk.err,
            "a granule of the job does not fit the cache or the staging area of the device",
        );
        return BuildStatus::NoRoom;
    }
    b.ng = ng;
    if let Some(tidx) = p.tab {
        b.tab_buf = vk.tab[tidx].buf.b;
        b.tab_src = u64::from(g0) * u64::from(nc) * 32;
        b.tab_dst = u64::from(dt_w) * 4;
        b.tab_bytes = u64::from(ng) * u64::from(nc) * 32;
        b.chunks_resident = ng * nc;
    }
    // SAFETY: `ctl_ptr` holds `SIFT_VK_J_HDR_WORDS` writable u32s.
    let hdr = unsafe { core::slice::from_raw_parts_mut(ctl_ptr, SIFT_VK_J_HDR_WORDS as usize) };
    fill_header(job, p, hdr, ng, gt_w, dt_w, op_w, pool_w, dead_w);
    b.stage_ms = now_ms() - t0;
    BuildStatus::Ok
}

pub fn slot_abandon(vk: &mut SiftVk, slot_idx: usize) {
    if vk.slot[slot_idx].pend.is_empty() {
        return;
    }
    let keys: Vec<_> = vk.slot[slot_idx].pend.drain(..).collect();
    for k in keys {
        cache_remove_key(vk, &k);
    }
    vk.evict_gen += 1;
}

pub(crate) fn batch_check(vk: &mut SiftVk, b: &Batch) -> bool {
    let st_ptr = vk.slot[b.slot_idx].rstat.map.cast::<i64>();
    let mut ok = true;
    for j in 0..b.njobs as usize {
        // SAFETY: `rstat` holds `SIFT_VK_RES_DEC_CAP >= b.njobs` i64 statuses.
        let code = unsafe { *st_ptr.add(j) };
        if code != 0 {
            ok = false;
            write_cstr(
                &mut vk.err,
                &format!(
                    "a chunk could not be decoded on the device (code {})",
                    code as i32
                ),
            );
            break;
        }
    }
    if !ok {
        slot_abandon(vk, b.slot_idx);
    }
    vk.slot[b.slot_idx].pend.clear();
    ok
}
