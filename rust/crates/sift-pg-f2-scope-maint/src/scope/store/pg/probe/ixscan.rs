use crate::c::sift_host_free;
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
use sift_abi::{HostRel, HostSnap, SiftErrBuf};
#[inline]
pub(crate) unsafe fn ixscan_key_code(
    typid: u32,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    datum: u64,
) -> Result<i64, sift_host::SiftError> {
    let mut a_i0: i64 = 0;
    sift_pg_base::guard::call_host(|err| unsafe {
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
#[inline]
pub(crate) unsafe fn ixscan_next_checked(
    scan: *mut sift_abi::HostIndexScan,
) -> Result<Option<(u64, bool, u64, bool)>, sift_host::SiftError> {
    let row = unsafe { ixscan_next_row(scan)? };
    if row.is_some() {
        sift_pg_base::pg::error::check_interrupts()?;
    }
    Ok(row)
}
pub(crate) unsafe fn ixscan_next_row(
    scan: *mut sift_abi::HostIndexScan,
) -> Result<Option<(u64, bool, u64, bool)>, sift_host::SiftError> {
    let mut a_u1: u64 = 0;
    let mut a_u2: u64 = 0;
    let mut a_u3: u64 = 0;
    let mut a_u4: u64 = 0;
    sift_pg_base::guard::call_host(|err| unsafe {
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
#[inline]
pub(crate) unsafe fn keymap_hold_opt(
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    hold: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if km.is_null() {
            return Ok(());
        }

        crate::scope::store::pg::pg_try_copy(|| {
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
    ) -> Result<Self, sift_host::SiftError> {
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
                rel.cast(),
                ptr::null_mut(),
                snap,
                &mut ser,
                &mut mvcc,
                &mut hm,
                &mut ep,
                &mut bo,
                &mut so,
                &mut inv,
                &mut cid,
                &mut scid,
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
            sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::storage::sift_f2s_pg_ixscan_init2(
                    1,
                    i64::from(a.attnum),
                    i64::from(b.attnum),
                    pr.scan.as_mut_ptr().cast(),
                    rel.cast(),
                    ix,
                    snap,
                    err,
                )
            })?;
            if let Err(e) = sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::storage::sift_f2s_pg_scope_key_eq_init(
                    1,
                    pr.sk.as_mut_ptr().cast(),
                    u64::from(b.typid),
                    u64::from(b.collation),
                    0,
                    err,
                )
            }) {
                let mut ign = SiftErrBuf::default();
                let _ = crate::scope::store::pg::storage::sift_f2s_pg_ixscan_end(
                    pr.scan.as_mut_ptr().cast(),
                    &mut ign,
                );
                return Err(e);
            }
            keymap_hold_opt(mb, true)?;
            if let Err(e) = keymap_hold_opt(ma, true) {
                let _ = keymap_hold_opt(mb, false);
                return Err(e);
            }
            Ok(pr)
        }
    }
    pub(crate) unsafe fn end(&mut self) {
        let _ = unsafe { keymap_hold_opt(self.ma, false) };
        let _ = unsafe { keymap_hold_opt(self.mb, false) };
        let mut ign = SiftErrBuf::default();
        let _ = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_ixscan_end(
                self.scan.as_mut_ptr().cast(),
                &mut ign,
            )
        };
    }
    pub(crate) unsafe fn probe_key<F>(
        &mut self,
        key: i64,
        mut sink: F,
    ) -> Result<(), sift_host::SiftError>
    where
        F: FnMut(i64, i64) -> Result<(), sift_host::SiftError>,
    {
        unsafe {
            if self.cacheable {
                let mut hit = ptr::null();
                let mut nhit = 0u32;
                let mut pin: *mut SiftCachePin = ptr::null_mut();
                let mut got = false;
                sift_pg_base::guard::call_host(|err| {
                    host_try_copy(err, || {
                        got = crate::scope::store::cow::api::sift_f2s_probe_cache_get(
                            self.rel,
                            self.ix.cast(),
                            self.a.attnum,
                            self.b.attnum,
                            key,
                            self.snap,
                            &mut hit,
                            &mut nhit,
                            (&raw mut pin).cast(),
                        );
                    })
                })?;
                if got {
                    for i in 0..nhit as usize {
                        if let Err(e) = sink(key, *hit.add(i)) {
                            sift_pin_cache_unpin(pin);
                            return Err(e);
                        }
                    }
                    self.visits += u64::from(nhit);
                    sift_pin_cache_unpin(pin);
                    return Ok(());
                }
            }
            let arg_d = ixscan_key_datum(self.b.typid, self.mb, key)?;
            let res: Result<(), sift_host::SiftError> = (|| {
                let mut ign = SiftErrBuf::default();
                let _ = crate::scope::store::pg::storage::sift_f2s_pg_probe_key(
                    self.sk.as_mut_ptr().cast(),
                    arg_d,
                    &mut ign,
                );
                sift_pg_base::guard::call_host(|err| {
                    crate::scope::store::pg::storage::sift_f2s_pg_ixscan_rescan(
                        self.scan.as_mut_ptr().cast(),
                        self.sk.as_mut_ptr().cast(),
                        err,
                    )
                })?;
                let mut cache_this = self.cacheable;
                self.collected.clear();
                while let Some((x, nx, y, ny)) = ixscan_next_row(self.scan.as_mut_ptr().cast())? {
                    sift_pg_base::pg::error::check_interrupts()?;
                    self.visits += 1;
                    if nx || ny {
                        continue;
                    }
                    let cy = ixscan_key_code(self.b.typid, self.mb, y)?;
                    if cy != key {
                        continue;
                    }
                    let code = ixscan_key_code(self.a.typid, self.ma, x)?;
                    sink(key, code)?;
                    cache_this &= self.collected.len() < 65_536;
                    if cache_this {
                        self.collected.push(code);
                    }
                }
                if cache_this {
                    let ptr_c = self.collected.as_ptr();
                    let len_c = self.collected.len() as u32;
                    sift_pg_base::guard::call_host(|err| {
                        host_try_copy(err, || {
                            crate::scope::store::over::probe_cache::sift_f2s_probe_cache_put(
                                self.rel,
                                self.ix.cast(),
                                self.a.attnum,
                                self.b.attnum,
                                key,
                                self.snap,
                                ptr_c,
                                len_c,
                            );
                        })
                    })?;
                }
                Ok(())
            })();
            if !self.b.byval && arg_d != 0 {
                sift_host_free(core::ptr::with_exposed_provenance_mut::<u8>(arg_d as usize));
            }
            res
        }
    }
}
#[inline]
pub(crate) unsafe fn filter_allows(filter: *const i64, nfilter: u32, code: i64) -> bool {
    unsafe {
        if filter.is_null() {
            return true;
        }
        let slice = sift_pg_base::guard::opt_slice(filter, nfilter as usize);
        slice.binary_search(&code).is_ok()
    }
}
/* ---- Scan Pairs / Probe Keys / Probe Via / Journal Probe / Ed One Hop ---- */
pub(crate) unsafe fn sift_pg_w5b_scan_pairs(
    btree: u32,
    rel: *mut HostRel,
    a_att: i16,
    ma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    b_att: i16,
    mb: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: *mut HostSnap,
    mut out: *mut ScopeSpool,
    read: *mut CMemberRead,
    out_io: &mut *mut ScopeSpool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut ix = ptr::null_mut();
        sift_pg_w6b_index_open_share(btree, &mut ix)?;
        let ta = rel_attr_meta(rel, a_att).typid;
        let tb = rel_attr_meta(rel, b_att).typid;
        let mut ka_p1 = core::ptr::null_mut();
        let _ =
            crate::scope::store::pg::reads::sift_f2s_pg_rel_indkey_find(ix.cast(), &raw mut ka_p1);
        let ind0 = if ka_p1.is_null() {
            0
        } else {
            core::ptr::read_unaligned(ka_p1.cast::<i16>())
        };
        let indopt0 = i64::from(*sift_pg_sys::pg_relation_indoption(ix.cast())) as u64;
        if out.is_null() && (ind0 != a_att || (indopt0 & 1) != 0) {
            if let Err(e) = sift_pg_base::guard::call_host(|err| {
                host_try_copy(err, || {
                    out = crate::scope::store::cow::api::sift_scope_spool_new(
                        (&raw mut (*read).mem).cast(),
                        0, // SIFT_RUN_READ
                    );
                })
            }) {
                sift_pg_w4_index_close_nolock(ix);
                return Err(e);
            }
        }
        if let Err(e) = keymap_hold_opt(ma, true) {
            sift_pg_w4_index_close_nolock(ix);
            return Err(e);
        }
        if let Err(e) = keymap_hold_opt(mb, true) {
            let _ = keymap_hold_opt(ma, false);
            sift_pg_w4_index_close_nolock(ix);
            return Err(e);
        }
        let mut scan = [0u64; 10];
        #[cfg(feature = "testing")]
        let mut visits = 0u64;
        let res: Result<(), sift_host::SiftError> = (|| {
            sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::storage::sift_f2s_pg_ixscan_init2(
                    0,
                    i64::from(a_att),
                    i64::from(b_att),
                    scan.as_mut_ptr().cast(),
                    rel.cast(),
                    ix.cast(),
                    snap,
                    err,
                )
            })?;
            sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::storage::sift_f2s_pg_ixscan_rescan(
                    scan.as_mut_ptr().cast(),
                    core::ptr::null_mut(),
                    err,
                )
            })?;
            while let Some((x, na, y, nb)) = ixscan_next_checked(scan.as_mut_ptr().cast())? {
                #[cfg(feature = "testing")]
                {
                    visits += 1;
                }
                if na || nb {
                    continue;
                }
                let code_b = ixscan_key_code(tb, mb, y)?;
                let mut matched: *const i64 = ptr::null();
                if !read.is_null() {
                    matched = crate::scope::store::impact_members::sift_f2s_selected_key(
                        read.cast(),
                        code_b,
                    );
                    if matched.is_null() {
                        continue;
                    }
                }
                let code_a = ixscan_key_code(ta, ma, x)?;
                if !out.is_null() {
                    sift_pg_base::guard::call_host(|err| {
                        host_try_copy(err, || {
                            crate::scope::store::cow::api::sift_scope_spool_put(
                                out, code_a, code_b,
                            );
                        })
                    })?;
                } else {
                    let mut cont = true;
                    sift_pg_base::guard::call_host(|err| {
                        host_try_copy(err, || {
                            cont = crate::scope::store::io_api::sift_f2s_member_add(
                                read.cast(),
                                code_a,
                                matched,
                            );
                        })
                    })?;
                    if !cont {
                        break;
                    }
                }
            }
            Ok(())
        })();
        let _ = keymap_hold_opt(mb, false);
        let _ = keymap_hold_opt(ma, false);
        let mut ign = SiftErrBuf::default();
        if res.is_ok() && !read.is_null() {
            let mut ma_u_u1: u64 = 0;
            let _ = crate::scope::store::pg::access::sift_f2s_pg_mem_used_fuse_par_merge_worker(
                (&raw mut (*read).mem).cast(),
                &raw mut ma_u_u1,
                &mut ign,
            );
        }
        let _ = crate::scope::store::pg::storage::sift_f2s_pg_ixscan_end(
            scan.as_mut_ptr().cast(),
            &mut ign,
        );
        sift_pg_w4_index_close_nolock(ix);
        #[cfg(feature = "testing")]
        crate::scope::store::pg_leaf::debug1_str(&format!("scope pair source: visits={visits}"));
        *out_io = out;
        res
    }
}
pub(crate) unsafe fn sift_pg_w5b_probe_keys(
    rel: *mut HostRel,
    ix: *mut c_void,
    a_att: i16,
    b_att: i16,
    ma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    mb: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: *mut HostSnap,
    keys: *const i64,
    nkeys: u32,
    pairs: *mut ScopeSpool,
    filter: *const i64,
    nfilter: u32,
    reverse: bool,
    mem: *mut u8,
    batch: bool,
    visits_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut pr = ProberState::init(rel, ix.cast(), a_att, b_att, ma, mb, snap)?;
        let res: Result<(), sift_host::SiftError> = (|| {
            if batch && nkeys > 1 {
                let mut vals = [0usize; 512];
                let mut sk = pr.sk;
                let mut off = 0u32;
                while off < nkeys {
                    let cnt = (nkeys - off).min(512) as usize;
                    let mut built = 0usize;
                    let mut arr: *mut c_void = ptr::null_mut();
                    let batch_res: Result<(), sift_host::SiftError> = (|| {
                        for i in 0..cnt {
                            let d =
                                ixscan_key_datum(pr.b.typid, pr.mb, *keys.add(off as usize + i))?;
                            vals[i] = d as usize;
                            built += 1;
                        }
                        let mut aa_p2 = core::ptr::null_mut();
                        sift_pg_base::guard::call_host(|err| {
                            crate::scope::store::pg::storage::sift_f2s_pg_construct_array(
                                built as i64,
                                i64::from(pr.b.len),
                                i64::from(pr.b.align),
                                sk.as_mut_ptr().cast(),
                                vals.as_mut_ptr().cast(),
                                u64::from(pr.b.typid),
                                u64::from(pr.b.byval),
                                &raw mut aa_p2,
                                err,
                            )
                        })?;
                        arr = aa_p2.cast();
                        sift_pg_base::guard::call_host(|err| {
                            crate::scope::store::pg::storage::sift_f2s_pg_ixscan_rescan(
                                pr.scan.as_mut_ptr().cast(),
                                sk.as_mut_ptr().cast(),
                                err,
                            )
                        })?;
                        while let Some((x, na, y, nb)) =
                            ixscan_next_row(pr.scan.as_mut_ptr().cast())?
                        {
                            sift_pg_base::pg::error::check_interrupts()?;
                            pr.visits += 1;
                            if !na && !nb {
                                let key = ixscan_key_code(pr.b.typid, pr.mb, y)?;
                                let code = ixscan_key_code(pr.a.typid, pr.ma, x)?;
                                if filter_allows(filter, nfilter, code) {
                                    let (k0, k1) = if reverse { (key, code) } else { (code, key) };
                                    sift_pg_base::guard::call_host(|err| {
                                        host_try_copy(err, || {
                                            crate::scope::store::cow::api::sift_scope_spool_put(
                                                pairs, k0, k1,
                                            );
                                        })
                                    })?;
                                }
                            }
                        }
                        Ok(())
                    })();
                    sift_pg_base::guard::free_opt(arr);
                    if !pr.b.byval {
                        for &v in &vals[..built] {
                            if v != 0 {
                                sift_host_free(v as *mut u8);
                            }
                        }
                    }
                    batch_res?;
                    off += cnt as u32;
                }
            } else {
                for &key in sift_pg_base::guard::opt_slice(keys, nkeys as usize) {
                    pr.probe_key(key, |ky, code| {
                        if filter_allows(filter, nfilter, code) {
                            let (k0, k1) = if reverse { (ky, code) } else { (code, ky) };
                            sift_pg_base::guard::call_host(|err| {
                                host_try_copy(err, || {
                                    crate::scope::store::cow::api::sift_scope_spool_put(
                                        pairs, k0, k1,
                                    );
                                })
                            })?;
                        }
                        Ok(())
                    })?;
                }
            }
            if !mem.is_null() {
                let mut ma_u_u1: u64 = 0;
                let mut ign = SiftErrBuf::default();
                let _ = crate::scope::store::pg::access::sift_f2s_pg_mem_used_fuse_par_merge_worker(
                    mem.cast(),
                    &raw mut ma_u_u1,
                    &mut ign,
                );
            }
            Ok(())
        })();
        pr.end();
        *visits_out = pr.visits;
        res
    }
}
