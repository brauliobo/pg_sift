use sift_pg_base::zero::FromZeros;
pub(super) mod prelude {
    pub(crate) use crate::c::sift_host_alloc;
    pub(crate) use crate::crt::pg_rs_call;
    pub(crate) use crate::crt::test::CtResult;
    pub(crate) use crate::crt::test::ct_err;
    pub(crate) use crate::crt::test::f1_store::close_rel;
    pub(crate) use crate::crt::test::f1_store::maint_lock;
    pub(crate) use crate::crt::test::f1_store::maint_unlock;
    pub(crate) use crate::crt::test::f1_store::open_index;
    pub(crate) use crate::crt::test::f1_store::{WriteTestSegmentRsArgs, write_test_segment_rs};
    pub(crate) use crate::crt::test::fc_array_raw;
    pub(crate) use crate::crt::test::fc_i32;
    pub(crate) use crate::crt::test::fc_i64;
    pub(crate) use crate::crt::test::fc_oid;
    pub(crate) use crate::crt::test::fc_text;
    pub(crate) use crate::crt::test::srf_init;
    pub(crate) use crate::crt::test::srf_put;
    pub(crate) use crate::crt::test::text_datum;
    pub(crate) use crate::crt::test::tuple_row;
    pub(crate) use crate::f1::consts::{SIFT_BLCKSZ, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD};
    pub(crate) use crate::f1::core::dirpart::{sift_dir_part_inherit, sift_dir_part_replace};
    pub(crate) use crate::f1::core::order_bound::{
        BoundKeyC, OrderCtxC, sift_colk_bound_pack, sift_colk_bound_unpack,
    };
    pub(crate) use crate::f1::lane::live::{
        CSiftLiveBridge, sift_live_clear, sift_live_dirty, sift_live_write,
    };
    pub(crate) use crate::f1::lane::live_repair::{
        CSiftLiveAudit, CSiftLiveUnit, sift_rs_f1_live_audit, sift_rs_f1_live_repair,
    };
    pub(crate) use crate::f1::store::dirchain::{
        SiftRsF1DirchainReadArgs, sift_rs_f1_dirchain_read,
    };
    pub(crate) use crate::f1::store::eng::sift_dir_parts_read;
    pub(crate) use crate::f1::store::host::{
        FIRST_DATA_BLKNO, MarkBufferDirty, PG_ACCESS_SHARE_LOCK, PG_BUF_EXCL, PG_BUF_SHARE,
        PG_ROW_EXCLUSIVE_LOCK, ReadBufOpArgs, ReleaseBuffer, UnlockReleaseBuffer, read_buf_op,
        rel_name_string,
    };
    pub(crate) use crate::f1::store::ops::{
        CSiftDirChange, dir_read_rs, dir_update_rs, freelist_walk_rs, lock_meta_rs, sift_dir_free,
    };
    pub(crate) use crate::f1::store::store::sift_rs_f1_store_new_gen;
    pub(crate) use crate::f1::store::types::{CSiftDirChain, CSiftDirPart, CSiftSegEntry};
    pub(crate) use crate::root::range::{
        SiftBound, SiftComp, SiftRange, sift_bound_clear, sift_bound_comp, sift_bound_pack,
        sift_bound_push_i64, sift_bound_push_tid, sift_bound_tid, sift_bound_unpack,
        sift_prefix_range,
    };
    pub(crate) use core::ffi::{c_int, c_void};
    pub(crate) use core::ptr;
    pub(crate) use sift_abi::format::SIFT_BOUND_BYTES;
    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{SiftErrBuf, SiftStatus};
    pub(crate) use sift_f1_store::dir_substrate::wire::{SIFT_DIR_WIDE_MAX, SiftSegKind};
    pub(crate) use std::collections::HashSet;
}
use crate::crt::test::f1_dir::prelude::*;
pub(super) use crate::crt::test::f1_dir_live::run_live_repair;
pub(crate) use crate::crt::test::f1_dir_live::{
    build_cb_push, run_test_ambuild, run_test_ambuildempty,
};
pub(super) const ORD_BITS: usize = 6;
pub(super) const ORD_DIGITS: usize = 4;
pub(super) use crate::abi::consts::{SIFT_WRITE_BULK, SIFT_WRITE_INIT, SIFT_WRITE_SHARED};
#[repr(C)]
pub(super) struct DirEditArg {
    pub(super) op: u8, // 0=ins,1=del,2=rev,3=part,4=bound,5=split,6=grow,7=merge,8=nest,9=set
    pub(super) pos: i32,
    pub(super) n: i32,
    pub(super) first_gen: u64,
    pub(super) nnew: i32,
    pub(super) ord: *const i64,
}
#[repr(C)]
pub(crate) struct BuildState {
    pub(super) vals: Vec<i32>,
}
#[repr(C)]
pub(super) struct PublishArg {
    pub(super) n: i32,
    pub(super) entries: *const CSiftSegEntry,
}
pub(super) const TWO_LEAVES: OrderCtxC = OrderCtxC {
    schema: ptr::null(),
    leaf: ptr::null(),
    nleaf: 2,
};
pub(super) const ONE_LEAF: OrderCtxC = OrderCtxC {
    schema: ptr::null(),
    leaf: ptr::null(),
    nleaf: 1,
};
pub(super) fn part_key(generation: u64) -> BoundKeyC {
    const SECOND: [i64; 3] = [i64::MIN, i64::MAX, 0];
    BoundKeyC {
        k: [
            (generation / 3) as i64 - 5,
            SECOND[(generation % 3) as usize],
            i64::MIN,
        ],
        nul: [false, generation % 3 == 2, false],
        has_tid: false,
        tid: 0,
        rows: 0,
    }
}
pub(super) fn ordinal_bound(o: i64, b: &mut SiftBound) {
    let mut d = [0i32; ORD_DIGITS];
    for (i, slot) in d.iter_mut().enumerate() {
        *slot = ((o >> (ORD_BITS * (ORD_DIGITS - 1 - i))) & ((1 << ORD_BITS) - 1)) as i32;
    }
    let mut ncomp = 0usize;
    for (i, &dv) in d[..ORD_DIGITS - 1].iter().enumerate() {
        if dv != 0 {
            ncomp = i + 1;
        }
    }
    if d[ORD_DIGITS - 1] != 0 {
        ncomp = ORD_DIGITS - 1;
    }
    unsafe {
        sift_bound_clear(b);
        for &dv in &d[..ncomp] {
            sift_bound_push_i64(b, i64::from(dv - 8));
        }
        if d[ORD_DIGITS - 1] != 0 {
            sift_bound_push_tid(b, d[ORD_DIGITS - 1] as u64);
        }
    }
}
pub(super) fn bound_ordinal(b: &SiftBound) -> i64 {
    unsafe {
        let (mut o, mut tid) = (0i64, 0u64);
        for i in 0..ORD_DIGITS - 1 {
            let mut v = 0i64;
            let part = if sift_bound_comp(b, i as u32, &mut v) == SiftComp::Value {
                v + 8
            } else {
                0
            };
            o = (o << ORD_BITS) | part;
        }
        let t = if sift_bound_tid(b, &mut tid) {
            tid as i64
        } else {
            0
        };
        (o << ORD_BITS) | t
    }
}
pub(super) unsafe fn repartition(
    meta: *mut u8,
    dir: *mut u8,
    pos: usize,
    nold: usize,
    nnew: usize,
    bounded: bool,
    ord: *const i64,
) {
    unsafe {
        let nsegs_p = dir.add(4).cast::<u16>();
        let nsegs = ptr::read_unaligned(nsegs_p) as usize;
        let segs = dir.add(8).cast::<CSiftSegEntry>();
        let mut old = Vec::with_capacity(nold);
        for i in 0..nold {
            old.push((*segs.add(pos + i)).generation);
        }
        ptr::copy(
            segs.add(pos + nold),
            segs.add(pos + nnew),
            nsegs - pos - nold,
        );
        let mut lo = vec![[0u8; SIFT_BOUND_BYTES]; nnew.max(1)];
        let ng_p = meta.add(24).cast::<u64>();
        for i in 0..nnew {
            let generation = ptr::read_unaligned(ng_p);
            ptr::write_unaligned(ng_p, generation + 1);
            *segs.add(pos + i) = CSiftSegEntry {
                generation,
                kind: SiftSegKind::ValRun as u8,
                header_blk: INVALID_BLOCK_NUMBER,
                ndocs: generation * 7,
                ..CSiftSegEntry::default()
            };
            let mut b: SiftBound = FromZeros::new_zeroed();
            if !ord.is_null() {
                ordinal_bound(*ord.add(i), &mut b);
            } else {
                let bk = part_key(generation);
                sift_colk_bound_pack(&TWO_LEAVES, &bk, ptr::from_mut(&mut b).cast());
            }
            sift_bound_pack(&b, lo[i].as_mut_ptr());
        }
        ptr::write_unaligned(nsegs_p, (nsegs + nnew - nold) as u16);
        let lo_ptr = if bounded || !ord.is_null() {
            lo.as_ptr()
        } else {
            ptr::null()
        };
        sift_dir_part_replace(
            old.as_ptr(),
            nold as i32,
            segs.add(pos).cast(),
            nnew as i32,
            lo_ptr,
        );
    }
}
pub(super) unsafe extern "C" fn edit_entries_cb(
    meta: *mut sift_abi::handles::SiftMetaPageData,
    dir: *mut sift_abi::handles::SiftDirectoryData,
    _extra: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        let a = &mut *(arg.cast::<DirEditArg>());
        let mp = meta.cast::<u8>();
        let dp = dir.cast::<u8>();
        let nsegs_p = dp.add(4).cast::<u16>();
        let nsegs = ptr::read_unaligned(nsegs_p) as usize;
        let segs = dp.add(8).cast::<CSiftSegEntry>();
        let (pos, n) = (a.pos as usize, a.n as usize);
        let ng_p = mp.add(24).cast::<u64>();
        let fill_runs = |start: usize, count: usize| {
            for i in 0..count {
                let g = ptr::read_unaligned(ng_p);
                ptr::write_unaligned(ng_p, g + 1);
                *segs.add(start + i) = CSiftSegEntry {
                    generation: g,
                    kind: SiftSegKind::ValRun as u8,
                    header_blk: INVALID_BLOCK_NUMBER,
                    ndocs: g * 7,
                    ..CSiftSegEntry::default()
                };
            }
        };
        match a.op {
            0 => {
                ptr::copy(segs.add(pos), segs.add(pos + n), nsegs - pos);
                a.first_gen = ptr::read_unaligned(ng_p);
                fill_runs(pos, n);
                ptr::write_unaligned(nsegs_p, (nsegs + n) as u16);
            }
            1 => {
                ptr::copy(segs.add(pos + n), segs.add(pos), nsegs - pos - n);
                ptr::write_unaligned(nsegs_p, (nsegs - n) as u16);
            }
            2 => {
                for i in 0..n / 2 {
                    ptr::swap(segs.add(pos + i), segs.add(pos + n - 1 - i));
                }
            }
            3 => repartition(mp, dp, pos, n, n, false, ptr::null()),
            4 => repartition(mp, dp, pos, n, n, true, ptr::null()),
            5 => repartition(mp, dp, pos, 1, n, false, ptr::null()),
            6 => {
                let home = (*segs.add(pos)).generation;
                ptr::copy(segs.add(pos + 1), segs.add(pos + n), nsegs - pos - 1);
                fill_runs(pos, n);
                ptr::write_unaligned(nsegs_p, (nsegs + n - 1) as u16);
                sift_dir_part_inherit(&home, 1, segs.add(pos).cast(), n as i32);
            }
            7 => repartition(mp, dp, pos, n, 1, false, ptr::null()),
            8 => {
                a.first_gen = ptr::read_unaligned(ng_p);
                repartition(mp, dp, pos, n, a.nnew as usize, true, a.ord);
            }
            9 => {
                for i in 0..n {
                    (*segs.add(pos + i)).ndocs += 1;
                }
            }
            _ => {}
        }
    }
}
pub(crate) fn dir_parts_srf_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
    index: *mut sift_abi::HostRel,
    segs: *mut *mut CSiftSegEntry,
    parts: *mut *mut CSiftDirPart,
    err: &mut SiftErrBuf,
) -> CtResult<i32> {
    let mut snap = ptr::null_mut();
    let st = dir_read_rs(index, true, ptr::null(), &mut snap, err);
    st.into_result()?;
    let np = unsafe { sift_dir_parts_read(index, snap, segs, parts) };
    srf_init(fcinfo, err)?;
    Ok(np)
}
pub unsafe extern "C" fn sift_test_dir_parts_srf(
    fcinfo: *mut sift_abi::HostCallInfo,
    index: *mut sift_abi::HostRel,
    segs: *mut *mut CSiftSegEntry,
    parts: *mut *mut CSiftDirPart,
) -> c_int {
    let mut np = 0;
    unsafe {
        pg_rs_call(index, |eb| {
            match dir_parts_srf_rs(fcinfo, index, segs, parts, eb) {
                Ok(v) => {
                    np = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    np
}
pub(crate) fn dispatch(id: u32, fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<Option<u64>> {
    match id {
        1 => run_dir_edit(fc, err).map(Some),
        2 => run_dir_list(fc, err).map(|()| Some(0)),
        3 => run_dir_info(fc, err).map(Some),
        4 => run_dir_check(fc, err).map(Some),
        5 => run_dir_read_stale(fc, err).map(|()| Some(0)),
        6 => run_dir_parts(fc, err).map(|()| Some(0)),
        7 => run_dir_blocks(fc, err).map(|()| Some(0)),
        8 => run_dir_part_bounds(fc, err).map(|()| Some(0)),
        9 => run_dir_nest(fc, err).map(Some),
        10 => run_dir_nested(fc, err).map(|()| Some(0)),
        11 => run_dir_prefix(fc, err).map(|()| Some(0)),
        12 => run_live_repair(fc, err).map(|()| Some(0)),
        _ => Err(ct_err("unknown f1_dir test id", err)),
    }
}
pub(super) fn run_dir_edit(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<u64> {
    unsafe {
        let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ROW_EXCLUSIVE_LOCK, None, err)?;
        let op_s = fc_text(fc.cast(), 1, err)?;
        let pos = fc_i32(fc.cast(), 2, err)?;
        let n = fc_i32(fc.cast(), 3, err)?;
        let mut cur = ptr::null_mut();
        let st = dir_read_rs(idx.cast(), true, ptr::null(), &mut cur, err);
        if !st.is_ok() {
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err);
            return Err(st);
        }
        let cur_nsegs = (*cur).nsegs;
        sift_dir_free(cur);
        let op_code = match op_s.as_str() {
            "ins" => Some(0u8),
            "del" => Some(1),
            "rev" => Some(2),
            "part" => Some(3),
            "bound" => Some(4),
            "split" => Some(5),
            "grow" => Some(6),
            "merge" => Some(7),
            "set" => Some(9),
            "rechain" => Some(255),
            _ => None,
        };
        let adds = matches!(op_s.as_str(), "ins" | "split" | "grow");
        if op_s != "rechain"
            && (pos < 0
                || n < 0
                || pos + if adds { 0 } else { n } > cur_nsegs
                || (op_s != "ins" && adds && pos >= cur_nsegs))
            || cur_nsegs + if adds { n } else { 0 } > SIFT_DIR_WIDE_MAX as i32
        {
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err);
            return Err(ct_err(
                &format!("directory edit {op_s} {pos} {n} does not fit {cur_nsegs} entries"),
                err,
            ));
        }
        let Some(code) = op_code else {
            let _ = close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err);
            return Err(ct_err(&format!("unknown directory edit \"{op_s}\""), err));
        };
        let mut arg = DirEditArg {
            op: code,
            pos,
            n,
            first_gen: 0,
            nnew: 0,
            ord: ptr::null(),
        };
        maint_lock(idx.cast(), false, err)?;
        let st = if code == 255 {
            let chg = CSiftDirChange {
                chain_below: pos as u32,
                extra: INVALID_BUFFER,
                ..CSiftDirChange::default()
            };
            dir_update_rs(idx.cast(), &chg, err)
        } else {
            let chg = CSiftDirChange {
                fn_cb: Some(edit_entries_cb),
                arg: ptr::from_mut(&mut arg).cast(),
                nadd: n,
                extra: INVALID_BUFFER,
                ..CSiftDirChange::default()
            };
            dir_update_rs(idx.cast(), &chg, err)
        };
        maint_unlock(idx.cast(), false);
        close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err)?;
        st.into_result()?;
        Ok(arg.first_gen)
    }
}
pub(super) fn run_dir_list(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    unsafe {
        let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
        srf_init(fc.cast(), err)?;
        let mut snap = ptr::null_mut();
        let st = dir_read_rs(idx.cast(), true, ptr::null(), &mut snap, err);
        if !st.is_ok() {
            let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
            return Err(st);
        }
        let segs = (*snap).segs_slice();
        for (i, s) in segs.iter().enumerate() {
            let v = [i as u64, s.generation, s.ndocs];
            let n = [false; 3];
            srf_put(fc.cast(), &v, &n, err)?;
        }
        sift_dir_free(snap);
        close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)
    }
}
pub(super) fn run_dir_info(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<u64> {
    unsafe {
        let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
        let mut snap = ptr::null_mut();
        let st = dir_read_rs(idx.cast(), true, ptr::null(), &mut snap, err);
        if !st.is_ok() {
            let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
            return Err(st);
        }
        let s = &*snap;
        let minor = u16::from_ne_bytes(s.meta[6..8].try_into().unwrap_or([0; 2]));
        let mut top = 0u32;
        for i in 0..s.nchain.max(0) as usize {
            top = top.max(*s.chain.add(i));
        }
        let vals = [
            u64::from(s.version),
            s.nsegs as u64,
            u64::from(s.nchain > 0),
            s.nchain as u64,
            u64::from(minor),
            u64::from(top),
        ];
        let nulls = [false; 6];
        sift_dir_free(snap);
        close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)?;
        tuple_row(fc.cast(), &vals, &nulls, err)
    }
}
pub(super) fn run_dir_read_stale(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    unsafe {
        let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
        let mut snap = ptr::null_mut();
        let st = dir_read_rs(idx.cast(), true, ptr::null(), &mut snap, err);
        if !st.is_ok() {
            let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
            return Err(st);
        }
        let s = &*snap;
        if s.nchain == 0 {
            let name = rel_name_string(idx.cast());
            sift_dir_free(snap);
            let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
            return Err(ct_err(
                &format!("sift test: the directory of \"{name}\" is not chained"),
                err,
            ));
        }
        let (root, ver) = (*s.chain, u64::from(s.version) + 1);
        sift_dir_free(snap);
        let mut segs = ptr::null_mut();
        let mut chain = CSiftDirChain::default();
        let mut n = 0;
        let st = crate::guard::run_ffi(err, || {
            sift_rs_f1_dirchain_read(SiftRsF1DirchainReadArgs {
                index: idx.cast(),
                root,
                version: ver,
                room: 0,
                keys: ptr::null(),
                segs_out: &mut segs,
                chain_out: &mut chain,
                n_out: &mut n,
            })
        });
        let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
        if st.is_ok() { Ok(()) } else { Err(st) }
    }
}
pub(super) fn run_dir_parts(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    unsafe {
        let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
        let (mut parts, mut segs) = (ptr::null_mut(), ptr::null_mut());
        let np = dir_parts_srf_rs(fc.cast(), idx.cast(), &mut segs, &mut parts, &mut *err)?;
        for &p in sift_pg_base::guard::opt_slice(parts, np.max(0) as usize) {
            let g = (*segs.add(p.first as usize)).generation;
            srf_put(
                fc.cast(),
                &[u64::from(p.first), u64::from(p.n), p.lineage, g],
                &[false; 4],
                err,
            )?;
        }
        close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)
    }
}
pub(super) fn run_dir_blocks(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    unsafe {
        let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
        let mut snap = ptr::null_mut();
        let st = dir_read_rs(idx.cast(), true, ptr::null(), &mut snap, err);
        if !st.is_ok() {
            let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
            return Err(st);
        }
        srf_init(fc.cast(), err)?;
        let s = &*snap;
        for (i, &blk) in (sift_pg_base::guard::opt_slice(s.chain, s.nchain.max(0) as usize))
            .iter()
            .enumerate()
        {
            srf_put(fc.cast(), &[i as u64, u64::from(blk)], &[false; 2], err)?;
        }
        sift_dir_free(snap);
        close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)
    }
}
pub(super) fn run_dir_part_bounds(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    unsafe {
        let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
        let (mut parts, mut segs) = (ptr::null_mut(), ptr::null_mut());
        let np = dir_parts_srf_rs(fc.cast(), idx.cast(), &mut segs, &mut parts, &mut *err)?;
        for &p in sift_pg_base::guard::opt_slice(parts, np.max(0) as usize) {
            let want = part_key((*segs.add(p.first as usize)).generation);
            let mut b: SiftBound = FromZeros::new_zeroed();
            let stored = sift_bound_unpack(p.lo.as_ptr(), &mut b);
            let mut got = BoundKeyC {
                k: [0; 3],
                nul: [false; 3],
                has_tid: false,
                tid: 0,
                rows: 0,
            };
            let mut packed: SiftBound = FromZeros::new_zeroed();
            let mut first_leaf: SiftBound = FromZeros::new_zeroed();
            let mut lowest = got;
            let mut bytes = [0u8; SIFT_BOUND_BYTES];
            if stored {
                sift_colk_bound_unpack(&TWO_LEAVES, ptr::from_ref(&b).cast(), &mut got);
            }
            sift_colk_bound_pack(&TWO_LEAVES, &want, ptr::from_mut(&mut packed).cast());
            sift_bound_pack(&packed, bytes.as_mut_ptr());
            sift_colk_bound_pack(&ONE_LEAF, &want, ptr::from_mut(&mut first_leaf).cast());
            sift_colk_bound_unpack(&TWO_LEAVES, ptr::from_ref(&first_leaf).cast(), &mut lowest);
            let ok_exact = stored && got.k == want.k && got.nul == want.nul && bytes == p.lo;
            let ok_low = lowest.k[0] == want.k[0]
                && lowest.k[1] == i64::MIN
                && !lowest.nul[0]
                && !lowest.nul[1];
            srf_put(
                fc.cast(),
                &[
                    u64::from(p.first),
                    u64::from(ok_exact),
                    u64::from(ok_low),
                    u64::from(stored),
                ],
                &[false; 4],
                err,
            )?;
        }
        close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)
    }
}
pub(super) fn run_dir_nest(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<u64> {
    let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ROW_EXCLUSIVE_LOCK, None, err)?;
    let (ptr_raw, nnew) = fc_array_raw(fc.cast(), 3, err)?;
    let mut arg = DirEditArg {
        op: 8,
        pos: fc_i32(fc.cast(), 1, err)?,
        n: fc_i32(fc.cast(), 2, err)?,
        first_gen: 0,
        nnew: nnew as i32,
        ord: ptr_raw.cast(),
    };
    maint_lock(idx.cast(), false, err)?;
    let chg = CSiftDirChange {
        fn_cb: Some(edit_entries_cb),
        arg: ptr::from_mut(&mut arg).cast(),
        nadd: arg.nnew,
        extra: INVALID_BUFFER,
        ..CSiftDirChange::default()
    };
    let st = dir_update_rs(idx.cast(), &chg, err);
    maint_unlock(idx.cast(), false);
    close_rel(idx.cast(), PG_ROW_EXCLUSIVE_LOCK, err)?;
    st.into_result()?;
    Ok(arg.first_gen)
}
pub(super) fn run_dir_nested(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    unsafe {
        let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
        let (mut parts, mut segs) = (ptr::null_mut(), ptr::null_mut());
        let np = dir_parts_srf_rs(fc.cast(), idx.cast(), &mut segs, &mut parts, &mut *err)?;
        for (i, &p) in (sift_pg_base::guard::opt_slice(parts, np.max(0) as usize))
            .iter()
            .enumerate()
        {
            let mut b: SiftBound = FromZeros::new_zeroed();
            if !(sift_bound_unpack(p.lo.as_ptr(), &mut b)) {
                let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
                return Err(ct_err(
                    &format!("the bound of partition {i} is no bound"),
                    err,
                ));
            }
            srf_put(
                fc.cast(),
                &[u64::from(p.first), u64::from(p.n), bound_ordinal(&b) as u64],
                &[false; 3],
                err,
            )?;
        }
        close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)
    }
}
pub(super) fn run_dir_prefix(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<()> {
    unsafe {
        let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
        let (d_raw, ndigits) = fc_array_raw(fc.cast(), 1, err)?;
        let tid = fc_i64(fc.cast(), 2, err)?;
        let mut snap = ptr::null_mut();
        let st = dir_read_rs(idx.cast(), true, ptr::null(), &mut snap, err);
        if !st.is_ok() {
            let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
            return Err(st);
        }
        #[repr(C)]
        struct KeyRange {
            keys: SiftRange,
            shared: bool,
            _pad: [u8; 7],
        }
        let mut prefix: SiftBound = FromZeros::new_zeroed();
        let mut kr = KeyRange {
            keys: FromZeros::new_zeroed(),
            shared: false,
            _pad: [0; 7],
        };
        {
            sift_bound_clear(&mut prefix);
            let dp = d_raw.cast::<i32>();
            for i in 0..ndigits {
                sift_bound_push_i64(&mut prefix, i64::from(*dp.add(i) - 8));
            }
            if tid >= 0 {
                sift_bound_push_tid(&mut prefix, tid as u64);
            }
            sift_prefix_range(&prefix, 3, &mut kr.keys);
        }
        srf_init(fc.cast(), err)?;
        let s = &*snap;
        let mut chain = CSiftDirChain::default();
        let (mut segs, mut n) = (ptr::null_mut(), 0);
        if s.nchain > 0 {
            let st = crate::guard::run_ffi(err, || {
                sift_rs_f1_dirchain_read(SiftRsF1DirchainReadArgs {
                    index: idx.cast(),
                    root: *s.chain,
                    version: u64::from(s.version),
                    room: 0,
                    keys: ptr::from_ref(&kr).cast(),
                    segs_out: &mut segs,
                    chain_out: &mut chain,
                    n_out: &mut n,
                })
            });
            if !st.is_ok() {
                sift_dir_free(snap);
                let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
                return Err(st);
            }
        }
        for i in 0..n.max(0) as usize {
            let g = (*segs.add(i)).generation;
            srf_put(fc.cast(), &[g, chain.nblocks as u64], &[false; 2], err)?;
        }
        sift_dir_free(snap);
        close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)
    }
}
pub(super) fn run_dir_check(fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<u64> {
    unsafe {
        let idx = open_index(fc_oid(fc.cast(), 0, err)?, PG_ACCESS_SHARE_LOCK, None, err)?;
        let mut snap = ptr::null_mut();
        let st = dir_read_rs(idx.cast(), true, ptr::null(), &mut snap, err);
        if !st.is_ok() {
            let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
            return Err(st);
        }
        let s = &*snap;
        let hwm = s.meta_u32(52);
        let nchain = s.nchain;
        let mut set = HashSet::new();
        for &blk in sift_pg_base::guard::opt_slice(s.chain, nchain.max(0) as usize) {
            if blk < FIRST_DATA_BLKNO || blk >= hwm {
                sift_dir_free(snap);
                let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
                return Err(ct_err(
                    &format!(
                        "directory chain block {blk} lies outside [{FIRST_DATA_BLKNO}, {hwm})"
                    ),
                    err,
                ));
            }
            if !set.insert(blk) {
                sift_dir_free(snap);
                let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
                return Err(ct_err(
                    &format!("directory chain block {blk} appears twice"),
                    err,
                ));
            }
        }
        sift_dir_free(snap);
        let mut mb = INVALID_BUFFER;
        let st = lock_meta_rs(idx.cast(), PG_BUF_SHARE as i32, &mut mb, err);
        if !st.is_ok() {
            let _ = close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err);
            return Err(st);
        }
        let st = freelist_walk_rs(
            idx.cast(),
            mb,
            |blk, exts, eb| {
                if set.contains(&blk) {
                    return Err(ct_err(
                        &format!("free list page {blk} is a block of the directory chain"),
                        eb,
                    ));
                }
                for e in exts {
                    for b in e.start..e.start + e.nblocks {
                        if set.contains(&b) {
                            return Err(ct_err(
                                &format!("block {b} of the directory chain is free"),
                                eb,
                            ));
                        }
                    }
                }
                Ok(true)
            },
            err,
        );
        UnlockReleaseBuffer(mb);
        close_rel(idx.cast(), PG_ACCESS_SHARE_LOCK, err)?;
        st.into_result()?;
        Ok(nchain as u64)
    }
}
