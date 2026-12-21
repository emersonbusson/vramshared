// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/stress/campaign/linux.rs
//! Read-only Linux admission and observations, plus test-owned page mappings.

mod mapping;
mod storage;

use std::fs;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ramshared_block::platform::{PlatformKind, probe_platform};
use ramshared_tier::memory_headroom::{
    CgroupIdentity, CgroupSample, HostScope, MemorySample, shared_headroom,
};
use serde_json::Value;

use mapping::Mapping;

use crate::{cascade, installed_image, published_budget, supervisor};

use super::super::{
    BARE_METAL_MULTI_TIER_FLOOR_MB, MIN_ORDER_7_BUDDY_CHUNKS, MULTI_TIER_MIN_USABLE_AVAIL_KIB,
    WSL2_MIN_PHYSICAL_HEADROOM_MB,
    budget::parse_cache_status_sample,
    host::{self, BuddyinfoReading},
    phase_ramp::{fill_deterministic_compressible_page, verify_sampled_chunk_pages},
};
use super::{
    CHUNK, Context, Control, Environment, Finished, HostMemoryContext, Outcome, Profile, Reading,
    Receipt,
};

const PAGE: usize = 4096;
const STALL_LIMIT: f64 = supervisor::memory_policy::GUARDED_PSI_FULL_AVG10_PERCENT;
const MAX_AGE_MS: u64 = 3_000;

struct System {
    platform: PlatformKind,
    hyperv_guest: bool,
    daemon_id: String,
    tiers: Vec<(String, u64, i32)>,
    cache_mode: String,
}

pub(super) fn run(
    control: &Control,
    started: Instant,
    profile: Profile,
    mut context: Context,
    baseline: Option<PathBuf>,
) -> Finished {
    let permit = storage::lock(Path::new("/run/ramshared"));
    let result = match &permit {
        Ok(_) => System::new(&mut context),
        Err(error) => Err(error.clone()),
    };
    let receipt = match result {
        Ok(system) => {
            let before = kernel_events();
            let mut receipt = super::execute(control, started, profile, context, system);
            let after = kernel_events();
            receipt.kernel_fault_delta = after
                .zip(before)
                .and_then(|(after, before)| after.0.checked_sub(before.0));
            receipt.hung_task_delta = after
                .zip(before)
                .and_then(|(after, before)| after.1.checked_sub(before.1));
            if receipt.outcome == Outcome::Complete
                && (receipt.kernel_fault_delta != Some(0) || receipt.hung_task_delta != Some(0))
            {
                receipt.outcome = Outcome::Halted;
                receipt.reason =
                    Some("kernel event evidence was unavailable or reported new faults".into());
            }
            receipt
        }
        Err(error) => {
            let mut receipt = Receipt::new(profile, context);
            receipt.outcome = if control.cancelled() {
                Outcome::Cancelled
            } else {
                Outcome::Refused
            };
            receipt.reason = Some(error);
            receipt.elapsed_ms = super::evidence::elapsed_ms(started.elapsed());
            receipt
        }
    };
    let archive = if permit.is_ok() {
        storage::archive(&receipt, Path::new("/var/lib/ramshared"))
    } else {
        Err("no owned benchmark receipt".into())
    };
    let comparison = baseline.map(|path| {
        storage::load_reference(&path).and_then(|reference| receipt.compare(&reference))
    });
    Finished {
        receipt,
        archive,
        comparison,
    }
}

impl System {
    fn new(context: &mut Context) -> Result<Self, String> {
        let probe = probe_platform();
        let platform = probe.platform.ok_or("kernel platform unavailable")?;
        if platform == PlatformKind::Wsl1 || !mapping::uses_4k_pages() {
            return Err("a Linux kernel with 4 KiB pages is required".into());
        }
        let hyperv_guest = fs::read_to_string("/sys/class/dmi/id/sys_vendor")
            .is_ok_and(|name| name.trim() == "Microsoft Corporation")
            && fs::read_to_string("/sys/class/dmi/id/product_name")
                .is_ok_and(|name| name.trim() == "Virtual Machine");
        let shared_windows = platform == PlatformKind::Wsl2 || hyperv_guest;
        let host_memory = if shared_windows {
            Some(
                cascade::observe_leased_host_memory()
                    .ok_or("fresh host memory and commit headroom unavailable")?,
            )
        } else {
            None
        };
        let daemon_id =
            cascade::current_daemon_instance_id().ok_or("live cascade identity unavailable")?;
        let tiers = tier_layout(&swap_entries().ok_or("swap layout unavailable")?);
        let cache = cache_document(&daemon_id).ok_or("live cache telemetry unavailable")?;
        let cache_mode = effective_cache_mode(&cache).to_owned();
        context.version = installed_image::current_release_version()
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").into());
        context.revision = installed_image::BUILD_GIT_SHA.into();
        context.tree_state = installed_image::BUILD_TREE_STATE.into();
        context.executable_sha256 = installed_image::current_running_executable_sha256();
        context.kernel = probe.release;
        context.architecture = std::env::consts::ARCH.into();
        context.machine_fingerprint = machine_fingerprint();
        context.platform = if platform == PlatformKind::Wsl2 {
            "wsl2"
        } else if hyperv_guest {
            "hyperv"
        } else {
            "linux"
        }
        .into();
        context.cpu = fs::read_to_string("/proc/cpuinfo").ok().and_then(|text| {
            text.lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(key, _)| key.trim() == "model name")
                .map(|(_, value)| value.trim().to_owned())
        });
        context.guest_bytes = read_guest(1).map(|memory| memory.total_bytes);
        context.host_memory = host_memory.map(|host| HostMemoryContext {
            total_bytes: host.physical.total_bytes,
            available_bytes: host.physical.available_bytes,
            commit_total_bytes: host.commit_total_bytes,
            commit_limit_bytes: host.commit_limit_bytes,
        });
        context.tiers = tiers.clone();
        context.effective_cache_mode = Some(cache_mode.clone());
        Ok(Self {
            platform,
            hyperv_guest,
            daemon_id,
            tiers,
            cache_mode,
        })
    }
}

impl Environment for System {
    type Chunk = Mapping;

    fn available(&mut self, admission: bool) -> Result<u64, String> {
        if admission {
            cascade::stress_readiness()?;
        } else {
            cascade::stress_continuation()?;
        }
        if cascade::current_daemon_instance_id().as_deref() != Some(&self.daemon_id)
            || swap_entries().is_none_or(|entries| tier_layout(&entries) != self.tiers)
            || cache_document(&self.daemon_id)
                .is_none_or(|cache| effective_cache_mode(&cache) != self.cache_mode)
        {
            return Err("cascade topology changed during the benchmark".into());
        }
        let psi = host::read_psi_full().ok_or("guest memory PSI unavailable")?;
        if psi >= STALL_LIMIT {
            return Err(format!(
                "guest memory PSI full {psi:.2}% reached {STALL_LIMIT:.2}%"
            ));
        }
        let shared_windows = self.platform == PlatformKind::Wsl2 || self.hyperv_guest;
        if shared_windows
            && !matches!(host::read_buddyinfo_reading(), BuddyinfoReading::Measured(count) if count >= MIN_ORDER_7_BUDDY_CHUNKS)
        {
            return Err("guest high-order memory reserve unavailable".into());
        }
        let now = wall_time_ms().ok_or("clock unavailable")?;
        let guest = read_guest(now).ok_or("guest memory counters unavailable")?;
        let scopes = local_cgroups(now).ok_or("visible cgroup scope unavailable")?;
        let windows = if shared_windows {
            HostScope::Wsl(
                cascade::observe_leased_host_memory()
                    .ok_or("fresh host memory and commit headroom unavailable")?,
            )
        } else {
            HostScope::Native
        };
        let host_reserve = match windows {
            HostScope::Wsl(host) => {
                ramshared_tier::drain_safety::host_drain_reserve_bytes(
                    host.physical.total_bytes,
                    guest.total_bytes,
                ) + ramshared_tier::drain_safety::DRAIN_MARGIN_BYTES
            }
            HostScope::Native => 0,
        };
        let minimum = if shared_windows {
            WSL2_MIN_PHYSICAL_HEADROOM_MB
        } else {
            BARE_METAL_MULTI_TIER_FLOOR_MB
        };
        let guest_reserve = host::required_memavailable_floor_kib(
            minimum * 1024,
            host::read_sysctl_min_free_kib(),
            MULTI_TIER_MIN_USABLE_AVAIL_KIB,
        )
        .saturating_mul(1024)
        .max(guest.total_bytes / 8);
        shared_headroom(
            guest,
            windows,
            Some(&scopes),
            guest_reserve,
            host_reserve,
            wall_time_ms().ok_or("clock unavailable")?,
            MAX_AGE_MS,
        )
        .ok_or_else(|| "memory reserve evidence became unavailable".into())
    }

    fn reading(&mut self) -> Reading {
        let pressure = fs::read_to_string("/proc/pressure/memory").ok();
        let entries = swap_entries();
        let tier_usage = |role| tier_usage_bytes(entries.as_deref()?, role);
        let cache = cache_document(&self.daemon_id);
        let now = wall_time_ms();
        let cache_bytes = cache
            .as_ref()
            .zip(now)
            .and_then(|(cache, now)| parse_cache_status_sample(cache, now, &self.daemon_id))
            .and_then(|sample| sample.cached_kib.checked_mul(1024));
        let io = |role| tier_io_bytes(entries.as_deref()?, role);
        let value = |name| cache.as_ref()?.get(name)?.as_u64();
        let pooled = cache.as_ref().and_then(pooled_status);
        let host_memory = (self.platform == PlatformKind::Wsl2 || self.hyperv_guest)
            .then(cascade::observe_leased_host_memory)
            .flatten();
        let (vram_cache_hits, origin_reads) = match pooled {
            Some(pooled) => (
                pooled.get("hits").and_then(Value::as_u64),
                pooled
                    .get("origin_fallback_bytes")
                    .and_then(Value::as_u64)
                    .filter(|bytes| bytes.is_multiple_of(PAGE as u64))
                    .map(|bytes| bytes / PAGE as u64),
            ),
            None => (value("cache_hits"), value("cache_fallback_reads")),
        };
        Reading {
            memory_psi_full_pct: pressure
                .as_deref()
                .and_then(supervisor::parse_psi_full_avg10),
            ram_available_bytes: now
                .and_then(read_guest)
                .map(|memory| memory.available_bytes),
            host_ram_available_bytes: host_memory.map(|host| host.physical.available_bytes),
            host_commit_available_bytes: host_memory
                .and_then(|host| host.commit_limit_bytes.checked_sub(host.commit_total_bytes)),
            zram_used_bytes: tier_usage(cascade::SwapTierRole::Zram),
            vram_used_bytes: cache_bytes,
            fallback_swap_used_bytes: tier_usage(cascade::SwapTierRole::Fallback),
            zram_io_bytes: io(cascade::SwapTierRole::Zram),
            vram_cache_hits,
            origin_reads,
            origin_written_bytes: value("ssd_origin_written_kib")
                .and_then(|value| value.checked_mul(1024)),
            fallback_block_io_bytes: io(cascade::SwapTierRole::Fallback),
            kernel_stall_total_us: pressure.as_deref().and_then(stall_total),
        }
    }

    fn allocate(&mut self, index: usize) -> Result<Mapping, String> {
        Mapping::new(index).map_err(|error| format!("test mapping allocation stopped: {error}"))
    }

    fn advise(&mut self, chunk: &mut Mapping) -> Result<u64, String> {
        chunk
            .pageout()
            .map_err(|error| format!("test pageout stopped: {error}"))
    }

    fn verify(&mut self, chunk: &Mapping, index: usize) -> Result<(), String> {
        let (checked, errors) = verify_sampled_chunk_pages(chunk.bytes(), index, 1);
        if checked != CHUNK as usize / PAGE || errors != 0 {
            return Err(format!(
                "{errors} page signatures disagreed across {checked} pages"
            ));
        }
        Ok(())
    }
}

fn wall_time_ms() -> Option<u64> {
    let now = crate::operation_progress::unix_epoch_ms();
    (now > 0).then_some(now)
}

fn machine_fingerprint() -> Option<String> {
    let source = fs::read_to_string("/etc/machine-id").ok()?;
    let id = source.trim();
    if id.len() != 32 || !id.bytes().all(|value| value.is_ascii_hexdigit()) {
        return None;
    }
    let identity = format!("ramshared-top-benchmark-v1:{id}");
    crate::installed_image::sha256_reader(&mut identity.as_bytes())
}

fn cache_document(id: &str) -> Option<Value> {
    let value =
        published_budget::read_status_document(Path::new(published_budget::CACHE_STATUS_FILE))?;
    cascade::cache_status_is_current_daemon(&value, id, wall_time_ms()?).then_some(value)
}

fn pooled_status(cache: &Value) -> Option<&Value> {
    cache
        .get("pooled_cache")
        .filter(|status| status.is_object())
}

fn effective_cache_mode(cache: &Value) -> &str {
    if let Some(status) = pooled_status(cache) {
        return status
            .get("effective_mode")
            .and_then(Value::as_str)
            .unwrap_or("unavailable");
    }
    cache
        .get("effective_cache_mode")
        .and_then(Value::as_str)
        .unwrap_or("independent")
}

fn read_guest(now: u64) -> Option<MemorySample> {
    let memory = ramshared_tier::DrainMemory::parse(&fs::read_to_string("/proc/meminfo").ok()?)?;
    Some(MemorySample {
        total_bytes: memory.total_bytes,
        available_bytes: memory.available_bytes,
        sampled_at_unix_ms: now,
    })
}

fn local_cgroups(now: u64) -> Option<Vec<CgroupSample>> {
    const ROOT: &str = "/sys/fs/cgroup";
    if fs::read_link("/proc/self/ns/cgroup").ok()? != fs::read_link("/proc/1/ns/cgroup").ok()?
        || !ramshared_block::storage_inventory::read_mountinfo()
            .ok()?
            .iter()
            .any(|mount| {
                mount.mountpoint == ROOT && mount.root == "/" && mount.filesystem == "cgroup2"
            })
    {
        return None;
    }
    let before = fs::read_to_string("/proc/self/cgroup").ok()?;
    let cgroups =
        ramshared_block::memory_observation::visible_cgroups(Path::new(ROOT), &before, now).ok()?;
    if cgroups.is_empty() || fs::read_to_string("/proc/self/cgroup").ok()? != before {
        return None;
    }
    Some(
        cgroups
            .into_iter()
            .map(|group| CgroupSample {
                identity: CgroupIdentity {
                    device: group.identity.device,
                    inode: group.identity.inode,
                },
                limit_bytes: group.limit_bytes,
                current_bytes: group.current_bytes,
                sampled_at_unix_ms: group.sampled_at_unix_ms,
            })
            .collect(),
    )
}

fn swap_entries() -> Option<Vec<cascade::SwapEntry>> {
    cascade::parse_proc_swaps(&fs::read_to_string("/proc/swaps").ok()?).ok()
}

fn tier_layout(entries: &[cascade::SwapEntry]) -> Vec<(String, u64, i32)> {
    let mut tiers: Vec<_> = entries
        .iter()
        .map(|entry| (entry.filename.clone(), entry.size_kb, entry.priority))
        .collect();
    tiers.sort_unstable();
    tiers
}

fn tier_usage_bytes(entries: &[cascade::SwapEntry], role: cascade::SwapTierRole) -> Option<u64> {
    let mut matches = entries
        .iter()
        .filter(|entry| !entry.is_ghost() && cascade::swap_tier_role(&entry.filename) == role)
        .peekable();
    matches.peek()?;
    matches.try_fold(0u64, |total, entry| {
        total.checked_add(entry.used_kb.checked_mul(1024)?)
    })
}

fn tier_io_bytes(entries: &[cascade::SwapEntry], role: cascade::SwapTierRole) -> Option<u64> {
    let mut matches = entries
        .iter()
        .filter(|entry| !entry.is_ghost() && cascade::swap_tier_role(&entry.filename) == role)
        .peekable();
    matches.peek()?;
    matches.try_fold(0u64, |total, entry| {
        let path = fs::canonicalize(&entry.filename).ok()?;
        if !fs::metadata(&path).ok()?.file_type().is_block_device() {
            return None;
        }
        let name = path.file_name()?;
        let stat =
            fs::read_to_string(Path::new("/sys/class/block").join(name).join("stat")).ok()?;
        total.checked_add(block_io_bytes(&stat)?)
    })
}

fn block_io_bytes(stat: &str) -> Option<u64> {
    let mut fields = stat.split_whitespace();
    let read = fields.nth(2)?.parse::<u64>().ok()?;
    let written = fields.nth(3)?.parse::<u64>().ok()?;
    read.checked_add(written)?.checked_mul(512)
}

fn stall_total(text: &str) -> Option<u64> {
    let mut lines = text.lines().filter_map(|line| line.strip_prefix("full "));
    let mut totals = lines
        .next()?
        .split_whitespace()
        .filter_map(|token| token.strip_prefix("total="));
    let total = totals.next()?.parse().ok()?;
    (lines.next().is_none() && totals.next().is_none()).then_some(total)
}

fn kernel_events() -> Option<(u64, u64)> {
    let mut command = std::process::Command::new("/usr/bin/dmesg");
    command.args(["--color=never", "--level=emerg,alert,crit,err,warn"]);
    let output = ramshared_exec::bounded_process::run_capture_command(
        &mut command,
        "benchmark kernel event evidence",
        std::time::Duration::from_secs(2),
        1024 * 1024,
        |_| {},
    )
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&output.stdout).ok()?;
    Some((
        host::count_kernel_fault_lines(text),
        host::count_hung_task_lines(text),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn campaign_counter_inputs_preserve_source_and_gaps() {
        assert_eq!(block_io_bytes("1 0 8 0 2 0 4 0 0 0 0"), Some(6_144));
        assert_eq!(block_io_bytes("torn record"), None);
        assert_eq!(
            stall_total("some total=40\nfull avg10=0.20 total=8\n"),
            Some(8)
        );
        assert_eq!(stall_total("full total=8 total=9\n"), None);
        let pooled = json!({
            "effective_cache_mode": "independent",
            "pooled_cache": {"effective_mode": "pooled_origin_only", "hits": 9}
        });
        assert_eq!(effective_cache_mode(&pooled), "pooled_origin_only");
        assert_eq!(
            effective_cache_mode(&json!({"pooled_cache": {}})),
            "unavailable"
        );
        assert_eq!(
            effective_cache_mode(&json!({"pooled_cache": null})),
            "independent"
        );
        let swaps = [
            cascade::SwapEntry {
                filename: "/dev/zram0".into(),
                size_kb: 4,
                used_kb: 0,
                priority: 10,
            },
            cascade::SwapEntry {
                filename: "/dev/sda".into(),
                size_kb: 128,
                used_kb: 32,
                priority: 0,
            },
        ];
        assert_eq!(tier_layout(&swaps)[0], ("/dev/sda".into(), 128, 0));
        assert_eq!(
            tier_usage_bytes(&swaps, cascade::SwapTierRole::Zram),
            Some(0)
        );
        assert_eq!(tier_usage_bytes(&swaps, cascade::SwapTierRole::Vram), None);
        assert_eq!(
            tier_usage_bytes(&swaps, cascade::SwapTierRole::Fallback),
            Some(32 * 1_024)
        );
    }
}
