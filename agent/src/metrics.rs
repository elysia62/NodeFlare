use super::*;

#[derive(Debug, Default, Clone)]
pub(crate) struct BasicMetrics {
    pub(crate) cpu_cores: i64,
    pub(crate) cpu_model: String,
    pub(crate) os: String,
    pub(crate) kernel: String,
    pub(crate) arch: String,
    pub(crate) virtualization: String,
    pub(crate) gpu_usage: f64,
    pub(crate) gpu_model: String,
    pub(crate) gpus: Vec<GpuMetric>,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct SlowMetrics {
    pub(crate) disks: Vec<DiskMetric>,
    pub(crate) processes: i64,
    pub(crate) tcp_connections: i64,
    pub(crate) udp_connections: i64,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct CpuSample {
    pub(crate) total: u64,
    pub(crate) idle: u64,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct IoSample {
    pub(crate) rx: u64,
    pub(crate) tx: u64,
    pub(crate) read_ops: u64,
    pub(crate) read_sectors: u64,
    pub(crate) write_ops: u64,
    pub(crate) write_sectors: u64,
    pub(crate) read_millis: u64,
    pub(crate) write_millis: u64,
    pub(crate) io_millis: u64,
}

#[cfg(target_os = "linux")]
pub(crate) fn text(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

/// Runs a command and captures stdout, killing it after `timeout`.
///
/// A dedicated thread drains the pipe while we poll, so a command whose output
/// exceeds the pipe buffer is not mistaken for a hang. Without the timeout a
/// wedged child (a stuck GPU driver, an unresponsive netstat) would block the
/// sampler thread forever and silently stop telemetry.
const COMMAND_STDOUT_MAX_BYTES: u64 = 4 * 1024 * 1024;
const COMMAND_STDOUT_DRAIN_TIMEOUT: Duration = Duration::from_millis(200);

pub(crate) fn u64_to_i64(value: u64) -> i64 {
    value.min(i64::MAX as u64) as i64
}

pub(crate) fn per_second(value: u64, elapsed_seconds: f64) -> f64 {
    value as f64 / elapsed_seconds.max(0.001)
}

fn truncate_utf8(value: &mut String, max_bytes: usize) {
    if value.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
}

fn clamp_metric(value: f64, minimum: f64, maximum: f64) -> f64 {
    if value.is_finite() {
        value.clamp(minimum, maximum)
    } else {
        minimum
    }
}

fn clamp_capacity(used: &mut i64, total: &mut i64) {
    *total = (*total).max(0);
    *used = (*used).max(0);
    if *total > 0 && *used > *total {
        *used = *total;
    }
}

/// Ensures collector output always satisfies `telemetry::valid_report` bounds
/// so long mount paths, multi-GPU names, or transient `sysinfo` quirks cannot
/// cause an entire host's telemetry to be silently dropped.
pub(crate) fn sanitize_report(report: &mut Report) {
    report.cpu = clamp_metric(report.cpu, 0.0, 100.0);
    report.load1 = clamp_metric(report.load1, 0.0, 1_000_000.0);
    report.load5 = clamp_metric(report.load5, 0.0, 1_000_000.0);
    report.load15 = clamp_metric(report.load15, 0.0, 1_000_000.0);
    clamp_capacity(&mut report.mem_used, &mut report.mem_total);
    clamp_capacity(&mut report.swap_used, &mut report.swap_total);
    clamp_capacity(&mut report.disk_used, &mut report.disk_total);
    report.net_in = clamp_metric(report.net_in, 0.0, 1.0e18);
    report.net_out = clamp_metric(report.net_out, 0.0, 1.0e18);
    report.net_rx_total = report.net_rx_total.max(0);
    report.net_tx_total = report.net_tx_total.max(0);
    report.uptime = report.uptime.max(0);
    report.processes = report.processes.max(0);
    report.tcp_connections = report.tcp_connections.max(0);
    report.udp_connections = report.udp_connections.max(0);
    report.cpu_cores = report.cpu_cores.clamp(0, 1_000_000);
    report.gpu_usage = clamp_metric(report.gpu_usage, 0.0, 100.0);
    report.disk_read_bps = clamp_metric(report.disk_read_bps, 0.0, 1.0e18);
    report.disk_write_bps = clamp_metric(report.disk_write_bps, 0.0, 1.0e18);
    report.disk_read_iops = clamp_metric(report.disk_read_iops, 0.0, 1.0e12);
    report.disk_write_iops = clamp_metric(report.disk_write_iops, 0.0, 1.0e12);
    report.disk_await_ms = clamp_metric(report.disk_await_ms, 0.0, 86_400_000.0);
    report.disk_utilization = clamp_metric(report.disk_utilization, 0.0, 100.0);
    truncate_utf8(&mut report.cpu_model, 512);
    truncate_utf8(&mut report.os, 128);
    truncate_utf8(&mut report.kernel, 256);
    truncate_utf8(&mut report.arch, 64);
    truncate_utf8(&mut report.virtualization, 128);
    truncate_utf8(&mut report.gpu_model, 512);
    truncate_utf8(&mut report.agent_version, 64);
    report.disks.truncate(telemetry::AGENT_REPORT_MAX_DISKS);
    for disk in &mut report.disks {
        truncate_utf8(&mut disk.name, 128);
        truncate_utf8(&mut disk.mount_point, 512);
        clamp_capacity(&mut disk.used, &mut disk.total);
        disk.read_bps = clamp_metric(disk.read_bps, 0.0, 1.0e18);
        disk.write_bps = clamp_metric(disk.write_bps, 0.0, 1.0e18);
        disk.read_iops = clamp_metric(disk.read_iops, 0.0, 1.0e12);
        disk.write_iops = clamp_metric(disk.write_iops, 0.0, 1.0e12);
        disk.await_ms = clamp_metric(disk.await_ms, 0.0, 86_400_000.0);
        disk.utilization = clamp_metric(disk.utilization, 0.0, 100.0);
    }
    report.gpus.truncate(telemetry::AGENT_REPORT_MAX_GPUS);
    for gpu in &mut report.gpus {
        truncate_utf8(&mut gpu.model, 512);
        if let Some(usage) = gpu.usage.as_mut() {
            *usage = clamp_metric(*usage, 0.0, 100.0);
        }
        clamp_capacity(&mut gpu.memory_used, &mut gpu.memory_total);
    }
}

/// Deduplicates macOS APFS and FreeBSD ZFS datasets sharing the same storage
/// container/pool so disk totals are not multiplied across sibling volumes.
#[cfg(any(target_os = "macos", target_os = "freebsd", test))]
pub(crate) fn dedupe_non_linux_disks(disks: Vec<(DiskMetric, String)>) -> Vec<DiskMetric> {
    let mut seen_containers = HashSet::new();
    let mut result = Vec::with_capacity(disks.len());
    for (disk, fs_type) in disks {
        let fs_lower = fs_type.to_ascii_lowercase();
        if fs_lower == "zfs" {
            let pool = disk
                .name
                .split('/')
                .next()
                .filter(|pool| !pool.is_empty())
                .unwrap_or(disk.name.as_str());
            if !seen_containers.insert(format!("zfs:{pool}")) {
                continue;
            }
        } else if fs_lower == "apfs" {
            // macOS mounts `/` and `/System/Volumes/Data` (plus VM/Preboot/Update)
            // from the same APFS container with identical capacity. Deduplicate
            // by container capacity + available space and skip system helper volumes.
            if disk.mount_point.starts_with("/System/Volumes/")
                && disk.mount_point != "/System/Volumes/Data"
            {
                continue;
            }
            let free = disk.total.saturating_sub(disk.used);
            if !seen_containers.insert(format!("apfs:{}:{}", disk.total, free)) {
                continue;
            }
        }
        result.push(disk);
    }
    result
}

pub(crate) fn output_with_timeout(
    mut process: Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    #[cfg(unix)]
    process.process_group(0);
    let mut child = process
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let (tx, rx) = mpsc::sync_channel(1);
    if let Some(pipe) = child.stdout.take() {
        let _ = thread::Builder::new()
            .name("nodeflare-cmd-read".to_string())
            .spawn(move || {
                let mut buffer = Vec::new();
                let _ = pipe.take(COMMAND_STDOUT_MAX_BYTES).read_to_end(&mut buffer);
                let _ = tx.send(buffer);
            });
    } else {
        let _ = tx.send(Vec::new());
    }
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= timeout => {
                terminate_process_tree(&mut child);
                break None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(_) => {
                terminate_process_tree(&mut child);
                break None;
            }
        }
    };
    let status = status?;
    let stdout = rx
        .recv_timeout(COMMAND_STDOUT_DRAIN_TIMEOUT)
        .unwrap_or_default();
    Some(std::process::Output {
        status,
        stdout,
        stderr: Vec::new(),
    })
}

pub(crate) fn terminate_process_tree(child: &mut Child) {
    #[cfg(target_os = "linux")]
    {
        if let Ok(pid) = i32::try_from(child.id())
            && pid > 0
        {
            // SAFETY: child was spawned in its own process group (`process_group(0)`),
            // and `pid > 0` targets only that process group without forking `/bin/kill`.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let group = format!("-{}", child.id());
        let _ = Command::new("kill")
            .args(["-KILL", "--", group.as_str()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub(crate) fn command(name: &str, args: &[&str]) -> String {
    let mut process = Command::new(name);
    process.args(args);
    output_with_timeout(process, COMMAND_TIMEOUT)
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
pub(crate) fn cpu_sample() -> CpuSample {
    let line = text("/proc/stat").lines().next().unwrap_or("").to_string();
    let values = line
        .split_whitespace()
        .skip(1)
        .filter_map(|value| value.parse::<u64>().ok())
        .collect::<Vec<_>>();
    // Per Linux proc(5), `user` (0) and `nice` (1) already include `guest` (8)
    // and `guest_nice` (9); sum only the first 8 columns to avoid double-counting.
    CpuSample {
        total: values.iter().take(8).sum(),
        idle: values.get(3).copied().unwrap_or(0) + values.get(4).copied().unwrap_or(0),
    }
}

pub(crate) fn selected_interface(name: &str, filter: &str) -> bool {
    let name = name.trim();
    if name.is_empty() {
        return false;
    }
    let mut has_include = false;
    let mut included = false;
    for pattern in filter
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if let Some(pattern) = pattern
            .strip_prefix('!')
            .or_else(|| pattern.strip_prefix('-'))
        {
            if !pattern.is_empty() && wildcard_match(pattern, name) {
                return false;
            }
        } else {
            has_include = true;
            included |= wildcard_match(pattern, name);
        }
    }
    // Explicit includes can select a bridge; automatic selection avoids double counting.
    if has_include {
        return included;
    }
    let lower = name.to_ascii_lowercase();
    !lower.contains("loopback")
        && ![
            "lo",
            "br",
            "cni",
            "docker",
            "podman",
            "flannel",
            "veth",
            "virbr",
            "vmbr",
            "tap",
            "fwbr",
            "fwpr",
            "tun",
            "wg",
            "tailscale",
            "zt",
            "utun",
            "awdl",
            "llw",
            "pflog",
            "enc",
            "epair",
        ]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

pub(crate) fn wildcard_match(pattern: &str, value: &str) -> bool {
    let pattern = pattern.as_bytes();
    let value = value.as_bytes();
    let (mut p, mut v, mut star, mut star_value) = (0, 0, None, 0);
    while v < value.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == value[v]) {
            p += 1;
            v += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            star_value = v;
            p += 1;
        } else if let Some(star_position) = star {
            p = star_position + 1;
            star_value += 1;
            v = star_value;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(target_os = "linux")]
pub(crate) fn disk_device(name: &str) -> bool {
    let whole_nvme = name.strip_prefix("nvme").is_some_and(|rest| {
        rest.split_once('n').is_some_and(|(ctrl, ns)| {
            !ctrl.is_empty()
                && ctrl.bytes().all(|byte| byte.is_ascii_digit())
                && !ns.is_empty()
                && ns.bytes().all(|byte| byte.is_ascii_digit())
        })
    });
    let whole_mmc = name
        .strip_prefix("mmcblk")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()));
    ((name.starts_with("sd") || name.starts_with("vd") || name.starts_with("xvd"))
        && name
            .chars()
            .last()
            .is_some_and(|value| value.is_ascii_alphabetic()))
        || whole_nvme
        || whole_mmc
}

#[cfg(target_os = "linux")]
pub(crate) fn io_sample(filter: &str) -> IoSample {
    let mut sample = IoSample::default();
    for line in text("/proc/net/dev")
        .lines()
        .filter(|line| line.contains(':'))
    {
        let Some((name, values)) = line.split_once(':') else {
            continue;
        };
        if !selected_interface(name.trim(), filter) {
            continue;
        }
        let fields = values.split_whitespace().collect::<Vec<_>>();
        sample.rx = sample
            .rx
            .saturating_add(fields.first().and_then(|v| v.parse().ok()).unwrap_or(0));
        sample.tx = sample
            .tx
            .saturating_add(fields.get(8).and_then(|v| v.parse().ok()).unwrap_or(0));
    }
    for line in text("/proc/diskstats").lines() {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 13 || !disk_device(fields[2]) {
            continue;
        }
        sample.read_ops = sample
            .read_ops
            .saturating_add(fields[3].parse().unwrap_or(0));
        sample.read_sectors = sample
            .read_sectors
            .saturating_add(fields[5].parse().unwrap_or(0));
        sample.write_ops = sample
            .write_ops
            .saturating_add(fields[7].parse().unwrap_or(0));
        sample.write_sectors = sample
            .write_sectors
            .saturating_add(fields[9].parse().unwrap_or(0));
        sample.read_millis = sample
            .read_millis
            .saturating_add(fields[6].parse().unwrap_or(0));
        sample.write_millis = sample
            .write_millis
            .saturating_add(fields[10].parse().unwrap_or(0));
        sample.io_millis = sample
            .io_millis
            .saturating_add(fields[12].parse().unwrap_or(0));
    }
    sample
}

#[cfg(target_os = "linux")]
pub(crate) fn mem_value(contents: &str, key: &str) -> i64 {
    contents
        .lines()
        .find(|line| line.starts_with(key))
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse::<u64>().ok())
        .map_or(0, |value| u64_to_i64(value.saturating_mul(1024)))
}

#[cfg(target_os = "linux")]
pub(crate) struct MemorySample {
    pub(crate) total: i64,
    pub(crate) used: i64,
    pub(crate) swap_total: i64,
    pub(crate) swap_used: i64,
}

#[cfg(target_os = "linux")]
pub(crate) fn memory_sample(contents: &str) -> MemorySample {
    let total = mem_value(contents, "MemTotal:");
    let free = mem_value(contents, "MemFree:");
    let reclaimable = free
        .saturating_add(mem_value(contents, "Cached:"))
        .saturating_add(mem_value(contents, "SReclaimable:"))
        .saturating_add(mem_value(contents, "Buffers:"));
    // Komari's default Linux/htop calculation excludes reclaimable caches but
    // includes shared memory. MemAvailable uses a different kernel estimate.
    let used = total
        .saturating_sub(if reclaimable <= total {
            reclaimable
        } else {
            free
        })
        .saturating_add(mem_value(contents, "Shmem:"))
        .clamp(0, total);
    let swap_total = mem_value(contents, "SwapTotal:");
    let swap_free = mem_value(contents, "SwapFree:");
    let swap_deductions = swap_free.saturating_add(mem_value(contents, "SwapCached:"));
    let swap_used = swap_total
        .saturating_sub(if swap_deductions <= swap_total {
            swap_deductions
        } else {
            swap_free
        })
        .clamp(0, swap_total);
    MemorySample {
        total,
        used,
        swap_total,
        swap_used,
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn file_line_count(path: &str) -> i64 {
    text(path).lines().skip(1).count() as i64
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "freebsd"))]
pub(crate) fn connection_counts_from_netstat(output: &str) -> (i64, i64) {
    output.lines().fold((0_i64, 0_i64), |(tcp, udp), line| {
        let protocol = line
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if protocol.starts_with("tcp") {
            (tcp.saturating_add(1), udp)
        } else if protocol.starts_with("udp") {
            (tcp, udp.saturating_add(1))
        } else {
            (tcp, udp)
        }
    })
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "freebsd"))]
pub(crate) fn connection_counts() -> (i64, i64) {
    let mut process = Command::new("netstat");
    process.args(["-an"]);
    output_with_timeout(process, COMMAND_TIMEOUT)
        .filter(|output| output.status.success())
        .map(|output| connection_counts_from_netstat(&String::from_utf8_lossy(&output.stdout)))
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
pub(crate) fn disk_usage() -> Vec<DiskMetric> {
    use std::os::unix::fs::MetadataExt;

    let mounts = text("/proc/self/mounts");
    let disks = disk_mounts(&mounts).filter_map(|(name, mount_point)| {
        // Ignore file bind mounts such as a container's /etc/hosts.
        let metadata = fs::metadata(&mount_point).ok()?;
        if !metadata.is_dir() {
            return None;
        }
        let (total, used) = filesystem_space(&mount_point)?;
        Some((
            metadata.dev(),
            DiskMetric {
                name,
                mount_point,
                used,
                total,
                ..DiskMetric::default()
            },
        ))
    });
    // Bind mounts and /dev/mapper aliases may name the same filesystem
    // differently. Deduplicate its kernel device ID before summing capacity.
    dedupe_disks(dedupe_disks_by(disks))
}

#[cfg(target_os = "linux")]
pub(crate) fn disk_mounts(contents: &str) -> impl Iterator<Item = (String, String)> + '_ {
    pub(crate) fn unescape(value: &str) -> String {
        value
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\")
    }
    contents.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        let source = unescape(fields.next()?);
        let mount_point = unescape(fields.next()?);
        let filesystem = fields.next()?;
        if (!source.starts_with('/') && source.contains(':'))
            || source.starts_with("//")
            || excluded_filesystem(filesystem, &mount_point)
            || (mount_point != "/" && container_device(&source))
        {
            return None;
        }
        Some((source, mount_point))
    })
}

#[cfg(target_os = "linux")]
fn container_device(source: &str) -> bool {
    let Some(name) = source.strip_prefix("/dev/mapper/docker-") else {
        return false;
    };
    let Some((device, remaining)) = name.split_once('-') else {
        return false;
    };
    let Some((major, minor)) = device.split_once(':') else {
        return false;
    };
    let Some((inode, container)) = remaining.split_once('-') else {
        return false;
    };
    // Docker's thin devices use docker-MAJOR:MINOR-INODE-CONTAINER. Do not
    // exclude an ordinary LVM volume simply named docker-data or docker-pool.
    [major, minor, inode]
        .iter()
        .all(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        && !container.is_empty()
}

#[cfg(target_os = "linux")]
pub(crate) fn filesystem_space(mount_point: &str) -> Option<(i64, i64)> {
    let path = std::ffi::CString::new(mount_point).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is NUL-terminated and stat points to writable storage of the
    // platform's statvfs type, including both glibc and musl layouts.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: statvfs returned success and initialized stat.
    let stat = unsafe { stat.assume_init() };
    let block_size = u128::from(if stat.f_frsize == 0 {
        stat.f_bsize
    } else {
        stat.f_frsize
    });
    let total = (u128::from(stat.f_blocks) * block_size).min(i64::MAX as u128) as i64;
    let used = (u128::from(stat.f_blocks.saturating_sub(stat.f_bfree)) * block_size)
        .min(i64::MAX as u128) as i64;
    (total > 0).then_some((total, used))
}

#[cfg(target_os = "linux")]
pub(crate) fn excluded_filesystem(filesystem: &str, mount_point: &str) -> bool {
    // Remote/autofs mounts can block indefinitely while their server is down.
    if matches!(
        filesystem,
        "nfs"
            | "nfs4"
            | "cifs"
            | "smb3"
            | "autofs"
            | "9p"
            | "ceph"
            | "afs"
            | "fuse.sshfs"
            | "fuse.glusterfs"
            | "fuse.rclone"
            | "fuse.s3fs"
    ) {
        return true;
    }
    let mount_point = mount_point.to_ascii_lowercase();
    // Keep the root filesystem visible even when a container reports it as overlay.
    if mount_point == "/" {
        return false;
    }
    let filesystem = filesystem.to_ascii_lowercase();
    [
        "tmpfs",
        "devtmpfs",
        "devpts",
        "proc",
        "sysfs",
        "cgroup",
        "cgroup2",
        "overlay",
        "fuse.overlayfs",
        "fuse.fuse-overlayfs",
        "squashfs",
        "efivarfs",
        "pstore",
        "mqueue",
        "hugetlbfs",
        "debugfs",
        "fusectl",
    ]
    .iter()
    .any(|value| filesystem == *value || filesystem.starts_with(&format!("{value}.")))
        || ["/proc", "/sys", "/run", "/dev"]
            .iter()
            .any(|prefix| mount_point == *prefix || mount_point.starts_with(&format!("{prefix}/")))
        || container_storage_mount(&mount_point)
}

#[cfg(target_os = "linux")]
fn container_storage_mount(mount_point: &str) -> bool {
    let parts = mount_point.split('/').collect::<Vec<_>>();
    parts.windows(2).any(|pair| {
        // Match driver internals even when Docker uses a custom data-root.
        matches!(pair[0], "overlay2" | "overlay" | "aufs")
            || (pair[0] == "devicemapper" && pair[1] == "mnt")
            || pair[0].starts_with("io.containerd.snapshotter.v1.")
    }) || parts.windows(3).any(|triple| {
        // Keep the backing /var/lib/docker partition; ignore container mounts
        // and volume bindings below it, including rootless Docker storage.
        triple[0] == "docker" && matches!(triple[1], "containers" | "volumes")
    })
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn disk_identity(name: &str) -> String {
    let name = name.trim();
    // ZFS reports datasets as pool/dataset. Keep ordinary absolute paths and
    // remote sources separate because their slash is part of the path.
    if !name.starts_with('/') && !name.contains(':') && name.contains('/') {
        return name.split('/').next().unwrap_or(name).to_string();
    }
    name.to_string()
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn dedupe_disks(disks: impl IntoIterator<Item = DiskMetric>) -> Vec<DiskMetric> {
    dedupe_disks_by(
        disks
            .into_iter()
            .map(|disk| (disk_identity(&disk.name), disk)),
    )
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn dedupe_disks_by<K: std::hash::Hash + Eq>(
    disks: impl IntoIterator<Item = (K, DiskMetric)>,
) -> Vec<DiskMetric> {
    let mut unique = HashMap::<K, DiskMetric>::new();
    for (key, disk) in disks {
        let replace = unique.get(&key).is_none_or(|current| {
            disk.total > current.total
                || (disk.total == current.total
                    && disk.mount_point.len() < current.mount_point.len())
        });
        if replace {
            unique.insert(key, disk);
        }
    }
    let mut disks = unique.into_values().collect::<Vec<_>>();
    disks.sort_by(|left, right| left.mount_point.cmp(&right.mount_point));
    disks
}

#[cfg(target_os = "linux")]
pub(crate) fn os_name() -> String {
    text("/etc/os-release")
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        .map_or_else(
            || command("uname", &["-s"]),
            |value| value.trim_matches('"').to_string(),
        )
}

#[cfg(target_os = "linux")]
pub(crate) fn cpu_model() -> String {
    text("/proc/cpuinfo")
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            matches!(key.trim(), "model name" | "Hardware").then(|| value.trim().to_string())
        })
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
pub(crate) struct Collector {
    pub(crate) previous_cpu: CpuSample,
    pub(crate) previous_io: IoSample,
    pub(crate) previous_at: Instant,
    pub(crate) network_interface: String,
    pub(crate) basic: BasicMetrics,
    pub(crate) basic_at: Instant,
    pub(crate) gpu_at: Instant,
    pub(crate) slow: SlowMetrics,
    pub(crate) slow_at: Instant,
    pub(crate) public_ip: PublicIpProbe,
}

#[cfg(target_os = "linux")]
impl Collector {
    pub(crate) fn new(config: &RuntimeConfig) -> Result<Self> {
        let mut collector = Self {
            previous_cpu: cpu_sample(),
            previous_io: io_sample(&config.network_interface),
            previous_at: Instant::now(),
            network_interface: config.network_interface.clone(),
            basic: BasicMetrics::default(),
            basic_at: Instant::now(),
            gpu_at: Instant::now(),
            slow: SlowMetrics::default(),
            slow_at: Instant::now(),
            public_ip: PublicIpProbe::default(),
        };
        collector.refresh_basic();
        collector.refresh_slow();
        Ok(collector)
    }

    pub(crate) fn refresh_basic(&mut self) {
        let gpus = gpu_info();
        self.basic = BasicMetrics {
            cpu_cores: thread::available_parallelism().map_or(1, |value| value.get() as i64),
            cpu_model: cpu_model(),
            os: os_name(),
            kernel: command("uname", &["-r"]),
            arch: env::consts::ARCH.to_string(),
            virtualization: command("systemd-detect-virt", &[]),
            gpu_usage: average_gpu_usage(&gpus),
            gpu_model: gpus
                .iter()
                .map(|gpu| gpu.model.as_str())
                .collect::<Vec<_>>()
                .join(" · "),
            gpus,
        };
        self.basic_at = Instant::now();
        self.gpu_at = Instant::now();
    }

    pub(crate) fn refresh_slow(&mut self) {
        let processes = fs::read_dir("/proc").map_or(0, |items| {
            items
                .filter_map(std::result::Result::ok)
                .filter(|item| {
                    item.file_name()
                        .to_string_lossy()
                        .chars()
                        .all(|ch| ch.is_ascii_digit())
                })
                .count() as i64
        });
        self.slow = SlowMetrics {
            disks: disk_usage(),
            processes,
            tcp_connections: file_line_count("/proc/net/tcp") + file_line_count("/proc/net/tcp6"),
            udp_connections: file_line_count("/proc/net/udp") + file_line_count("/proc/net/udp6"),
        };
        self.slow_at = Instant::now();
    }

    pub(crate) fn collect(
        &mut self,
        config: &RuntimeConfig,
        latency_results: Vec<LatencyResult>,
        timestamp: i64,
    ) -> Report {
        let sampled_at = Instant::now();
        let elapsed = sampled_at
            .saturating_duration_since(self.previous_at)
            .as_secs_f64()
            .max(0.001);
        let cpu_now = cpu_sample();
        let io_now = io_sample(&config.network_interface);
        let total = cpu_now.total.saturating_sub(self.previous_cpu.total);
        let idle = cpu_now.idle.saturating_sub(self.previous_cpu.idle);
        let cpu = if total == 0 {
            0.0
        } else {
            (total.saturating_sub(idle)) as f64 * 100.0 / total as f64
        };
        let interface_changed = self.network_interface != config.network_interface;
        let io_before = if interface_changed {
            io_now
        } else {
            self.previous_io
        };
        self.previous_cpu = cpu_now;
        self.previous_io = io_now;
        self.previous_at = sampled_at;
        self.network_interface.clone_from(&config.network_interface);

        if self.basic_at.elapsed() >= BASIC_INFO_REFRESH_INTERVAL {
            self.refresh_basic();
        }
        if self.gpu_at.elapsed() >= GPU_METRICS_REFRESH_INTERVAL {
            self.refresh_gpu_metrics();
        }
        if self.slow_at.elapsed() >= SLOW_METRICS_REFRESH_INTERVAL {
            self.refresh_slow();
        }
        self.public_ip.refresh();

        let memory = memory_sample(&text("/proc/meminfo"));
        let loads = text("/proc/loadavg")
            .split_whitespace()
            .take(3)
            .filter_map(|value| value.parse::<f64>().ok())
            .collect::<Vec<_>>();
        let uptime = text("/proc/uptime")
            .split_whitespace()
            .next()
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or(0.0) as i64;
        let processes = self.slow.processes;
        let disks = self.slow.disks.clone();
        let disk_used = disks
            .iter()
            .fold(0_i64, |acc, disk| acc.saturating_add(disk.used));
        let disk_total = disks
            .iter()
            .fold(0_i64, |acc, disk| acc.saturating_add(disk.total));
        let tcp_connections = self.slow.tcp_connections;
        let udp_connections = self.slow.udp_connections;
        let read_ops = io_now.read_ops.saturating_sub(io_before.read_ops);
        let write_ops = io_now.write_ops.saturating_sub(io_before.write_ops);
        let total_ops = read_ops.saturating_add(write_ops);
        let io_wait = io_now
            .read_millis
            .saturating_sub(io_before.read_millis)
            .saturating_add(io_now.write_millis.saturating_sub(io_before.write_millis));
        let elapsed_ms = elapsed * 1000.0;

        let mut report = Report {
            timestamp,
            cpu,
            load1: loads.first().copied().unwrap_or(0.0),
            load5: loads.get(1).copied().unwrap_or(0.0),
            load15: loads.get(2).copied().unwrap_or(0.0),
            mem_used: memory.used,
            mem_total: memory.total,
            swap_used: memory.swap_used,
            swap_total: memory.swap_total,
            disk_used,
            disk_total,
            net_in: per_second(io_now.rx.saturating_sub(io_before.rx), elapsed),
            net_out: per_second(io_now.tx.saturating_sub(io_before.tx), elapsed),
            net_rx_total: io_now.rx.min(i64::MAX as u64) as i64,
            net_tx_total: io_now.tx.min(i64::MAX as u64) as i64,
            uptime,
            processes,
            tcp_connections,
            udp_connections,
            cpu_cores: self.basic.cpu_cores,
            cpu_model: self.basic.cpu_model.clone(),
            os: self.basic.os.clone(),
            kernel: self.basic.kernel.clone(),
            arch: self.basic.arch.clone(),
            virtualization: self.basic.virtualization.clone(),
            gpu_usage: self.basic.gpu_usage,
            gpu_model: self.basic.gpu_model.clone(),
            agent_version: VERSION.to_string(),
            ip_v4: self.public_ip.v4().unwrap_or_default(),
            ip_v6: self.public_ip.v6().unwrap_or_default(),
            disk_read_bps: per_second(
                io_now
                    .read_sectors
                    .saturating_sub(io_before.read_sectors)
                    .saturating_mul(512),
                elapsed,
            ),
            disk_write_bps: per_second(
                io_now
                    .write_sectors
                    .saturating_sub(io_before.write_sectors)
                    .saturating_mul(512),
                elapsed,
            ),
            disk_read_iops: per_second(read_ops, elapsed),
            disk_write_iops: per_second(write_ops, elapsed),
            disk_await_ms: if total_ops == 0 {
                0.0
            } else {
                io_wait as f64 / total_ops as f64
            },
            disk_utilization: if elapsed_ms <= 0.0 {
                0.0
            } else {
                (io_now.io_millis.saturating_sub(io_before.io_millis) as f64 * 100.0 / elapsed_ms)
                    .clamp(0.0, 100.0)
            },
            disks,
            gpus: self.basic.gpus.clone(),
            latency_results,
        };
        sanitize_report(&mut report);
        report
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "freebsd"))]
pub(crate) struct Collector {
    pub(crate) system: System,
    pub(crate) networks: Networks,
    pub(crate) disks: Disks,
    pub(crate) previous_at: Instant,
    pub(crate) basic: BasicMetrics,
    pub(crate) basic_at: Instant,
    pub(crate) gpu_at: Instant,
    pub(crate) slow: SlowMetrics,
    pub(crate) slow_at: Instant,
    pub(crate) public_ip: PublicIpProbe,
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "freebsd"))]
impl Collector {
    pub(crate) fn new(_config: &RuntimeConfig) -> Result<Self> {
        let mut collector = Self {
            system: System::new_all()?,
            networks: Networks::new_with_refreshed_list()?,
            disks: Disks::new_with_refreshed_list()?,
            previous_at: Instant::now(),
            basic: BasicMetrics::default(),
            basic_at: Instant::now(),
            gpu_at: Instant::now(),
            slow: SlowMetrics::default(),
            slow_at: Instant::now(),
            public_ip: PublicIpProbe::default(),
        };
        collector.refresh_basic();
        collector.refresh_slow();
        Ok(collector)
    }

    pub(crate) fn refresh_basic(&mut self) {
        let gpus = gpu_info();
        self.basic = BasicMetrics {
            cpu_cores: self.system.cpus().len().max(1) as i64,
            cpu_model: self
                .system
                .cpus()
                .first()
                .map(|cpu| cpu.brand().to_string())
                .unwrap_or_default(),
            os: System::long_os_version().unwrap_or_else(|_| env::consts::OS.to_string()),
            kernel: System::kernel_version().unwrap_or_default(),
            arch: env::consts::ARCH.to_string(),
            virtualization: String::new(),
            gpu_usage: average_gpu_usage(&gpus),
            gpu_model: gpus
                .iter()
                .map(|gpu| gpu.model.as_str())
                .collect::<Vec<_>>()
                .join(" · "),
            gpus,
        };
        self.basic_at = Instant::now();
        self.gpu_at = Instant::now();
    }

    pub(crate) fn refresh_slow(&mut self) {
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().without_tasks(),
        );
        self.disks.refresh(true);
        #[cfg(target_os = "windows")]
        let root = format!(
            "{}\\",
            env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string())
        );
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        let root = "/".to_string();
        let raw_disks = self
            .disks
            .iter()
            .filter(|disk| !disk.is_removable())
            .map(|disk| {
                let total = disk.total_space();
                (
                    DiskMetric {
                        name: disk.name().to_string_lossy().to_string(),
                        mount_point: disk.mount_point().to_string_lossy().to_string(),
                        used: u64_to_i64(total.saturating_sub(disk.available_space())),
                        total: u64_to_i64(total),
                        ..DiskMetric::default()
                    },
                    disk.file_system().to_string_lossy().to_string(),
                )
            })
            .collect::<Vec<_>>();
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        let mut disks = dedupe_non_linux_disks(raw_disks);
        #[cfg(target_os = "windows")]
        let mut disks = raw_disks
            .into_iter()
            .map(|(disk, _)| disk)
            .collect::<Vec<_>>();
        disks.sort_by_key(|disk| (disk.mount_point != root, disk.mount_point.clone()));
        let (tcp_connections, udp_connections) = connection_counts();
        self.slow = SlowMetrics {
            disks,
            processes: self.system.processes().len() as i64,
            tcp_connections,
            udp_connections,
        };
        self.slow_at = Instant::now();
    }

    pub(crate) fn collect(
        &mut self,
        config: &RuntimeConfig,
        latency_results: Vec<LatencyResult>,
        timestamp: i64,
    ) -> Report {
        let sampled_at = Instant::now();
        let elapsed = sampled_at
            .saturating_duration_since(self.previous_at)
            .as_secs_f64()
            .max(0.001);
        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        self.networks.refresh(true);
        self.previous_at = sampled_at;
        if self.basic_at.elapsed() >= BASIC_INFO_REFRESH_INTERVAL {
            self.refresh_basic();
        }
        if self.gpu_at.elapsed() >= GPU_METRICS_REFRESH_INTERVAL {
            self.refresh_gpu_metrics();
        }
        if self.slow_at.elapsed() >= SLOW_METRICS_REFRESH_INTERVAL {
            self.refresh_slow();
        }
        self.public_ip.refresh();

        let disk_metrics = self.slow.disks.clone();
        let tcp_connections = self.slow.tcp_connections;
        let udp_connections = self.slow.udp_connections;

        let mut net_in = 0_u64;
        let mut net_out = 0_u64;
        let mut net_rx_total = 0_u64;
        let mut net_tx_total = 0_u64;
        for (name, network) in &self.networks {
            if !selected_interface(&name.to_string_lossy(), &config.network_interface) {
                continue;
            }
            net_in = net_in.saturating_add(network.received());
            net_out = net_out.saturating_add(network.transmitted());
            net_rx_total = net_rx_total.saturating_add(network.total_received());
            net_tx_total = net_tx_total.saturating_add(network.total_transmitted());
        }
        // Windows does not provide a Unix load average.
        let load = System::load_average().unwrap_or_default();
        let mut report = Report {
            timestamp,
            cpu: self.system.global_cpu_usage() as f64,
            load1: load.one,
            load5: load.five,
            load15: load.fifteen,
            mem_used: u64_to_i64(
                self.system
                    .total_memory()
                    .saturating_sub(self.system.available_memory()),
            ),
            mem_total: u64_to_i64(self.system.total_memory()),
            swap_used: u64_to_i64(self.system.used_swap()),
            swap_total: u64_to_i64(self.system.total_swap()),
            disk_used: disk_metrics
                .iter()
                .fold(0_i64, |acc, disk| acc.saturating_add(disk.used)),
            disk_total: disk_metrics
                .iter()
                .fold(0_i64, |acc, disk| acc.saturating_add(disk.total)),
            net_in: per_second(net_in, elapsed),
            net_out: per_second(net_out, elapsed),
            net_rx_total: u64_to_i64(net_rx_total),
            net_tx_total: u64_to_i64(net_tx_total),
            uptime: u64_to_i64(System::uptime().unwrap_or_default()),
            processes: self.slow.processes,
            tcp_connections,
            udp_connections,
            cpu_cores: self.basic.cpu_cores,
            cpu_model: self.basic.cpu_model.clone(),
            os: self.basic.os.clone(),
            kernel: self.basic.kernel.clone(),
            arch: self.basic.arch.clone(),
            virtualization: self.basic.virtualization.clone(),
            gpu_usage: self.basic.gpu_usage,
            gpu_model: self.basic.gpu_model.clone(),
            agent_version: VERSION.to_string(),
            ip_v4: self.public_ip.v4().unwrap_or_default(),
            ip_v6: self.public_ip.v6().unwrap_or_default(),
            disk_read_bps: 0.0,
            disk_write_bps: 0.0,
            disk_read_iops: 0.0,
            disk_write_iops: 0.0,
            disk_await_ms: 0.0,
            disk_utilization: 0.0,
            disks: disk_metrics,
            gpus: self.basic.gpus.clone(),
            latency_results,
        };
        sanitize_report(&mut report);
        report
    }
}

impl Collector {
    pub(crate) fn refresh_gpu_metrics(&mut self) {
        self.gpu_at = Instant::now();
        // Unsupported devices are rediscovered with basic info, not every sample.
        if !self
            .basic
            .gpus
            .iter()
            .any(|gpu| gpu.usage.is_some() || gpu.memory_total > 0)
        {
            return;
        }
        let detailed = nvidia_gpu_info();
        if detailed.is_empty() {
            return;
        }
        self.basic.gpu_usage = average_gpu_usage(&detailed);
        self.basic.gpu_model = detailed
            .iter()
            .map(|gpu| gpu.model.as_str())
            .collect::<Vec<_>>()
            .join(" · ");
        self.basic.gpus = detailed;
    }
}
