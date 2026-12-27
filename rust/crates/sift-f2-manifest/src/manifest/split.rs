//! Partition split, empty pre-split, neighbour merge, and high-block rehoming
//! on [`ManifestEngine`].

use sift_f2_fsm::BlockLifecycleHooks;
use sift_host::Host;

use super::ManifestEngine;

impl<H: Host, L: BlockLifecycleHooks + Copy> ManifestEngine<'_, H, L> {}
