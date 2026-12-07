// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/supervisor/memory_policy.rs
//! Shared control-plane memory thresholds used by the supervisor and display.

pub(crate) const GUARDED_PSI_FULL_AVG10_PERCENT: f64 = 2.0;
pub(crate) const RECOVERY_MARGIN_BYTES: u64 = 1024 * 1024 * 1024;
pub(super) const CACHE_RECOVERY_MARGIN_BYTES: u64 = 256 * 1024 * 1024;
// Proportional 25% reserve down to a 2 GiB floor (still >3x the 600 MiB WSL2
// Hyper-V headroom floor) so 8-12 GiB WSL2 guests do not false-trigger RED
// CRITICAL or pause the GPU VRAM cache at 74% RAM while 16 GiB+ hosts keep the
// exact same 4 GiB+ reserve.
const MIN_CONTROL_RESERVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Return the control reserve using byte-precise ceiling division.
pub(crate) fn control_reserve_bytes(total_bytes: u64) -> u64 {
    total_bytes.div_ceil(4).max(MIN_CONTROL_RESERVE_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_uses_the_sealed_floor_and_rounds_up_the_fraction() {
        let gib = 1024 * 1024 * 1024u64;
        assert_eq!(control_reserve_bytes(6 * gib), 2 * gib);
        assert_eq!(control_reserve_bytes(8 * gib), 2 * gib);
        assert_eq!(control_reserve_bytes(12 * gib), 3 * gib);
        assert_eq!(control_reserve_bytes(16 * gib), 4 * gib);
        assert_eq!(control_reserve_bytes(20 * gib), 5 * gib);
        assert_eq!(control_reserve_bytes(16 * gib + 1), 4 * gib + 1);
        assert_eq!(control_reserve_bytes(u64::MAX), u64::MAX.div_ceil(4));
    }

    #[test]
    fn twelve_gib_wsl2_guest_at_2800_mib_available_is_guarded_not_critical() {
        let gib = 1024 * 1024 * 1024u64;
        let mib = 1024 * 1024u64;
        let reserve = control_reserve_bytes(12 * gib);
        assert_eq!(reserve, 3 * gib);
        let mut sup = crate::supervisor::Supervisor::default();
        let calm = sup.observe(crate::supervisor::PressureSample {
            memory_available_bytes: 2800 * mib,
            control_reserve_bytes: reserve,
            psi_full_avg10: 0.0,
            sample_delay_ms: 1000,
            elapsed_ms: 1000,
        });
        assert_eq!(calm.state, crate::supervisor::SupervisorState::Guarded);
        assert!(
            !calm
                .actions
                .contains(&crate::supervisor::SupervisorAction::ReduceVramCache)
        );

        let starved = sup.observe(crate::supervisor::PressureSample {
            memory_available_bytes: 1400 * mib,
            control_reserve_bytes: reserve,
            psi_full_avg10: 0.0,
            sample_delay_ms: 1000,
            elapsed_ms: 2000,
        });
        assert_eq!(starved.state, crate::supervisor::SupervisorState::Emergency);
        assert!(
            starved
                .actions
                .contains(&crate::supervisor::SupervisorAction::ReduceVramCache)
        );
    }
}
