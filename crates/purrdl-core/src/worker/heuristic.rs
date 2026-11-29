use crate::model::{HostProfile, now_ms};
use crate::storage::Storage;
use url::Url;

/// File-size heuristic ceiling: avoids over-splitting small files while unlocking 16..32
/// concurrent connections automatically for large archives and ISOs.
pub fn heuristic_ceiling_for_size(total_bytes: u64, global_max: usize) -> usize {
    const MIB: u64 = 1024 * 1024;
    let suggested = if total_bytes < MIB {
        1
    } else if total_bytes < 8 * MIB {
        4
    } else if total_bytes < 64 * MIB {
        8
    } else if total_bytes < 256 * MIB {
        16
    } else {
        32
    };
    suggested.min(global_max.clamp(2, 32))
}

pub(super) fn extract_host_key(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    match parsed.port() {
        Some(port) => Some(format!("{host}:{port}")),
        None => Some(host),
    }
}

pub(super) fn persist_host_learning(
    storage: &Storage,
    host: &str,
    prior: Option<&HostProfile>,
    spawned_workers: usize,
    observed_peak_bps: u64,
    hit_429: bool,
) {
    let mut profile = prior.cloned().unwrap_or(HostProfile {
        host: host.to_string(),
        optimal_splits: spawned_workers.max(1),
        rate_limit_cap: None,
        peak_bps: observed_peak_bps,
        samples: 0,
        updated_at_ms: now_ms(),
    });

    if hit_429 {
        let safe_cap = spawned_workers.saturating_sub(1).max(1);
        profile.rate_limit_cap = Some(
            profile
                .rate_limit_cap
                .map_or(safe_cap, |existing| existing.min(safe_cap)),
        );
        profile.optimal_splits = profile.optimal_splits.min(safe_cap).max(1);
    } else {
        profile.optimal_splits = if profile.samples == 0 {
            spawned_workers.max(1)
        } else {
            ((profile.optimal_splits + spawned_workers.max(1)).div_ceil(2)).max(1)
        };
        if let Some(cap) = profile.rate_limit_cap {
            profile.optimal_splits = profile.optimal_splits.min(cap);
        }
    }

    profile.peak_bps = profile.peak_bps.max(observed_peak_bps);
    profile.samples = profile.samples.saturating_add(1);
    profile.updated_at_ms = now_ms();

    if let Err(err) = storage.save_host_profile(&profile) {
        tracing::warn!(host, "failed to persist host heuristic profile: {err}");
    }
}
