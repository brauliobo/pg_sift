use super::{GroupEntry, PACKED_TYPE, SiftCur, SiftCurGr, active_kernels};
use sift_bm25::bitmap::{self, GroupedTableLayout, grouped_table_bytes};
use sift_host::SiftError;
use sift_pg_core::bm25::simd::SiftGrp;
crate::pg_safe_fns! {
pub(crate) fn gallop_tid(tids: &[u64], i: u32, gid: u32) -> u32 {
        bitmap::gallop_tid(tids, i as usize, gid, |span, limit| {
            (active_kernels().tids_below)(span.as_ptr(), span.len() as u32, limit) as usize
        }) as u32
    }
}
pub(crate) fn cur_found(c: &mut SiftCur<'_>, group: SiftGrp) -> bool {
    c.g = group;
    c.state = 1;
    true
}
#[inline]
pub(crate) fn cur_ended(c: &mut SiftCur<'_>) -> bool {
    c.state = 2;
    false
}
impl SiftCurGr<'_> {
    pub(super) fn payload(&self) -> &[u8] {
        &self.blob[grouped_table_bytes(self.ng, self.wide)..][..self.plen as usize]
    }
    pub(super) fn locate(&self, start: u32, target: u32) -> Option<(u32, GroupEntry)> {
        let layout = GroupedTableLayout::new(self.ng, self.wide);
        let keys = layout.keys(&self.blob, self.ng);
        let i = bitmap::gallop32(keys, start as usize, u64::from(target) << 8);
        let key = u32::from_le_bytes(*keys.get(i)?);
        Some((
            i as u32,
            GroupEntry {
                key,
                base: layout.base(&self.blob, i),
                next: layout.base(&self.blob, i + 1),
                lo: layout.read_poff(&self.blob, i),
                hi: layout.read_poff(&self.blob, i + 1),
            },
        ))
    }
    pub(super) fn peek_offset(&self) -> Option<u64> {
        let GroupEntry { key, lo, hi, .. } = self.peek;
        let skip = if key & 0xff >= PACKED_TYPE {
            1
        } else if key & 0x80 == 0 {
            0
        } else {
            return None;
        };
        (lo <= hi && hi <= self.plen && hi - lo >= skip + 32).then(|| lo + skip)
    }
}
impl GroupEntry {
    pub(super) fn length(self, gr: &SiftCurGr<'_>) -> Result<u32, SiftError> {
        if self.lo >= self.hi
            || self.hi > gr.plen
            || self.hi - self.lo > u64::from(u32::MAX)
            || self.next <= self.base
            || self.next > gr.total
        {
            return Err(super::cursor_ops::damage(c"GROUPED group extents are out of order"));
        }
        Ok((self.hi - self.lo) as u32)
    }
    pub(super) fn decode(self, payload: &[u8], dst: &mut [core::mem::MaybeUninit<u8>]) -> Result<SiftGrp, SiftError> {
        let n = self.next - self.base;
        let (w, pages, rows) =
            sift_bm25::read::GroupRows::decode_into(self.key, n, payload, |_| super::chunk::mask_writer(dst))?;
        let off = rows.map_or(dst.as_ptr().cast(), <[u8]>::as_ptr);
        Ok(SiftGrp { gid: self.key >> 8, w: w as u32, base: self.base, n, pages, off })
    }
}
