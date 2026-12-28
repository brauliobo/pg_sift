use crate::c::{sift_host_check_interrupts, sift_host_free};
use crate::host::sift_pin_cache_unpin;
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::part_manifest::sift_pg_w6b_index_open_share;
use crate::scope::store::pg::phase_stats::{
    sift_pg_w4_index_close_nolock, sift_pg_w5a_snap_is_mvcc,
};
use crate::scope::store::pg::probe::*;
use crate::scope::store::spool::ScopeSpool;
use crate::scope::store::twohop_rt::CMemberRead;
use crate::shared::SiftCachePin;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
pub(crate) unsafe fn ixscan_key_code(
    typid: u32,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    datum: u64,
    err: &mut SiftErrBuf,
) -> Result<i64, SiftStatus> {
    let mut a_i0: i64 = 0;
    crate::check_status(unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_scope_key_code(
            km,
            u64::from(typid),
            datum,
            &raw mut a_i0,
            err,
        )
    })?;
    Ok(a_i0)
}
pub(crate) unsafe fn ixscan_next_checked(
    scan: *mut sift_abi::HostIndexScan,
    err: &mut SiftErrBuf,
) -> Result<Option<(u64, bool, u64, bool)>, SiftStatus> {
    let row = unsafe { ixscan_next_row(scan, err) }?;
    if row.is_some() {
        crate::check_status(unsafe { sift_host_check_interrupts(err) })?;
    }
    Ok(row)
}
pub(crate) unsafe fn ixscan_next_row(
    scan: *mut sift_abi::HostIndexScan,
    err: &mut SiftErrBuf,
) -> Result<Option<(u64, bool, u64, bool)>, SiftStatus> {
    let mut a_u1: u64 = 0;
    let mut a_u2: u64 = 0;
    let mut a_u3: u64 = 0;
    let mut a_u4: u64 = 0;
    crate::check_status(unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_ixscan_next(
            scan.cast(),
            &raw mut a_u1,
            &raw mut a_u2,
            &raw mut a_u3,
            &raw mut a_u4,
            err,
        )
    })?;
    if a_u1 == 0 {
        Ok(None)
    } else {
        Ok(Some((a_u2, (a_u4 & 1) != 0, a_u3, (a_u4 & 2) != 0)))
    }
}
pub(crate) unsafe fn keymap_hold_opt(
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    hold: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    if km.is_null() {
        return SiftStatus::Ok;
    }
    unsafe {
        host_try_copy(err, || {
            if hold {
                crate::host::sift_keymap_hold(km);
            } else {
                crate::host::sift_keymap_release(km);
            }
        })
    }
}
impl ProberState {
    pub(crate) unsafe fn init(
        rel: *mut HostRel,
        ix: *mut sift_abi::HostRel,
        a_att: i16,
        b_att: i16,
        ma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
        mb: *mut sift_pg_base::abi::engine::CSiftKeyMap,
        snap: *mut HostSnap,
        err: *mut SiftErrBuf,
    ) -> Result<Self, SiftStatus> {
        unsafe {
            let a = rel_attr_meta(rel, a_att);
            let b = rel_attr_meta(rel, b_att);
            let mut ser = false;
            let mut mvcc = false;
            let mut hm = false;
            let mut ep = 0u64;
            let mut bo = 0u32;
            let mut so = 0u32;
            let mut inv = 0u64;
            let mut cid = 0u32;
            let mut scid = 0u32;
            crate::scope::store::pg::phase_stats::sift_pg_readiness_env(
                crate::scope::store::pg::phase_stats::SiftPgReadinessEnvArgs {
                    base: rel.cast(),
                    sum: ptr::null_mut(),
                    snap,
                    ser: &mut ser,
                    mvcc: &mut mvcc,
                    hm: &mut hm,
                    ep: &mut ep,
                    bo: &mut bo,
                    so: &mut so,
                    inv: &mut inv,
                    cid: &mut cid,
                    scid: &mut scid,
                },
            );
            let mut pr = Self {
                scan: [0u64; 10],
                rel,
                ix: ix.cast(),
                snap,
                a,
                b,
                ma,
                mb,
                cacheable: ma.is_null() && mb.is_null() && sift_pg_w5a_snap_is_mvcc(snap) && !ser,
                sk: [0u64; 9],
                collected: Vec::new(),
                visits: 0,
            };
            crate::check_status(crate::scope::store::pg::storage::sift_f2s_pg_ixscan_init2(
                1,
                i64::from(a.attnum),
                i64::from(b.attnum),
                pr.scan.as_mut_ptr().cast(),
                rel.cast(),
                ix,
                snap,
                err,
            ))?;
            let st2 = crate::scope::store::pg::storage::sift_f2s_pg_scope_key_eq_init(
                1,
                pr.sk.as_mut_ptr().cast(),
                u64::from(b.typid),
                u64::from(b.collation),
                0,
                err,
            );
            if st2 != SiftStatus::Ok {
                let _ = crate::scope::store::pg::storage::sift_f2s_pg_ixscan_end(
                    pr.scan.as_mut_ptr().cast(),
                    err,
                );
                return Err(st2);
            }
            crate::check_status(keymap_hold_opt(mb, true, &mut *err))?;
            let st4 = keymap_hold_opt(ma, true, &mut *err);
            if st4 != SiftStatus::Ok {
                let _ = keymap_hold_opt(mb, false, &mut *err);
                return Err(st4);
            }
            Ok(pr)
        }
    }
    pub(crate) unsafe fn end(&mut self, err: *mut SiftErrBuf) {
        let _ = unsafe { keymap_hold_opt(self.ma, false, &mut *err) };
        let _ = unsafe { keymap_hold_opt(self.mb, false, &mut *err) };
        let _ = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_ixscan_end(
                self.scan.as_mut_ptr().cast(),
                err,
            )
        };
    }
    pub(crate) unsafe fn probe_key<F>(
        &mut self,
        key: i64,
        mut sink: F,
        err: &mut SiftErrBuf,
    ) -> SiftStatus
    where
        F: FnMut(i64, i64, &mut SiftErrBuf) -> SiftStatus,
    {
        unsafe {
            if self.cacheable {
                let mut hit = ptr::null();
                let mut nhit = 0u32;
                let mut pin: *mut SiftCachePin = ptr::null_mut();
                let mut got = false;
                crate::try_status!(host_try_copy(err, || {
                    got = crate::scope::store::cow::api::sift_f2s_probe_cache_get(
                        crate::scope::store::cow::api::SiftF2sProbeCacheGetArgs {
                            rel: self.rel,
                            ix: self.ix.cast(),
                            a_att: self.a.attnum,
                            b_att: self.b.attnum,
                            key,
                            snap: self.snap,
                            vals: &mut hit,
                            n: &mut nhit,
                            pin: (&raw mut pin).cast(),
                        },
                    );
                }));
                if got {
                    for i in 0..nhit as usize {
                        let st_s = sink(key, *hit.add(i), &mut *err);
                        if st_s != SiftStatus::Ok {
                            sift_pin_cache_unpin(pin);
                            return st_s;
                        }
                    }
                    self.visits += u64::from(nhit);
                    sift_pin_cache_unpin(pin);
                    return SiftStatus::Ok;
                }
            }
            let arg_d =
                sift_pg_base::try_status!(value, ixscan_key_datum(self.b.typid, self.mb, key, err));
            let _ = crate::scope::store::pg::storage::sift_f2s_pg_probe_key(
                self.sk.as_mut_ptr().cast(),
                arg_d,
                err,
            );
            let st_r = crate::scope::store::pg::storage::sift_f2s_pg_ixscan_rescan(
                self.scan.as_mut_ptr().cast(),
                self.sk.as_mut_ptr().cast(),
                err,
            );
            if st_r != SiftStatus::Ok {
                if !self.b.byval && arg_d != 0 {
                    sift_host_free(core::ptr::with_exposed_provenance_mut::<u8>(arg_d as usize));
                }
                return st_r;
            }
            let mut cache_this = self.cacheable;
            self.collected.clear();
            loop {
                let row = match ixscan_next_row(self.scan.as_mut_ptr().cast(), err) {
                    Ok(Some(r)) => r,
                    Ok(None) => break,
                    Err(st) => {
                        if !self.b.byval && arg_d != 0 {
                            sift_host_free(core::ptr::with_exposed_provenance_mut::<u8>(
                                arg_d as usize,
                            ));
                        }
                        return st;
                    }
                };
                let st_i = sift_host_check_interrupts(err);
                if st_i != SiftStatus::Ok {
                    if !self.b.byval && arg_d != 0 {
                        sift_host_free(core::ptr::with_exposed_provenance_mut::<u8>(
                            arg_d as usize,
                        ));
                    }
                    return st_i;
                }
                self.visits += 1;
                let (x, nx, y, ny) = row;
                if nx || ny {
                    continue;
                }
                let cy = match ixscan_key_code(self.b.typid, self.mb, y, err) {
                    Ok(v) => v,
                    Err(st) => {
                        if !self.b.byval && arg_d != 0 {
                            sift_host_free(core::ptr::with_exposed_provenance_mut::<u8>(
                                arg_d as usize,
                            ));
                        }
                        return st;
                    }
                };
                if cy != key {
                    continue;
                }
                let code = match ixscan_key_code(self.a.typid, self.ma, x, err) {
                    Ok(v) => v,
                    Err(st) => {
                        if !self.b.byval && arg_d != 0 {
                            sift_host_free(core::ptr::with_exposed_provenance_mut::<u8>(
                                arg_d as usize,
                            ));
                        }
                        return st;
                    }
                };
                let st_s = sink(key, code, &mut *err);
                if st_s != SiftStatus::Ok {
                    if !self.b.byval && arg_d != 0 {
                        sift_host_free(core::ptr::with_exposed_provenance_mut::<u8>(
                            arg_d as usize,
                        ));
                    }
                    return st_s;
                }
                cache_this &= self.collected.len() < 65_536;
                if cache_this {
                    self.collected.push(code);
                }
            }
            if cache_this {
                let ptr_c = self.collected.as_ptr();
                let len_c = self.collected.len() as u32;
                let st_p = host_try_copy(err, || {
                    crate::scope::store::over::probe_cache::sift_f2s_probe_cache_put(
                        crate::scope::store::over::probe_cache::SiftF2sProbeCachePutArgs {
                            rel: self.rel,
                            ix: self.ix.cast(),
                            a_att: self.a.attnum,
                            b_att: self.b.attnum,
                            key,
                            snap: self.snap,
                            vals: ptr_c,
                            n: len_c,
                        },
                    );
                });
                if st_p != SiftStatus::Ok {
                    if !self.b.byval && arg_d != 0 {
                        sift_host_free(core::ptr::with_exposed_provenance_mut::<u8>(
                            arg_d as usize,
                        ));
                    }
                    return st_p;
                }
            }
            if !self.b.byval && arg_d != 0 {
                sift_host_free(core::ptr::with_exposed_provenance_mut::<u8>(arg_d as usize));
            }
            SiftStatus::Ok
        }
    }
}
#[inline]
pub(crate) unsafe fn filter_allows(filter: *const i64, nfilter: u32, code: i64) -> bool {
    if filter.is_null() {
        return true;
    }
    let slice = unsafe { core::slice::from_raw_parts(filter, nfilter as usize) };
    slice.binary_search(&code).is_ok()
}
/* ---- Scan Pairs / Probe Keys / Probe Via / Journal Probe / Ed One Hop ---- */
pub(crate) struct SiftPgW5bScanPairsArgs<'a0, 'a1> {
    pub(crate) btree: u32,
    pub(crate) rel: *mut HostRel,
    pub(crate) a_att: i16,
    pub(crate) ma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) b_att: i16,
    pub(crate) mb: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) snap: *mut HostSnap,
    pub(crate) out: *mut ScopeSpool,
    pub(crate) read: *mut CMemberRead,
    pub(crate) out_io: &'a0 mut *mut ScopeSpool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_w5b_scan_pairs(
    SiftPgW5bScanPairsArgs {
        btree,
        rel,
        a_att,
        ma,
        b_att,
        mb,
        snap,
        mut out,
        read,
        out_io,
        err,
    }: SiftPgW5bScanPairsArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let mut ix = ptr::null_mut();
        let st = sift_pg_w6b_index_open_share(btree, &mut ix, err);
        sift_pg_base::try_status!(st);
        let ta = rel_attr_meta(rel, a_att).typid;
        let tb = rel_attr_meta(rel, b_att).typid;
        let mut ka_p1 = core::ptr::null_mut();
        let _ =
            crate::scope::store::pg::reads::sift_f2s_pg_rel_indkey_find(ix.cast(), &raw mut ka_p1);
        let ind0 = *ka_p1.cast::<i16>();
        let indopt0 = crate::scope::store::pg::reads::sift_f2s_pg_w5b_scan_pairs(0, ix.cast());
        if out.is_null() && (ind0 != a_att || (indopt0 & 1) != 0) {
            let st_sp = host_try_copy(err, || {
                out = crate::scope::store::cow::api::sift_scope_spool_new(
                    (&raw mut (*read).mem).cast(),
                    0, // SIFT_RUN_READ
                );
            });
            if st_sp != SiftStatus::Ok {
                sift_pg_w4_index_close_nolock(ix);
                return st_sp;
            }
        }
        let st_h1 = keymap_hold_opt(ma, true, err);
        if st_h1 != SiftStatus::Ok {
            sift_pg_w4_index_close_nolock(ix);
            return st_h1;
        }
        let st_h2 = keymap_hold_opt(mb, true, err);
        if st_h2 != SiftStatus::Ok {
            let _ = keymap_hold_opt(ma, false, err);
            sift_pg_w4_index_close_nolock(ix);
            return st_h2;
        }
        let mut scan = [0u64; 10];
        let mut ret_st = crate::scope::store::pg::storage::sift_f2s_pg_ixscan_init2(
            0,
            i64::from(a_att),
            i64::from(b_att),
            scan.as_mut_ptr().cast(),
            rel.cast(),
            ix.cast(),
            snap,
            err,
        );
        if ret_st == SiftStatus::Ok {
            ret_st = crate::scope::store::pg::storage::sift_f2s_pg_ixscan_rescan(
                scan.as_mut_ptr().cast(),
                core::ptr::null_mut(),
                err,
            );
        }
        #[cfg(feature = "testing")]
        let mut visits = 0u64;
        while ret_st == SiftStatus::Ok {
            let row = match ixscan_next_checked(scan.as_mut_ptr().cast(), err) {
                Ok(Some(r)) => r,
                Ok(None) => break,
                Err(st) => {
                    ret_st = st;
                    break;
                }
            };
            #[cfg(feature = "testing")]
            {
                visits += 1;
            }
            let (x, na, y, nb) = row;
            if na || nb {
                continue;
            }
            let code_b = match ixscan_key_code(tb, mb, y, err) {
                Ok(v) => v,
                Err(st) => {
                    ret_st = st;
                    break;
                }
            };
            let mut matched: *const i64 = ptr::null();
            if !read.is_null() {
                matched =
                    crate::scope::store::impact_members::sift_f2s_selected_key(read.cast(), code_b);
                if matched.is_null() {
                    continue;
                }
            }
            let code_a = match ixscan_key_code(ta, ma, x, err) {
                Ok(v) => v,
                Err(st) => {
                    ret_st = st;
                    break;
                }
            };
            if !out.is_null() {
                ret_st = host_try_copy(err, || {
                    crate::scope::store::cow::api::sift_scope_spool_put(out, code_a, code_b);
                });
            } else {
                let mut cont = true;
                ret_st = host_try_copy(err, || {
                    cont = crate::scope::store::io_api::sift_f2s_member_add(
                        read.cast(),
                        code_a,
                        matched,
                    );
                });
                if ret_st == SiftStatus::Ok && !cont {
                    break;
                }
            }
        }
        let _ = keymap_hold_opt(mb, false, err);
        let _ = keymap_hold_opt(ma, false, err);
        if ret_st == SiftStatus::Ok && !read.is_null() {
            let mut ma_u_u1: u64 = 0;
            let _ = crate::scope::store::pg::access::sift_f2s_pg_mem_used_fuse_par_merge_worker(
                (&raw mut (*read).mem).cast(),
                &raw mut ma_u_u1,
                err,
            );
        }
        let _ =
            crate::scope::store::pg::storage::sift_f2s_pg_ixscan_end(scan.as_mut_ptr().cast(), err);
        sift_pg_w4_index_close_nolock(ix);
        #[cfg(feature = "testing")]
        crate::scope::store::pg_leaf::debug1_str(&format!("scope pair source: visits={visits}"));
        *out_io = out;
        ret_st
    }
}
pub(crate) struct SiftPgW5bProbeKeysArgs<'a0, 'a1> {
    pub(crate) rel: *mut HostRel,
    pub(crate) ix: *mut c_void,
    pub(crate) a_att: i16,
    pub(crate) b_att: i16,
    pub(crate) ma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) mb: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) snap: *mut HostSnap,
    pub(crate) keys: *const i64,
    pub(crate) nkeys: u32,
    pub(crate) pairs: *mut ScopeSpool,
    pub(crate) filter: *const i64,
    pub(crate) nfilter: u32,
    pub(crate) reverse: bool,
    pub(crate) mem: *mut u8,
    pub(crate) batch: bool,
    pub(crate) visits_out: &'a0 mut u64,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_w5b_probe_keys(
    SiftPgW5bProbeKeysArgs {
        rel,
        ix,
        a_att,
        b_att,
        ma,
        mb,
        snap,
        keys,
        nkeys,
        pairs,
        filter,
        nfilter,
        reverse,
        mem,
        batch,
        visits_out,
        err,
    }: SiftPgW5bProbeKeysArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let mut pr = sift_pg_base::try_status!(
            value,
            ProberState::init(rel, ix.cast(), a_att, b_att, ma, mb, snap, err)
        );
        let mut st = SiftStatus::Ok;
        if batch && nkeys > 1 {
            let mut vals = [0usize; 512];
            let mut sk = pr.sk;
            let mut off = 0u32;
            while off < nkeys && st == SiftStatus::Ok {
                let cnt = (nkeys - off).min(512) as usize;
                let mut built = 0usize;
                for i in 0..cnt {
                    match ixscan_key_datum(pr.b.typid, pr.mb, *keys.add(off as usize + i), err) {
                        Ok(d) => {
                            vals[i] = d as usize;
                            built += 1;
                        }
                        Err(e) => {
                            st = e;
                            break;
                        }
                    }
                }
                let mut arr: *mut c_void = ptr::null_mut();
                if st == SiftStatus::Ok {
                    let mut aa_p2 = core::ptr::null_mut();
                    st = crate::scope::store::pg::storage::sift_f2s_pg_construct_array(
                        built as i64,
                        i64::from(pr.b.len),
                        i64::from(pr.b.align),
                        sk.as_mut_ptr().cast(),
                        vals.as_mut_ptr().cast(),
                        u64::from(pr.b.typid),
                        u64::from(pr.b.byval),
                        &raw mut aa_p2,
                        err,
                    );
                    arr = aa_p2.cast();
                }
                if st == SiftStatus::Ok {
                    st = crate::scope::store::pg::storage::sift_f2s_pg_ixscan_rescan(
                        pr.scan.as_mut_ptr().cast(),
                        sk.as_mut_ptr().cast(),
                        err,
                    );
                }
                while st == SiftStatus::Ok {
                    let row = match ixscan_next_row(pr.scan.as_mut_ptr().cast(), err) {
                        Ok(Some(r)) => r,
                        Ok(None) => break,
                        Err(e) => {
                            st = e;
                            break;
                        }
                    };
                    st = sift_host_check_interrupts(err);
                    if st != SiftStatus::Ok {
                        break;
                    }
                    pr.visits += 1;
                    let (x, na, y, nb) = row;
                    if !na && !nb {
                        let key = match ixscan_key_code(pr.b.typid, pr.mb, y, err) {
                            Ok(v) => v,
                            Err(e) => {
                                st = e;
                                break;
                            }
                        };
                        let code = match ixscan_key_code(pr.a.typid, pr.ma, x, err) {
                            Ok(v) => v,
                            Err(e) => {
                                st = e;
                                break;
                            }
                        };
                        if filter_allows(filter, nfilter, code) {
                            let (k0, k1) = if reverse { (key, code) } else { (code, key) };
                            st = host_try_copy(err, || {
                                crate::scope::store::cow::api::sift_scope_spool_put(pairs, k0, k1);
                            });
                        }
                    }
                }
                sift_pg_base::guard::free_opt(arr);
                if !pr.b.byval {
                    for &v in &vals[..built] {
                        if v != 0 {
                            sift_host_free(v as *mut u8);
                        }
                    }
                }
                off += cnt as u32;
            }
        } else {
            for &key in sift_pg_base::guard::opt_slice(keys, nkeys as usize) {
                st = pr.probe_key(
                    key,
                    |ky, code, eb| {
                        if filter_allows(filter, nfilter, code) {
                            let (k0, k1) = if reverse { (ky, code) } else { (code, ky) };
                            host_try_copy(eb, || {
                                crate::scope::store::cow::api::sift_scope_spool_put(pairs, k0, k1);
                            })
                        } else {
                            SiftStatus::Ok
                        }
                    },
                    err,
                );
                if st != SiftStatus::Ok {
                    break;
                }
            }
        }
        if st == SiftStatus::Ok && !mem.is_null() {
            let mut ma_u_u1: u64 = 0;
            let _ = crate::scope::store::pg::access::sift_f2s_pg_mem_used_fuse_par_merge_worker(
                mem.cast(),
                &raw mut ma_u_u1,
                err,
            );
        }
        pr.end(err);
        *visits_out = pr.visits;
        st
    }
}
