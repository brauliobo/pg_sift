//! Which units of a segment a scan asks for before it reaches them.

/// Units with at most this many bytes between them are read together.
const CLUSTER_GAP: u64 = 192 * 1024;
/// The operating system reads ahead by itself in a cluster that is longer and at least half full.
const CLUSTER_LONG: u64 = 512 * 1024;

/// How far a scan has asked for its units.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Ahead {
    next: u32,
    apart_to: u32,
}

impl Ahead {
    /// The next unit in `from..end` to ask for: one of `keep` that is not in a long, dense cluster. `span` gives the
    /// offset and the length of a unit.
    pub fn next(&mut self, keep: &[u64], from: u32, end: u32, span: impl Fn(u32) -> (u64, u64)) -> Option<u32> {
        let mut unit = first_kept(keep, self.next.max(from), end)?;
        while unit >= self.apart_to {
            let (to, dense) = cluster(keep, unit, end, &span);
            if !dense {
                self.apart_to = to;
                break;
            }
            unit = first_kept(keep, to, end)?;
        }
        self.next = unit + 1;
        Some(unit)
    }
}

fn first_kept(keep: &[u64], from: u32, end: u32) -> Option<u32> {
    (from..end).find(|&unit| keep[(unit / 64) as usize] >> (unit % 64) & 1 != 0)
}

/// The end of the cluster that starts with `unit`, and whether it is long and dense.
fn cluster(keep: &[u64], unit: u32, end: u32, span: &impl Fn(u32) -> (u64, u64)) -> (u32, bool) {
    let (start, len) = span(unit);
    let (mut to, mut stop, mut kept) = (unit + 1, start + len, len);
    while let Some(unit) = first_kept(keep, to, end) {
        let (off, len) = span(unit);
        if off.saturating_sub(stop) >= CLUSTER_GAP {
            break;
        }
        (to, stop, kept) = (unit + 1, off + len, kept + len);
    }
    (to, stop - start > CLUSTER_LONG && kept * 2 >= stop - start)
}
