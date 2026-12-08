//! Latency probing: target validation, resolution and TCP/ICMP measurement.
//!
//! Kept free of `cfg`-gated items so the same probes run on every platform the
//! Agent supports.

use super::*;

pub(crate) use telemetry::probe::{is_public_probe_ip, valid_probe_host};

pub(crate) fn resolve_public_probe_address(host: &str, port: u16) -> Option<SocketAddr> {
    let addresses = (host, port)
        .to_socket_addrs()
        .ok()?
        .filter(|address| is_public_probe_ip(address.ip()))
        .collect::<Vec<_>>();
    addresses
        .iter()
        .find(|address| address.is_ipv4())
        .or_else(|| addresses.first())
        .copied()
}

pub(crate) fn parse_probe_target(value: &str, port: Option<u16>) -> Option<(String, u16)> {
    let raw = value.trim();
    if raw.is_empty()
        || raw.len() > 60
        || raw.contains("://")
        || raw
            .chars()
            .any(|character| character.is_whitespace() || "/@?#\\[]".contains(character))
        || raw.contains(':')
    {
        return None;
    }
    let port = port.unwrap_or(443);
    (port > 0 && valid_probe_host(raw)).then(|| (raw.to_ascii_lowercase(), port))
}

pub(crate) fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[middle - 1] + values[middle]) / 2.0
    } else {
        values[middle]
    }
}

pub(crate) fn tcp_latency_probe(target: &str, port: Option<i64>) -> (f64, f64) {
    if target.trim().is_empty() {
        return (-1.0, -1.0);
    }
    let Some(port) = port.and_then(|value| u16::try_from(value).ok()) else {
        return (-1.0, 100.0);
    };
    let Some((host, port)) = parse_probe_target(target, Some(port)) else {
        return (-1.0, 100.0);
    };
    let Some(address) = resolve_public_probe_address(&host, port) else {
        return (-1.0, 100.0);
    };
    tcp_latency_probe_address(&address)
}

pub(crate) fn tcp_latency_probe_address(address: &SocketAddr) -> (f64, f64) {
    let mut latencies = Vec::with_capacity(PROBE_ATTEMPTS);
    for _ in 0..PROBE_ATTEMPTS {
        let started = Instant::now();
        if TcpStream::connect_timeout(address, PROBE_TIMEOUT).is_ok() {
            latencies.push(started.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let loss = (PROBE_ATTEMPTS - latencies.len()) as f64 * 100.0 / PROBE_ATTEMPTS as f64;
    if latencies.is_empty() {
        (-1.0, loss)
    } else {
        (median(&mut latencies), loss)
    }
}

pub(crate) fn ping_latency(output: &str) -> Option<f64> {
    if let Some((offset, sub_ms)) = output
        .find("time=")
        .map(|index| (index + 5, false))
        .or_else(|| output.find("time<").map(|index| (index + 5, true)))
    {
        if sub_ms {
            return Some(0.5);
        }
        let value = output[offset..]
            .chars()
            .take_while(|character| character.is_ascii_digit() || *character == '.')
            .collect::<String>();
        return value.parse().ok();
    }
    // Non-English Windows `ping.exe` localizes `time=` (e.g. `时间=12ms`, `时间<1ms`,
    // `Zeit=12ms`). Match tokens ending in `ms` on reply lines containing `TTL=`
    // so summary lines (`最短 = 12ms, 最长 = ...`) are never mistaken for replies.
    let lower = output.to_ascii_lowercase();
    if !lower.contains("ttl=") {
        return None;
    }
    for token in output.split_whitespace() {
        let lower_token = token.to_ascii_lowercase();
        let Some(before_ms) = lower_token.strip_suffix("ms") else {
            continue;
        };
        if let Some((_, raw)) = before_ms.rsplit_once('<')
            && !raw.is_empty()
            && raw
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
        {
            return Some(0.5);
        }
        if let Some((_, raw)) = before_ms.rsplit_once('=')
            && !raw.is_empty()
            && let Ok(parsed) = raw.parse::<f64>()
        {
            return Some(parsed);
        }
    }
    None
}

pub(crate) fn ping_latencies(output: &str) -> Vec<f64> {
    output.lines().filter_map(ping_latency).collect()
}

pub(crate) fn icmp_latency_probe(target: &str) -> (f64, f64) {
    let host = target.trim();
    let Some((host, _)) = parse_probe_target(host, None) else {
        return (-1.0, 100.0);
    };
    let Some(address) = resolve_public_probe_address(&host, 443) else {
        return (-1.0, 100.0);
    };
    let destination = address.ip().to_string();
    #[cfg(target_os = "macos")]
    let program = if address.is_ipv6() { "ping6" } else { "ping" };
    #[cfg(not(target_os = "macos"))]
    let program = "ping";
    let mut ping = Command::new(program);
    #[cfg(unix)]
    ping.env("LC_ALL", "C");
    #[cfg(target_os = "linux")]
    ping.args(["-n", "-c", "4", "-W", "1", destination.as_str()]);
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    ping.args(["-n", "-c", "4", "-W", "1000", destination.as_str()]);
    #[cfg(target_os = "windows")]
    ping.args(["-n", "4", "-w", "1000", destination.as_str()]);
    let Some(output) = output_with_timeout(ping, Duration::from_secs(6)) else {
        return (-1.0, 100.0);
    };
    let mut latencies = ping_latencies(&String::from_utf8_lossy(&output.stdout));
    latencies.truncate(PROBE_ATTEMPTS);
    let loss = (PROBE_ATTEMPTS - latencies.len()) as f64 * 100.0 / PROBE_ATTEMPTS as f64;
    if latencies.is_empty() {
        (-1.0, loss)
    } else {
        (median(&mut latencies), loss)
    }
}

pub(crate) fn execute_latency_task(task: LatencyTask) -> LatencyResult {
    let (latency_ms, packet_loss) = match task.task_type.as_str() {
        "tcp" => tcp_latency_probe(&task.target, task.port),
        "icmp" => icmp_latency_probe(&task.target),
        _ => (-1.0, 100.0),
    };
    LatencyResult {
        task_id: task.id,
        timestamp: unix_timestamp(),
        latency_ms,
        packet_loss,
    }
}
