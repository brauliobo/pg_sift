//! Float chunk encoding selection (`F8Pick`).

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum F8Pick {
    Raw,
    Alp,
    AlpRd,
    Bss,
}

/// Chooses primary and fallback `f64` chunk encodings from estimated byte sizes.
pub fn choose_f8_picks(
    est_alp: u64,
    est_rd: u64,
    est_bss: u64,
    raw_cap: u64,
    has_walg: bool,
) -> (F8Pick, F8Pick) {
    let fam = est_alp.min(est_rd);
    let mut primary = if fam == u64::MAX && est_bss == u64::MAX {
        F8Pick::Raw
    } else if fam != u64::MAX && (est_bss == u64::MAX || fam <= est_bss + est_bss / 20) {
        if est_alp <= est_rd {
            F8Pick::Alp
        } else {
            F8Pick::AlpRd
        }
    } else {
        F8Pick::Bss
    };
    if fam.min(est_bss) >= raw_cap {
        primary = F8Pick::Raw;
    }
    let fallback = if has_walg && primary != F8Pick::Bss && primary != F8Pick::Raw {
        F8Pick::Bss
    } else {
        F8Pick::Raw
    };
    (primary, fallback)
}
