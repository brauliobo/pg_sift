pub use sift_host::pg_consts_shared::*;
pub const SIFT_BLKS_PER_SB: usize = super::consts::SIFT_SB_PAGES / super::engine::BLOCK_PAGES;
#[inline]
pub const fn vatt_is_json(att: i32) -> bool {
    att >= SIFT_AGG_JVIRT_VATT
}
#[inline]
pub const fn vatt_leaf(att: i32) -> i32 {
    (att - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN
}
#[inline]
pub const fn vatt_is_presence(att: i32) -> bool {
    att >= SIFT_AGG_JPRES_VATT && att < SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN
}
#[inline]
pub const fn vatt_is_held(att: i32) -> bool {
    att >= SIFT_AGG_JHELD_VATT && att < SIFT_AGG_JHELD_VATT + SIFT_AGG_JVIRT_SPAN
}
#[inline]
pub const fn vatt_is_type(att: i32) -> bool {
    (att >= SIFT_AGG_JVIRT_VATT && att < SIFT_AGG_JTEXT_VATT) || vatt_is_presence(att)
}
#[inline]
pub const fn vatt_is_member(att: i32) -> bool {
    att >= SIFT_AGG_JMEMBER_VATT
}
#[inline]
pub const fn vatt_is_int_cast(att: i32) -> bool {
    att >= SIFT_AGG_JINT_VATT && att < SIFT_AGG_JINT_VATT + SIFT_AGG_JVIRT_SPAN
}
