use sift_pg_base::zero::FromZeros;
pub(super) mod prelude {
    pub(crate) use crate::c::sift_host_alloc;
    pub(crate) use crate::crt::test::CtResult;
    pub(crate) use crate::crt::test::ct_err;
    pub(crate) use crate::crt::test::f1_store::TestWriteTxn;
    pub(crate) use crate::crt::test::f1_store::maint_lock;
    pub(crate) use crate::crt::test::f1_store::maint_unlock;
    pub(crate) use crate::crt::test::f1_store::open_index;
    pub(crate) use crate::crt::test::f1_store::write_test_segment_rs;
    pub(crate) use crate::crt::test::f1_store::wt_open_ct;
    pub(crate) use crate::crt::test::fc_array_slice;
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
    pub(crate) use crate::f1::core::order_bound::{BoundKeyC, OrderCtxC, sift_colk_bound_pack, sift_colk_bound_unpack};
    pub(crate) use crate::f1::lane::live::{CSiftLiveBridge, sift_live_clear, sift_live_dirty, sift_live_write};
    pub(crate) use crate::f1::lane::live_repair::{
        CSiftLiveAudit, CSiftLiveUnit, sift_rs_f1_live_audit, sift_rs_f1_live_repair,
    };
    pub(crate) use crate::f1::store::dirchain::read_directory_chain;
    pub(crate) use crate::f1::store::eng::sift_dir_parts_read;
    pub(crate) use crate::f1::store::host::{
        FIRST_DATA_BLKNO, PG_ACCESS_SHARE_LOCK, PG_BUF_EXCL, PG_ROW_EXCLUSIVE_LOCK, rel_name_string,
    };
    pub(crate) use crate::f1::store::ops::{CSiftDirChange, Directory, freelist_walk_rs, try_dir_update};
    pub(crate) use crate::f1::store::store::try_store_new_gen;
    pub(crate) use crate::f1::store::types::{CSiftDirPart, CSiftSegEntry};
    pub(crate) use crate::root::range::{
        SiftBound, SiftComp, SiftKeyRange, sift_bound_clear, sift_bound_pack, sift_bound_push_tid, sift_bound_unpack,
        sift_prefix_range,
    };
    pub(crate) use core::ffi::{c_int, c_void};
    pub(crate) use core::ptr::{self, NonNull};
    pub(crate) use sift_abi::format::SIFT_BOUND_BYTES;
    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{HostCallInfo, HostRel, PgIndexInfo, SiftErrBuf};
    pub(crate) use sift_f1_store::dir_substrate::wire::{SIFT_DIR_WIDE_MAX, SiftSegKind};
    pub(crate) use std::collections::HashSet;
}
use crate::crt::test::f1_dir::prelude::*;
pub(super) use crate::crt::test::f1_dir_live::run_live_repair;
pub(crate) use crate::crt::test::f1_dir_live::{build_cb_push, run_test_ambuild, run_test_ambuildempty};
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
pub(super) const TWO_LEAVES: OrderCtxC = OrderCtxC { schema: ptr::null(), leaf: ptr::null(), nleaf: 2 };
pub(super) const ONE_LEAF: OrderCtxC = OrderCtxC { schema: ptr::null(), leaf: ptr::null(), nleaf: 1 };
pub(super) fn part_key(generation: u64) -> BoundKeyC {
    const SECOND: [i64; 3] = [i64::MIN, i64::MAX, 0];
    BoundKeyC {
        k: [(generation / 3) as i64 - 5, SECOND[(generation % 3) as usize], i64::MIN],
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
            b.push_key_i64(i64::from(dv - 8), 0);
        }
        if d[ORD_DIGITS - 1] != 0 {
            sift_bound_push_tid(b, d[ORD_DIGITS - 1] as u64);
        }
    }
}
pub(super) fn bound_ordinal(b: &SiftBound) -> i64 {
    let mut o = 0i64;
    for i in 0..ORD_DIGITS - 1 {
        let part = match b.comp(i as u32) {
            (SiftComp::Value, v) => v + 8,
            _ => 0,
        };
        o = (o << ORD_BITS) | part;
    }
    (o << ORD_BITS) | b.tid().unwrap_or_default() as i64
}
pub(super) fn repartition(
    meta: core::ptr::NonNull<u8>,
    dir: core::ptr::NonNull<u8>,
    pos: usize,
    nold: usize,
    nnew: usize,
    bounded: bool,
    ord: Option<&[i64]>,
) {
    let (meta, dir) = (meta.as_ptr(), dir.as_ptr());
    unsafe {
        let nsegs_p = dir.add(4).cast::<u16>();
        let nsegs = ptr::read_unaligned(nsegs_p) as usize;
        let segs = dir.add(8).cast::<CSiftSegEntry>();
        let mut old = Vec::with_capacity(nold);
        for i in 0..nold {
            old.push((*segs.add(pos + i)).generation);
        }
        ptr::copy(segs.add(pos + nold), segs.add(pos + nnew), nsegs - pos - nold);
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
            if let Some(ord) = ord {
                ordinal_bound(ord[i], &mut b);
            } else {
                let bk = part_key(generation);
                b = sift_colk_bound_pack(&TWO_LEAVES, &bk);
            }
            sift_bound_pack(&b, lo[i].as_mut_ptr());
        }
        ptr::write_unaligned(nsegs_p, (nsegs + nnew - nold) as u16);
        let lo_ptr = if bounded || ord.is_some() { lo.as_ptr() } else { ptr::null() };
        sift_dir_part_replace(old.as_ptr(), nold as i32, segs.add(pos).cast(), nnew as i32, lo_ptr);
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
            3 => repartition(
                core::ptr::NonNull::new_unchecked(mp),
                core::ptr::NonNull::new_unchecked(dp),
                pos,
                n,
                n,
                false,
                None,
            ),
            4 => repartition(
                core::ptr::NonNull::new_unchecked(mp),
                core::ptr::NonNull::new_unchecked(dp),
                pos,
                n,
                n,
                true,
                None,
            ),
            5 => repartition(
                core::ptr::NonNull::new_unchecked(mp),
                core::ptr::NonNull::new_unchecked(dp),
                pos,
                1,
                n,
                false,
                None,
            ),
            6 => {
                let home = (*segs.add(pos)).generation;
                ptr::copy(segs.add(pos + 1), segs.add(pos + n), nsegs - pos - 1);
                fill_runs(pos, n);
                ptr::write_unaligned(nsegs_p, (nsegs + n - 1) as u16);
                sift_dir_part_inherit(&[home], sift_pg_base::guard::opt_slice(segs.add(pos).cast(), n as usize));
            }
            7 => repartition(
                core::ptr::NonNull::new_unchecked(mp),
                core::ptr::NonNull::new_unchecked(dp),
                pos,
                n,
                1,
                false,
                None,
            ),
            8 => {
                a.first_gen = ptr::read_unaligned(ng_p);
                let ord = (!a.ord.is_null()).then(|| sift_pg_base::guard::opt_slice(a.ord, a.nnew.max(0) as usize));
                repartition(
                    core::ptr::NonNull::new_unchecked(mp),
                    core::ptr::NonNull::new_unchecked(dp),
                    pos,
                    n,
                    a.nnew as usize,
                    true,
                    ord,
                );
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
pub(crate) struct DirPartsSnap {
    segs: *mut CSiftSegEntry,
    parts: *mut CSiftDirPart,
    np: i32,
}
impl DirPartsSnap {
    fn parts(&self) -> &[CSiftDirPart] {
        // SAFETY: `sift_dir_parts_read` returns `self.np` valid `CSiftDirPart` entries.
        unsafe { sift_pg_base::guard::opt_slice(self.parts, self.np.max(0) as usize) }
    }
    fn seg_gen(&self, first: u32) -> u64 {
        // SAFETY: `first` is a valid segment index from `self.parts()`.
        unsafe { (*self.segs.add(first as usize)).generation }
    }
}
pub(crate) fn dir_parts_srf_rs(fcinfo: &HostCallInfo, index: &HostRel) -> CtResult<DirPartsSnap> {
    let snap = Directory::read(index)?;
    let (mut segs, mut parts) = (ptr::null_mut(), ptr::null_mut());
    let np = sift_dir_parts_read(index, snap.header(), &mut segs, &mut parts);
    srf_init(fcinfo)?;
    if np == 0 {
        segs = ptr::null_mut();
    }
    Ok(DirPartsSnap { segs, parts, np })
}
pub unsafe extern "C" fn sift_test_dir_parts_srf(
    fcinfo: *mut HostCallInfo,
    index: *mut HostRel,
    segs: *mut *mut CSiftSegEntry,
    parts: *mut *mut CSiftDirPart,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, 0, |out| {
            let dp = dir_parts_srf_rs(&*fcinfo, &*index)?;
            *segs = dp.segs;
            *parts = dp.parts;
            *out = dp.np;
            Ok(())
        })
    }
}
pub(crate) fn dispatch(id: u32, fc: &HostCallInfo) -> CtResult<Option<u64>> {
    match id {
        1 => run_dir_edit(fc).map(Some),
        2 => run_dir_list(fc).map(|()| Some(0)),
        3 => run_dir_info(fc).map(Some),
        4 => run_dir_check(fc).map(Some),
        5 => run_dir_read_stale(fc).map(|()| Some(0)),
        6 => run_dir_parts(fc).map(|()| Some(0)),
        7 => run_dir_blocks(fc).map(|()| Some(0)),
        8 => run_dir_part_bounds(fc).map(|()| Some(0)),
        9 => run_dir_nest(fc).map(Some),
        10 => run_dir_nested(fc).map(|()| Some(0)),
        11 => run_dir_prefix(fc).map(|()| Some(0)),
        12 => run_live_repair(fc).map(|()| Some(0)),
        _ => Err(ct_err("unknown f1_dir test id")),
    }
}
pub(super) fn run_dir_edit(fc: &HostCallInfo) -> CtResult<u64> {
    let idx = open_index(fc_oid(fc, 0)?, PG_ROW_EXCLUSIVE_LOCK, None)?;
    let op_s = fc_text(fc, 1)?;
    let pos = fc_i32(fc, 2)?;
    let n = fc_i32(fc, 3)?;
    let cur = Directory::read(&idx)?;
    let cur_nsegs = cur.header().nsegs;
    drop(cur);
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
        return Err(ct_err(&format!("directory edit {op_s} {pos} {n} does not fit {cur_nsegs} entries")));
    }
    let Some(code) = op_code else {
        return Err(ct_err(&format!("unknown directory edit \"{op_s}\"")));
    };
    let mut arg = DirEditArg { op: code, pos, n, first_gen: 0, nnew: 0, ord: ptr::null() };
    maint_lock(&idx, false)?;
    let res = if code == 255 {
        let chg = CSiftDirChange { chain_below: pos as u32, extra: INVALID_BUFFER, ..CSiftDirChange::default() };
        try_dir_update(&idx, &chg)
    } else {
        let chg = CSiftDirChange {
            fn_cb: Some(edit_entries_cb),
            arg: core::ptr::NonNull::new(ptr::from_mut(&mut arg).cast()),
            nadd: n,
            extra: INVALID_BUFFER,
            ..CSiftDirChange::default()
        };
        try_dir_update(&idx, &chg)
    };
    maint_unlock(&idx, false);
    idx.close()?;
    res?;
    Ok(arg.first_gen)
}
pub(super) fn run_dir_list(fc: &HostCallInfo) -> CtResult<()> {
    let idx = open_index(fc_oid(fc, 0)?, PG_ACCESS_SHARE_LOCK, None)?;
    srf_init(fc)?;
    let snap = Directory::read(&idx)?;
    let segs = snap.segments();
    for (i, s) in segs.iter().enumerate() {
        let v = [i as u64, s.generation, s.ndocs];
        let n = [false; 3];
        srf_put(fc, &v, &n)?;
    }
    drop(snap);
    idx.close()
}
pub(super) fn run_dir_info(fc: &HostCallInfo) -> CtResult<u64> {
    unsafe {
        let idx = open_index(fc_oid(fc, 0)?, PG_ACCESS_SHARE_LOCK, None)?;
        let snap = Directory::read(&idx)?;
        let s = snap.header();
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
        drop(snap);
        idx.close()?;
        tuple_row(fc, &vals, &nulls)
    }
}
pub(super) fn run_dir_read_stale(fc: &HostCallInfo) -> CtResult<()> {
    unsafe {
        let idx = open_index(fc_oid(fc, 0)?, PG_ACCESS_SHARE_LOCK, None)?;
        let snap = Directory::read(&idx)?;
        let s = snap.header();
        if s.nchain == 0 {
            let name = rel_name_string(&idx);
            drop(snap);
            return Err(ct_err(&format!("sift test: the directory of \"{name}\" is not chained")));
        }
        let (root, ver) = (*s.chain, u64::from(s.version) + 1);
        drop(snap);
        read_directory_chain(&idx, root, ver, None).map(|_| ())
    }
}
pub(super) fn run_dir_parts(fc: &HostCallInfo) -> CtResult<()> {
    let idx = open_index(fc_oid(fc, 0)?, PG_ACCESS_SHARE_LOCK, None)?;
    let dp = dir_parts_srf_rs(fc, &idx)?;
    for &p in dp.parts() {
        let g = dp.seg_gen(p.first);
        srf_put(fc, &[u64::from(p.first), u64::from(p.n), p.lineage, g], &[false; 4])?;
    }
    idx.close()
}
pub(super) fn run_dir_blocks(fc: &HostCallInfo) -> CtResult<()> {
    unsafe {
        let idx = open_index(fc_oid(fc, 0)?, PG_ACCESS_SHARE_LOCK, None)?;
        let snap = Directory::read(&idx)?;
        srf_init(fc)?;
        let s = snap.header();
        for (i, &blk) in (sift_pg_base::guard::opt_slice(s.chain, s.nchain.max(0) as usize)).iter().enumerate() {
            srf_put(fc, &[i as u64, u64::from(blk)], &[false; 2])?;
        }
        drop(snap);
        idx.close()
    }
}
pub(super) fn run_dir_part_bounds(fc: &HostCallInfo) -> CtResult<()> {
    unsafe {
        let idx = open_index(fc_oid(fc, 0)?, PG_ACCESS_SHARE_LOCK, None)?;
        let dp = dir_parts_srf_rs(fc, &idx)?;
        for &p in dp.parts() {
            let want = part_key(dp.seg_gen(p.first));
            let mut b: SiftBound = FromZeros::new_zeroed();
            let stored = sift_bound_unpack(p.lo.as_ptr(), &mut b);
            let got = sift_colk_bound_unpack(&TWO_LEAVES, &b);
            let bytes = sift_colk_bound_pack(&TWO_LEAVES, &want).pack_bytes();
            let first_leaf = sift_colk_bound_pack(&ONE_LEAF, &want);
            let lowest = sift_colk_bound_unpack(&TWO_LEAVES, &first_leaf);
            let ok_exact = stored && got.k == want.k && got.nul == want.nul && bytes == p.lo;
            let ok_low = lowest.k[0] == want.k[0] && lowest.k[1] == i64::MIN && !lowest.nul[0] && !lowest.nul[1];
            srf_put(fc, &[u64::from(p.first), u64::from(ok_exact), u64::from(ok_low), u64::from(stored)], &[false; 4])?;
        }
        idx.close()
    }
}
pub(super) fn run_dir_nest(fc: &HostCallInfo) -> CtResult<u64> {
    let idx = open_index(fc_oid(fc, 0)?, PG_ROW_EXCLUSIVE_LOCK, None)?;
    let ord = fc_array_slice::<i64>(fc, 3)?;
    let mut arg = DirEditArg {
        op: 8,
        pos: fc_i32(fc, 1)?,
        n: fc_i32(fc, 2)?,
        first_gen: 0,
        nnew: ord.len() as i32,
        ord: ord.as_ptr(),
    };
    maint_lock(&idx, false)?;
    let chg = CSiftDirChange {
        fn_cb: Some(edit_entries_cb),
        arg: core::ptr::NonNull::new(ptr::from_mut(&mut arg).cast()),
        nadd: arg.nnew,
        extra: INVALID_BUFFER,
        ..CSiftDirChange::default()
    };
    let res = try_dir_update(&idx, &chg);
    maint_unlock(&idx, false);
    idx.close()?;
    res?;
    Ok(arg.first_gen)
}
pub(super) fn run_dir_nested(fc: &HostCallInfo) -> CtResult<()> {
    let idx = open_index(fc_oid(fc, 0)?, PG_ACCESS_SHARE_LOCK, None)?;
    let dp = dir_parts_srf_rs(fc, &idx)?;
    for (i, &p) in dp.parts().iter().enumerate() {
        let mut b: SiftBound = FromZeros::new_zeroed();
        if !unsafe { sift_bound_unpack(p.lo.as_ptr(), &mut b) } {
            return Err(ct_err(&format!("the bound of partition {i} is no bound")));
        }
        srf_put(fc, &[u64::from(p.first), u64::from(p.n), bound_ordinal(&b) as u64], &[false; 3])?;
    }
    idx.close()
}
pub(super) fn run_dir_prefix(fc: &HostCallInfo) -> CtResult<()> {
    unsafe {
        let idx = open_index(fc_oid(fc, 0)?, PG_ACCESS_SHARE_LOCK, None)?;
        let digits = fc_array_slice::<i32>(fc, 1)?;
        let tid = fc_i64(fc, 2)?;
        let snap = Directory::read(&idx)?;
        let mut prefix: SiftBound = FromZeros::new_zeroed();
        let mut kr = SiftKeyRange::default();
        {
            sift_bound_clear(&mut prefix);
            for &d in digits {
                prefix.push_key_i64(i64::from(d - 8), 0);
            }
            if tid >= 0 {
                sift_bound_push_tid(&mut prefix, tid as u64);
            }
            sift_prefix_range(&prefix, 3, &mut kr.keys);
        }
        srf_init(fc)?;
        let s = snap.header();
        let read = if s.nchain > 0 {
            Some(read_directory_chain(&idx, *s.chain, u64::from(s.version), Some(&kr)))
        } else {
            None
        };
        drop(snap);
        if let Some(chain) = read.transpose()? {
            for entry in &chain.segs {
                srf_put(fc, &[entry.generation, chain.blocks.len() as u64], &[false; 2])?;
            }
        }
        idx.close()
    }
}
pub(super) fn run_dir_check(fc: &HostCallInfo) -> CtResult<u64> {
    unsafe {
        let idx = open_index(fc_oid(fc, 0)?, PG_ACCESS_SHARE_LOCK, None)?;
        let snap = Directory::read(&idx)?;
        let s = snap.header();
        let hwm = s.meta_u32(52);
        let nchain = s.nchain;
        let mut set = HashSet::new();
        for &blk in sift_pg_base::guard::opt_slice(s.chain, nchain.max(0) as usize) {
            if blk < FIRST_DATA_BLKNO || blk >= hwm {
                drop(snap);
                return Err(ct_err(&format!("directory chain block {blk} lies outside [{FIRST_DATA_BLKNO}, {hwm})")));
            }
            if !set.insert(blk) {
                drop(snap);
                return Err(ct_err(&format!("directory chain block {blk} appears twice")));
            }
        }
        drop(snap);
        let res = freelist_walk_rs(&idx, |blk, exts| {
            if set.contains(&blk) {
                return Err(ct_err(&format!("free list page {blk} is a block of the directory chain")));
            }
            for e in exts {
                for b in e.start..e.start + e.nblocks {
                    if set.contains(&b) {
                        return Err(ct_err(&format!("block {b} of the directory chain is free")));
                    }
                }
            }
            Ok(true)
        });
        idx.close()?;
        res?;
        Ok(nchain as u64)
    }
}
