// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/compact.rs
//! Compact single-line/two-line report, JSONL rotation, and private flight samples.

use super::*;

/// Formats cache occupancy with explicit VRAM-cache labels.
///
/// Every figure here is cache occupancy in the worker's logical address space
/// or in provider VRAM. None of them is guest or host RAM, and no label may
/// suggest otherwise: the logical figure is always rendered as "VRAM cache
/// logical", never as memory available to the host.
///
/// The wire keys `compressed_payload_bytes` and `raw_payload_bytes` measure
/// cache residency. Even with compression off, both stores may hold data.
/// Their sizes alone cannot establish a compression ratio.
///
/// Byte counts go through [`format_volume_bytes`], the monitor's one renderer
/// for a byte figure. An ad-hoc whole-MiB division collapsed a real 512 KiB
/// workspace to `0 MiB` — a present measurement printed as if the cache were
/// empty — and a second byte renderer is how that kind of drift gets in.
pub(super) fn format_cache_telemetry_labels(
    language: Language,
    cache: &WorkerCacheTelemetry,
) -> String {
    let refusal = cache
        .codec
        .refusal_reason
        .as_deref()
        .map(|reason| format!(" ({reason})"))
        .unwrap_or_default();
    let volume = |bytes| format_volume_bytes(bytes).trim().to_owned();
    let logical = volume(cache.logical_cached_bytes);
    let slabs = volume(cache.physical_cache_slab_bytes);
    let workspace = volume(cache.codec_workspace_bytes);
    let encoded = volume(cache.compressed_payload_bytes);
    let raw = volume(cache.raw_payload_bytes);
    let bypass = volume(cache.raw_bypass_bytes);
    let metadata = match (
        cache.metadata_bytes,
        cache.device_metadata_lower_bound_bytes,
    ) {
        (Some(bytes), _) => volume(bytes),
        (_, Some(bytes)) => match language {
            Language::En => format!("at least {} (partial)", volume(bytes)),
            Language::PtBr => format!("pelo menos {} (parcial)", volume(bytes)),
        },
        _ => unavailable_label(language).to_owned(),
    };
    let capability = cache.codec.capability.as_str();
    let state = cache.codec.state.as_str();
    let integrity = cache.codec_integrity_errors;
    let decode = cache.codec_decode_errors;
    let timeout = cache.codec_timeouts;
    match language {
        Language::En => format!(
            "VRAM cache logical: {logical} | VRAM cache slabs: {slabs} | codec workspace: {workspace} | encoded cached: {encoded} | raw cached: {raw} | raw bypass: {bypass} | metadata: {metadata} | codec: {capability}/{state}{refusal} | codec errors: integrity={integrity} decode={decode} timeout={timeout}"
        ),
        Language::PtBr => {
            use i18n::pt_br::{
                CACHE_BYPASS, CACHE_ENCODED, CACHE_LOGICAL, CACHE_METADATA, CACHE_RAW, CACHE_SLABS,
                CACHE_WORKSPACE, CODEC_DECODE, CODEC_ERRORS, CODEC_INTEGRITY, CODEC_TIMEOUT,
            };
            format!(
                "{CACHE_LOGICAL}: {logical} | {CACHE_SLABS}: {slabs} | {CACHE_WORKSPACE}: {workspace} | {CACHE_ENCODED}: {encoded} | {CACHE_RAW}: {raw} | {CACHE_BYPASS}: {bypass} | {CACHE_METADATA}: {metadata} | Codec: {capability}/{state}{refusal} | {CODEC_ERRORS}: {CODEC_INTEGRITY}={integrity} {CODEC_DECODE}={decode} {CODEC_TIMEOUT}={timeout}"
            )
        }
    }
}

fn unavailable_label(language: Language) -> &'static str {
    match language {
        Language::En => "unavailable",
        Language::PtBr => "indisponível",
    }
}

/// Bytes in one KiB. The capacity document reports KiB; the one byte renderer
/// takes bytes. This is the only conversion between them in compact mode.
const BYTES_PER_KIB: u64 = 1024;

/// Render one compact-mode capacity cell from the document's KiB figure.
///
/// Routes through [`format_volume_bytes`], the monitor's one byte renderer.
/// The cache-telemetry line already documents why: "An ad-hoc whole-MiB
/// division collapsed a real 512 KiB workspace to `0 MiB` — a present
/// measurement printed as if the cache were empty — and a second byte renderer
/// is how that kind of drift gets in." Compact mode still had one. It divided
/// by 1024 and printed MiB, so every figure under one MiB read as zero.
///
/// `None` is "the capacity document did not carry this key" — not a measured
/// zero — and prints `unknown`.
pub(super) fn compact_capacity_cell(language: Language, kib: Option<u64>) -> String {
    kib.map_or_else(
        || {
            match language {
                Language::En => "unknown",
                Language::PtBr => "sem leitura",
            }
            .to_owned()
        },
        |kib| {
            format_volume_bytes(kib.saturating_mul(BYTES_PER_KIB))
                .trim()
                .to_string()
        },
    )
}

/// The compact face of one observation — both lines, as pure text.
///
/// Output rendering separated from the collect/print loop so the face is a
/// function of the observation alone. The freshness clock that ages the cache
/// sample is the frame's own [`Observation::epoch_ms`], never a wall-clock
/// read at print time: one frame carries one clock, and the dashboard's GPU
/// rows already age at that stamp. Asking the same question at two instants
/// is how the compact line and the panel could disagree about one sample.
pub(super) fn compact_report(language: Language, observation: &Observation) -> String {
    let capacity = observation.value("capacity").and_then(Value::as_object);
    let number = |key: &str| {
        compact_capacity_cell(
            language,
            capacity
                .and_then(|value| value.get(key))
                .and_then(Value::as_u64),
        )
    };
    let memory_pressure = if observation.control_plane.memory_psi_available {
        format!("{:.2}%", observation.control_plane.memory_psi_full_avg10)
    } else {
        unavailable_label(language).to_owned()
    };
    // Cache occupancy is rendered on its own line with explicit
    // VRAM-cache labels, never merged into the guest/host memory figures.
    // The row owns its two refusals; see [`cache_telemetry_row`].
    let cache_line = cache_telemetry_row(
        language,
        observation.value("gpu_cache"),
        observation_sample_is_stale(observation),
        observation.epoch_ms,
    );
    // `gpu_headroom_kib` is the spendable remainder of the VRAM budget. It is
    // labelled "GPU headroom" and never "GPU reserve": in this product's
    // vocabulary the reserve is the untouchable floor the admission path
    // enforces (`vram_reserve_enforced_mib` on the GPU panel), and two faces
    // of one monitor must not use one name for two different quantities.
    let cached = number("vram_cached_kib");
    let headroom = number("gpu_headroom_kib");
    let origin = number("ssd_origin_written_kib");
    let state = observation.string("overall_state");
    match language {
        Language::En => format!(
            "VRAM cached: {cached} | GPU headroom: {headroom} | SSD authoritative: {origin} | memory pressure: {memory_pressure} | state: {state}\n{cache_line}"
        ),
        Language::PtBr => {
            let state = if state == "unknown" {
                "sem leitura".to_owned()
            } else {
                i18n::status_label(language, state)
            };
            format!(
                "Cache na VRAM: {cached} | Margem disponível na GPU: {headroom} | Dados gravados no SSD de origem: {origin} | Pressão de memória: {memory_pressure} | Estado: {state}\n{cache_line}"
            )
        }
    }
}

pub(super) fn run_compact(options: &MonitorOptions) -> Result<(), MonitorError> {
    let benchmark_evidence = options.benchmark_evidence_path();
    loop {
        let observation = collect_observation(&benchmark_evidence)?;
        println!("{}", compact_report(options.language, &observation));
        if options.once {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(options.interval_ms));
    }
}

// The host needs boot identity even before a storage daemon is admitted.
// Keep the authentication domain separate from every control-plane frame.
fn guardian_proof(key: &[u8; 32], distro: &str, boot: &str, epoch_ms: u64) -> String {
    use std::fmt::Write as _;
    let mut frame = format!("RamShared/Guardian/v1|{distro}|{boot}|{epoch_ms}");
    let tag = ramshared_ipc::compute_hmac(key, frame.as_bytes());
    frame.push('|');
    for byte in tag {
        let _ = write!(frame, "{byte:02x}");
    }
    frame
}

const GUARDIAN_HEARTBEAT: &str = "/mnt/c/wsl-forensics/ramshared-heartbeat.json";

fn publish_guardian_proof(
    path: &Path,
    epoch_ms: u64,
    config: &Path,
    secret: &Path,
    owner: u32,
) -> Option<()> {
    use crate::cascade::sealed_identity::read_sealed_identity;
    use std::io::Read as _;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let identity = read_sealed_identity(config).ok()?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(secret)
        .ok()?;
    let meta = file.metadata().ok()?;
    let mut key = [0u8; 32];
    if !meta.is_file()
        || meta.uid() != owner
        || meta.mode() & 0o077 != 0
        || meta.len() != key.len() as u64
        || meta.nlink() != 1
    {
        return None;
    }
    file.read_exact(&mut key).ok()?;
    let frame = guardian_proof(&key, &identity.distro, boot.trim(), epoch_ms);
    write_atomic(&path.with_added_extension("proof"), &frame).ok()
}

fn write_heartbeat(
    path: &Path,
    line: &str,
    resident_guardian: bool,
    proof: impl FnOnce() -> Option<()>,
) -> Result<bool, MonitorError> {
    match write_atomic(path, line) {
        Ok(()) => Ok(proof().is_some()),
        Err(_) if resident_guardian => Ok(false),
        Err(error) => Err(error),
    }
}

fn publish_sample(
    path: &Path,
    line: &str,
    epoch_ms: u64,
    resident: bool,
) -> Result<bool, MonitorError> {
    write_heartbeat(path, line, resident, || {
        if path != Path::new(GUARDIAN_HEARTBEAT) {
            return Some(());
        }
        publish_guardian_proof(
            path,
            epoch_ms,
            Path::new(crate::cascade::sealed_identity::GUARDIAN_CONFIG_FILE),
            Path::new("/etc/ramshared/vsock.key"),
            0,
        )
    })
}

fn guardian_writer() -> std::io::Result<continuity::Lane<(u64, String)>> {
    let mut was_published = true;
    continuity::Lane::start("rs-heartbeat", move |(epoch, line): (u64, String)| {
        let published =
            publish_sample(Path::new(GUARDIAN_HEARTBEAT), &line, epoch, true).unwrap_or(false);
        if published != was_published {
            was_published = published;
            if published {
                eprintln!("Guardian proof publication resumed");
            } else {
                eprintln!("Guardian proof unavailable, keeping local monitoring active");
            }
        }
    })
}

const PROBE_BUDGET: Duration = Duration::from_millis(200);

// A slow resident read can start during the previous tick's idle time.
// Keep the first observation immediate and allow no extra wait after the
// next tick. A fast read returns to the normal schedule on the next cycle.
fn probe_lead(interval: Duration, completed_in: Option<Duration>) -> Duration {
    if completed_in.is_some_and(|elapsed| elapsed <= PROBE_BUDGET) {
        Duration::ZERO
    } else {
        interval.min(Duration::from_millis(600))
    }
}

fn control_sample_fresh(complete: bool, probe_age: Duration, age_ms: u64) -> bool {
    complete && probe_age <= PROBE_BUDGET && age_ms < 1000
}

pub(super) fn run_jsonl(options: &MonitorOptions) -> Result<(), MonitorError> {
    let benchmark_evidence = options.benchmark_evidence_path();
    let resident =
        !options.once && options.heartbeat.as_deref() == Some(Path::new(GUARDIAN_HEARTBEAT));
    let interval = Duration::from_millis(options.interval_ms);
    let mut lead = Duration::ZERO;
    let mut probe = None;
    let mut writer = None;
    loop {
        // Retry failed thread creation or a terminated owner on the next
        // tick. A blocked owner remains the only owner of its operation.
        if resident && probe.as_ref().is_none_or(continuity::Probe::finished) {
            probe = continuity::Probe::start(read_external_status).ok();
        }
        if resident && writer.as_ref().is_none_or(continuity::Lane::finished) {
            writer = guardian_writer().ok();
        }
        let started = Instant::now();
        let budget = lead + PROBE_BUDGET;
        let (mut status, mut outcome) = if resident {
            match probe.as_ref() {
                None => (None, "worker_unavailable"),
                Some(reader) => match reader.sample(budget) {
                    Some(Ok(status)) => (Some(status), "complete"),
                    Some(Err(MonitorError::Json(_))) => (None, "invalid_json"),
                    Some(Err(_)) => (None, "read_failed"),
                    None => (None, "deadline_or_busy"),
                },
            }
        } else {
            (Some(read_external_status()?), "complete")
        };
        let latency = started.elapsed();
        if resident {
            // A quick reply or a busy lane must not speed up local sampling.
            if let Some(wait) = lead.checked_sub(latency) {
                std::thread::sleep(wait);
            }
        }
        let probe_age = started.elapsed();
        if resident && status.is_some() && probe_age > budget {
            // A host pause after receipt can also expire this observation.
            status = None;
            outcome = "expired";
        }
        let complete = status.is_some();
        let mut observation = collect_local(&benchmark_evidence, status);
        if resident {
            lead = probe_lead(interval, complete.then_some(latency));
            let ms = |duration: Duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
            observation
                .status
                .insert("cascade_probe_outcome".into(), outcome.into());
            observation
                .status
                .insert("cascade_probe_wait_ms".into(), ms(latency).into());
            observation
                .status
                .insert("cascade_probe_budget_ms".into(), ms(budget).into());
            if complete {
                observation.sample_age_ms = observation.sample_age_ms.saturating_add(ms(probe_age));
            }
        }
        // Never lend the extra observation window to privileged consumers.
        let control_age = if resident { probe_age } else { Duration::ZERO };
        if options.output.is_some()
            && control_sample_fresh(complete, control_age, observation.sample_age_ms)
        {
            crate::cascade::root_status_cache::publish_from_observation(
                &observation.status,
                observation.epoch_ms,
            );
        }
        let line = serde_json::to_string(&observation)
            .map_err(|error| MonitorError::Json(error.to_string()))?;
        if let Some(path) = &options.output {
            append_rotating(path, &line, max_log_bytes())?;
        }
        if let Some(path) = &options.heartbeat {
            if resident {
                if let Some(writer) = &writer {
                    writer.submit((observation.epoch_ms, line.clone()));
                }
            } else {
                publish_sample(path, &line, observation.epoch_ms, false)?;
            }
        }
        println!("{line}");
        if options.once {
            return Ok(());
        }
        std::thread::sleep(interval - lead);
    }
}

pub(super) fn max_log_bytes() -> u64 {
    std::env::var("RAMSHARED_MONITOR_MAX_BYTES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_MAX_LOG_BYTES)
}

pub(super) fn ensure_parent(path: &Path) -> Result<(), MonitorError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|error| MonitorError::Io(error.to_string()))?;
    }
    Ok(())
}

pub(super) fn append_rotating(path: &Path, line: &str, max_bytes: u64) -> Result<(), MonitorError> {
    ensure_parent(path)?;
    if fs::metadata(path).is_ok_and(|metadata| metadata.len() >= max_bytes) {
        let rotated = PathBuf::from(format!("{}.1", path.to_string_lossy()));
        fs::rename(path, rotated).map_err(|error| MonitorError::Io(error.to_string()))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| MonitorError::Io(error.to_string()))?;
    writeln!(file, "{line}").map_err(|error| MonitorError::Io(error.to_string()))
}

/// Publish one line as a whole, private file.
///
/// The temp is created `0600` and `create_new`, then renamed into place. A
/// planted symlink at `path` is replaced by the rename rather than followed,
/// so this can never truncate a target chosen by someone else; a planted temp
/// name fails closed instead of being written through. The resulting file is
/// owner-readable only — the observation carries top-process names, cgroup
/// paths and adapter identity, and a world-readable copy of that is a
/// disclosure surface.
pub(super) fn write_atomic(path: &Path, line: &str) -> Result<(), MonitorError> {
    use std::os::unix::fs::OpenOptionsExt;

    ensure_parent(path)?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("ramshared-heartbeat.json");
    // Deterministic per process and leaf, so a caller can reason about it and
    // a stale name from this same process is the only thing that can collide.
    // `create_new` is `O_CREAT|O_EXCL`, which fails on a planted regular file
    // **or** a planted symlink instead of writing through either.
    let temporary = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    let body = format!("{line}\n");
    let mut created = false;
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|error| MonitorError::Io(error.to_string()))?;
        created = true;
        file.write_all(body.as_bytes())
            .map_err(|error| MonitorError::Io(error.to_string()))?;
        fs::rename(&temporary, path).map_err(|error| MonitorError::Io(error.to_string()))
    })();
    // Only a temp this call created is ours to clean up. A planted name is
    // left exactly as it was found: the write refused it, and removing it
    // would be an effect on someone else's object.
    if written.is_err() && created {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// Leaf name of the live flight sample inside [`flight_sample_dir`].
pub(super) const FLIGHT_SAMPLE_NAME: &str = "flight-sample.json";

/// What a sample that did not land reports. One name for one fact: the sample
/// did not reach its reader, whatever the syscall said.
pub(super) const FLIGHT_SAMPLE_UNAVAILABLE: &str = "flight_sample_unavailable";

/// The directory the live flight sample lands in.
///
/// A per-user directory under `/dev/shm`, created `0700` and verified to be
/// owned by this process's user before anything is written into it. The
/// observation carries top-process names, cgroup paths and adapter identity;
/// leaving that under a fixed name in a world-writable sticky tmpfs was a
/// disclosure and symlink-redirect surface. A directory someone else owns is
/// refused rather than used, so the fix fails closed instead of writing into a
/// planted one. `None` means "no private directory is available", never "the
/// sample is empty".
pub(super) fn flight_sample_dir() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;

    let uid = fs::metadata("/proc/self").ok()?.uid();
    flight_sample_dir_in(Path::new("/dev/shm"), uid)
}

/// Private flight-sample directory under `shared_tmp`, owned by `uid`.
///
/// The base and uid are parameters so the create, already-exists, refused
/// create and foreign-owner arms are each reachable without depending on
/// what this host already has under `/dev/shm`.
pub(super) fn flight_sample_dir_in(shared_tmp: &Path, uid: u32) -> Option<PathBuf> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = shared_tmp.join(format!("ramshared-{uid}"));
    match fs::create_dir(&dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    let metadata = fs::metadata(&dir).ok()?;
    if metadata.uid() != uid {
        return None;
    }
    let mut permissions = metadata.permissions();
    permissions.set_mode(0o700);
    fs::set_permissions(&dir, permissions).ok()?;
    Some(dir)
}

/// Land one observation line where a stall reader can find it.
///
/// The write is [`write_atomic`]'s: private, whole, never through a symlink.
/// A failure is recorded on `observation.errors` — the sample did not land,
/// and swallowing that is how an unwritable target used to look identical to
/// a healthy one.
pub(super) fn publish_flight_sample(observation: &mut Observation, dir: Option<&Path>, line: &str) {
    let result = match dir {
        Some(dir) => write_atomic(&dir.join(FLIGHT_SAMPLE_NAME), line),
        None => Err(MonitorError::Io(
            "no private flight-sample directory".to_string(),
        )),
    };
    if result.is_err() {
        observation
            .errors
            .push(FLIGHT_SAMPLE_UNAVAILABLE.to_string());
    }
}

#[cfg(test)]
mod compact_continuity_tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn guardian_proof_custody_and_interrupted_publication() -> std::io::Result<()> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

        let root = std::env::temp_dir().join(format!("ramshared-proof-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root)?;
        let uid = root.metadata()?.uid();
        let config = root.join("config");
        let secret = root.join("key");
        let path = root.join("heartbeat");
        let proof = path.with_added_extension("proof");
        fs::write(
            &config,
            r#"{"schema_version":2,"task_name":"RamSharedWslGuardian.v1","guardian_policy":{},"distro":"Debian","user_sid":"S-1-5-21-1-2-3-1001"}"#,
        )?;
        let publish = || publish_guardian_proof(&path, 123, &config, &secret, uid);
        assert!(publish().is_none());
        fs::write(&secret, [3u8; 32])?;
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o644))?;
        assert!(publish().is_none());
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o600))?;
        assert!(publish_guardian_proof(&path, 123, &config, &secret, uid ^ 1).is_none());
        let link = root.join("link");
        symlink(&secret, &link)?;
        assert!(publish_guardian_proof(&path, 123, &config, &link, uid).is_none());
        fs::remove_file(&link)?;
        fs::hard_link(&secret, &link)?;
        assert!(publish().is_none());
        fs::remove_file(&link)?;
        fs::write(&secret, [3u8; 31])?;
        assert!(publish().is_none());
        fs::write(&secret, [3u8; 32])?;
        fs::create_dir(&path)?;
        assert!(matches!(
            write_heartbeat(&path, "a", true, publish),
            Ok(false)
        ));
        assert!(write_heartbeat(&path, "b", false, publish).is_err());
        assert!(!proof.exists());
        fs::remove_dir(&path)?;
        assert!(matches!(
            write_heartbeat(&path, "c", true, publish),
            Ok(true)
        ));
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        assert_eq!(
            fs::read_to_string(proof)?.trim(),
            guardian_proof(&[3; 32], "Debian", boot.trim(), 123)
        );
        fs::remove_dir_all(root)
    }

    #[test]
    fn guardian_cross_platform_proof_vector() {
        let key = std::array::from_fn(|n| n as u8);
        let boot = "01234567-89ab-4def-8123-456789abcdef";
        assert_eq!(
            guardian_proof(&key, "Ubuntu-24.04", boot, 1798000000000),
            "RamShared/Guardian/v1|Ubuntu-24.04|01234567-89ab-4def-8123-456789abcdef|1798000000000|8bc75bf4a0b6dd0e8778dfacad8350a703541c7ae8d12ce3c1c8d92a0e899dd9"
        );
    }

    #[test]
    fn slow_status_uses_idle_time_without_extending_control_freshness() {
        let interval = Duration::from_secs(1);
        let slow = probe_lead(interval, None);
        assert_eq!(slow, Duration::from_millis(600));
        assert_eq!(
            interval - slow + slow + PROBE_BUDGET,
            Duration::from_millis(1200)
        );
        assert_eq!(
            probe_lead(Duration::from_millis(50), None),
            Duration::from_millis(50)
        );
        assert_eq!(
            probe_lead(interval, Some(Duration::from_millis(120))),
            Duration::ZERO
        );
        assert_eq!(probe_lead(interval, Some(Duration::from_millis(450))), slow);
        assert!(control_sample_fresh(true, PROBE_BUDGET, 999));
        assert!(!control_sample_fresh(
            true,
            PROBE_BUDGET + Duration::from_nanos(1),
            1
        ));
        assert!(!control_sample_fresh(true, Duration::ZERO, 1000));
        assert!(!control_sample_fresh(false, Duration::ZERO, 0));
    }

    #[test]
    fn missing_host_status_preserves_local_evidence_without_a_cached_healthy_state() {
        let sample = collect_local(Path::new("/nonexistent/ramshared-bench"), None);
        assert!(
            sample
                .errors
                .iter()
                .any(|e| e == "cascade_status_unavailable")
        );
        assert!(!sample.status.contains_key("control_state"));
        assert!(!sample.status.contains_key("guardian_state"));
        assert!(sample.control_plane.boot_tier_latency_ms.is_none());
        #[cfg(target_os = "linux")]
        assert!(sample.mem.ram_pair().is_some());
    }

    #[test]
    fn exhausted_swap_is_a_measurement_even_when_status_is_unavailable() {
        let mem = parse_meminfo(
            "MemTotal: 12249792 kB\nMemAvailable: 123904 kB\nSwapTotal: 18874364 kB\nSwapFree: 0 kB\n",
        );
        assert_eq!(mem.ram_pair(), Some((12_249_792, 123_904)));
        assert_eq!(mem.swap_pair(), Some((18_874_364, 0)));
        assert!(measurement_errors(true, &mem).is_empty());
    }

    #[test]
    fn compact_rendering_atomic_rotation_and_private_flight_samples_enforce_custody()
    -> std::io::Result<()> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        assert_eq!(compact_capacity_cell(Language::En, None), "unknown");
        assert_eq!(compact_capacity_cell(Language::En, Some(512)), "512 KB");
        assert!(max_log_bytes() > 0);

        let mut obs = collect_local(Path::new("/nonexistent/ramshared-bench"), None);
        obs.control_plane.memory_psi_available = true;
        obs.control_plane.memory_psi_full_avg10 = 1.25;
        obs.status.insert(
            "capacity".into(),
            serde_json::json!({
                "vram_cached_kib": 2048u64,
                "gpu_headroom_kib": 4096u64,
            }),
        );
        obs.status
            .insert("overall_state".into(), Value::String("ready".into()));
        let rendered = compact_report(Language::En, &obs);
        assert!(rendered.contains("VRAM cached: 2.0 MB"), "{rendered}");
        assert!(
            rendered.contains("SSD authoritative: unknown"),
            "{rendered}"
        );
        assert!(rendered.contains("memory pressure: 1.25%"), "{rendered}");

        obs.control_plane.memory_psi_available = false;
        let rendered_no_psi = compact_report(Language::En, &obs);
        assert!(
            rendered_no_psi.contains("memory pressure: unavailable"),
            "{rendered_no_psi}"
        );

        let root = std::env::temp_dir().join(format!("ramshared-compact-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        let uid = root.metadata()?.uid();

        // Atomic write refuses a pre-planted deterministic temp file without removing it.
        let target = root.join("sample.json");
        let planted_tmp = root.join(format!(".sample.json.{}.tmp", std::process::id()));
        fs::write(&planted_tmp, "planted")?;
        assert!(write_atomic(&target, "{\"ok\":true}").is_err());
        assert_eq!(fs::read_to_string(&planted_tmp)?, "planted");
        fs::remove_file(&planted_tmp)?;

        write_atomic(&target, "{\"ok\":true}").expect("atomic write succeeds");
        assert_eq!(fs::read_to_string(&target)?, "{\"ok\":true}\n");
        assert_eq!(fs::metadata(&target)?.permissions().mode() & 0o777, 0o600);

        // Rotating JSONL log renames to `.1` once `max_bytes` is reached.
        let log_path = root.join("logs/monitor.jsonl");
        append_rotating(&log_path, "line-one", 6).expect("first append");
        append_rotating(&log_path, "line-two", 6).expect("second append rotates");
        let rotated = PathBuf::from(format!("{}.1", log_path.to_string_lossy()));
        assert_eq!(fs::read_to_string(&rotated)?, "line-one\n");
        assert_eq!(fs::read_to_string(&log_path)?, "line-two\n");

        // Private flight sample directory admits current uid, reuses existing dir, and refuses foreign uid.
        let shm = root.join("shm");
        assert!(flight_sample_dir_in(&shm.join("missing-parent"), uid).is_none());
        fs::create_dir_all(&shm)?;
        let private_dir = flight_sample_dir_in(&shm, uid).expect("creates private dir");
        assert_eq!(flight_sample_dir_in(&shm, uid), Some(private_dir.clone()));
        assert_eq!(
            fs::metadata(&private_dir)?.permissions().mode() & 0o777,
            0o700
        );
        assert!(flight_sample_dir_in(&shm, uid ^ 1).is_none());

        obs.errors.clear();
        publish_flight_sample(&mut obs, Some(&private_dir), "{\"flight\":1}");
        assert!(obs.errors.is_empty());
        assert_eq!(
            fs::read_to_string(private_dir.join(FLIGHT_SAMPLE_NAME))?,
            "{\"flight\":1}\n"
        );
        publish_flight_sample(&mut obs, None, "{\"flight\":2}");
        assert!(obs.errors.iter().any(|e| e == FLIGHT_SAMPLE_UNAVAILABLE));

        let _ = publish_sample(&root.join("custom-hb.json"), "{\"hb\":1}", 500, false)
            .expect("non-guardian heartbeat succeeds");

        // Probe lead and freshness helpers cover fast, slow, and boundary states.
        assert_eq!(
            probe_lead(Duration::from_secs(1), Some(Duration::from_millis(50))),
            Duration::ZERO
        );
        assert_eq!(
            probe_lead(Duration::from_secs(1), Some(Duration::from_millis(300))),
            Duration::from_millis(600)
        );
        assert_eq!(
            probe_lead(Duration::from_millis(400), None),
            Duration::from_millis(400)
        );
        assert!(control_sample_fresh(true, Duration::from_millis(100), 250));
        assert!(!control_sample_fresh(false, Duration::from_millis(10), 10));
        assert!(!control_sample_fresh(true, Duration::from_millis(500), 10));
        assert!(!control_sample_fresh(true, Duration::from_millis(10), 1000));

        // Non-resident one-shot JSONL writes both rotating output and heartbeat.
        let opts = MonitorOptions {
            once: true,
            jsonl: true,
            output: Some(root.join("once.jsonl")),
            heartbeat: Some(root.join("once-hb.json")),
            ..MonitorOptions::default()
        };
        run_jsonl(&opts).expect("once jsonl run succeeds");
        assert!(root.join("once.jsonl").is_file());
        assert!(root.join("once-hb.json").is_file());

        // One-shot compact mode and atomic write failure cleanup on directory targets.
        run_compact(&MonitorOptions {
            once: true,
            ..MonitorOptions::default()
        })
        .expect("once compact run succeeds");
        let dir_target = root.join("nonempty-dir");
        fs::create_dir_all(&dir_target)?;
        fs::write(dir_target.join("keep"), "x")?;
        assert!(write_atomic(&dir_target, "{\"fail\":1}").is_err());
        assert!(
            !root
                .join(format!(".nonempty-dir.{}.tmp", std::process::id()))
                .exists()
        );
        assert!(append_rotating(&dir_target, "fail", u64::MAX).is_err());

        fs::remove_dir_all(&root)
    }
}
