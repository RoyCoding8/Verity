#[cfg(not(verus_only))]
use serde::{Deserialize, Serialize};

pub const DEFAULT_INACTIVITY_SECS: u64 = 120;

pub const DEFAULT_HARD_CAP_SECS: u64 = 1800;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(verus_only), derive(Serialize, Deserialize))]
pub struct WatchdogConfig {
    pub inactivity_secs: u64,
    pub hard_cap_secs: u64,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            inactivity_secs: DEFAULT_INACTIVITY_SECS,
            hard_cap_secs: DEFAULT_HARD_CAP_SECS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(verus_only), derive(Serialize, Deserialize))]
pub enum WatchdogVerdict {
    Continue { next_deadline_secs: u64 },
    InactivityTimeout,
    HardCapTimeout,
}

pub const fn evaluate_watchdog(
    cfg: WatchdogConfig,
    started_at_secs: u64,
    last_activity_secs: u64,
    now_secs: u64,
) -> WatchdogVerdict {
    let total_elapsed = now_secs.saturating_sub(started_at_secs);
    if total_elapsed >= cfg.hard_cap_secs {
        return WatchdogVerdict::HardCapTimeout;
    }

    let effective_last_activity = if last_activity_secs > started_at_secs {
        last_activity_secs
    } else {
        started_at_secs
    };
    let idle_elapsed = now_secs.saturating_sub(effective_last_activity);
    if idle_elapsed >= cfg.inactivity_secs {
        return WatchdogVerdict::InactivityTimeout;
    }

    let hard_deadline = started_at_secs.saturating_add(cfg.hard_cap_secs);
    let inactivity_deadline = effective_last_activity.saturating_add(cfg.inactivity_secs);
    let next_deadline_secs = if hard_deadline < inactivity_deadline {
        hard_deadline
    } else {
        inactivity_deadline
    };

    WatchdogVerdict::Continue { next_deadline_secs }
}
