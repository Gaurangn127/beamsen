//! Linux capture backend stub (Milestone 2: xdg-desktop-portal + PipeWire).

use std::sync::Arc;

use anyhow::Result;

use super::{CaptureSourceInfo, CaptureTarget, LatestFrameSlot};

pub fn list_sources() -> Result<Vec<CaptureSourceInfo>> {
    anyhow::bail!(
        "Linux capture backend (ashpd + pipewire) is planned for Milestone 2. \
         See ROADMAP.md for details."
    )
}

pub fn start_capture(
    _target: CaptureTarget,
    _max_fps: u32,
    _slot: Arc<LatestFrameSlot>,
) -> Result<()> {
    anyhow::bail!(
        "Linux capture backend (ashpd + pipewire) is planned for Milestone 2. \
         See ROADMAP.md for details."
    )
}
