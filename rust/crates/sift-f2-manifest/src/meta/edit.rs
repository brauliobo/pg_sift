use crate::wire::{SIFT_COL_MAINT_ERR_LEN, SiftColMetaPageData};
use sift_f2_wire::abi_consts::storage::{
    SIFT_META_FLAG_DELETES_HEARD, SIFT_META_FLAG_QUARANTINE_INFO, SIFT_META_FLAG_QUARANTINED,
    SIFT_META_FLAG_TRACK_PROBED,
};

const TRACK_FLAGS: u32 = SIFT_META_FLAG_DELETES_HEARD | SIFT_META_FLAG_TRACK_PROBED;

#[derive(Debug)]
pub enum MetaEdit<'a> {
    Clear,
    Probed { witness: u32, xid: u32 },
    Heard { witness: u32, xid: u32 },
    TryHeard { witness: u32, xid: u32 },
    CopyTrigger(u32),
    Failure { errcode: u32, now_ts: i64, msg: &'a [u8; SIFT_COL_MAINT_ERR_LEN] },
}

impl MetaEdit<'_> {
    pub fn should_apply(&self, m: &SiftColMetaPageData) -> bool {
        match *self {
            Self::TryHeard { witness, xid } => {
                m.state_flags & (SIFT_META_FLAG_TRACK_PROBED | SIFT_META_FLAG_QUARANTINED)
                    == SIFT_META_FLAG_TRACK_PROBED
                    && m.track_witness == witness
                    && m.track_xid == xid
            }
            Self::Probed { witness, xid } => {
                m.state_flags & TRACK_FLAGS != SIFT_META_FLAG_TRACK_PROBED
                    || m.track_witness != witness
                    || m.track_xid != xid
            }
            _ => true,
        }
    }

    pub fn apply(&self, m: &mut SiftColMetaPageData) {
        match *self {
            Self::Clear => {
                m.state_flags &= !TRACK_FLAGS;
                m.track_witness = 0;
                m.track_xid = 0;
            }
            Self::Probed { witness, xid } => {
                m.state_flags = (m.state_flags | SIFT_META_FLAG_TRACK_PROBED) & !SIFT_META_FLAG_DELETES_HEARD;
                m.track_witness = witness;
                m.track_xid = xid;
            }
            Self::Heard { witness, xid } | Self::TryHeard { witness, xid } => {
                m.state_flags |= TRACK_FLAGS;
                m.track_witness = witness;
                m.track_xid = xid;
            }
            Self::CopyTrigger(trigger) => m.next_vblock = u64::from(trigger),
            Self::Failure { errcode, now_ts, msg } => {
                let keep_first = m.failures_consec > 0 && m.maint_errcode == errcode && m.maint_errmsg[0] != 0;
                m.failures_consec = m.failures_consec.saturating_add(1).min(u32::MAX - 1);
                m.failures_total = m.failures_total.saturating_add(1).min(u32::MAX - 1);
                m.maint_failed_at = now_ts;
                if m.state_flags & SIFT_META_FLAG_QUARANTINE_INFO == 0 && !keep_first {
                    m.maint_errcode = errcode;
                    m.maint_errmsg = *msg;
                }
            }
        }
    }
}

pub fn copies_trigger(page: &[u8; sift_f2_wire::page::BLCKSZ], trigger: u32) -> Result<bool, sift_host::SiftError> {
    use sift_f2_wire::caps::{SIFT_FORMAT2_MAJOR, SIFT_MAGIC};
    use sift_f2_wire::page::{PageReader, SiftPageType};
    let pv = PageReader::open(page)?;
    if pv.page_type() != Some(SiftPageType::Meta) || pv.payload().len() < SiftColMetaPageData::WIRE_SIZE {
        return Ok(false);
    }
    let m = SiftColMetaPageData::decode(pv.payload())?;
    Ok(m.common.magic == SIFT_MAGIC && m.common.format_major == SIFT_FORMAT2_MAJOR && (m.next_vblock as u32) == trigger)
}
