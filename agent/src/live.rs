use super::*;

pub(crate) struct LiveSender {
    pending: (Mutex<VecDeque<Report>>, Condvar),
    send_interval: Mutex<Duration>,
    persisted_through: AtomicI64,
    remote_config: Mutex<Option<RemoteConfig>>,
    stats: Arc<runtime_stats::RuntimeStats>,
    rejected: Mutex<Vec<i64>>,
}

impl LiveSender {
    fn new(collect_interval: u64, stats: Arc<runtime_stats::RuntimeStats>) -> Self {
        Self {
            pending: (Mutex::new(VecDeque::new()), Condvar::new()),
            send_interval: Mutex::new(live_batch_interval(collect_interval)),
            persisted_through: AtomicI64::new(0),
            remote_config: Mutex::new(None),
            stats,
            rejected: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn start(
        config: &RuntimeConfig,
        clock: SharedClock,
        stats: Arc<runtime_stats::RuntimeStats>,
    ) -> Result<Arc<Self>> {
        let endpoint = live_endpoint(&config.endpoint)?;
        let token = config.token.clone();
        let remote_control = config.remote_control;
        let sender = Arc::new(Self::new(config.collect_interval, stats));
        let worker = Arc::clone(&sender);
        thread::Builder::new()
            .name("nodeflare-live".to_string())
            .spawn(move || worker.run(&endpoint, &token, remote_control, &clock))?;
        Ok(sender)
    }

    pub(crate) fn take_rejected(&self) -> Vec<i64> {
        self.rejected
            .lock()
            .map(|mut values| std::mem::take(&mut *values))
            .unwrap_or_default()
    }

    pub(crate) fn send(&self, report: &Report) {
        let (pending, ready) = &self.pending;
        if let Ok(mut pending) = pending.lock() {
            if pending.len() >= LIVE_QUEUE_CAPACITY {
                pending.pop_front();
                self.stats.live_queue_dropped(1);
            }
            pending.push_back(report.clone());
            ready.notify_one();
        }
    }

    pub(crate) fn set_send_interval(&self, collect_interval: u64) {
        if let Ok(mut interval) = self.send_interval.lock() {
            *interval = live_batch_interval(collect_interval);
        }
        self.pending.1.notify_one();
    }

    pub(crate) fn persisted_through(&self) -> i64 {
        self.persisted_through.load(Ordering::Acquire)
    }

    pub(crate) fn take_remote_config(&self) -> Option<RemoteConfig> {
        self.remote_config
            .lock()
            .ok()
            .and_then(|mut config| config.take())
    }
}

pub(crate) fn live_batch_interval(collect_interval: u64) -> Duration {
    Duration::from_secs(collect_interval.clamp(telemetry::MIN_UPLOAD_INTERVAL, 60))
}

pub(crate) fn live_endpoint(endpoint: &str) -> Result<String> {
    let mut url = url::Url::parse(endpoint)?;
    url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
        .map_err(|_| "unsupported live endpoint scheme")?;
    let path = format!("{}/api/agent/ws", url.path().trim_end_matches('/'));
    url.set_path(&path);
    Ok(url.to_string())
}

pub(crate) type LiveSocket = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

// Keep the ID independent of the install token, network addresses and hardware.
fn instance_id(directory: &Path) -> Result<String> {
    let path = directory.join("instance-id");
    match fs::File::create_new(&path) {
        Ok(mut file) => {
            let id = format!("{:032x}", rand::random::<u128>());
            file.write_all(id.as_bytes())?;
            file.sync_all()?;
            Ok(id)
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let id = fs::read_to_string(path)?;
            if !telemetry::valid_agent_instance(&id) {
                return Err("invalid Agent instance-id".into());
            }
            Ok(id)
        }
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn connect_live(
    endpoint: &str,
    token: &str,
    remote_control: bool,
    instance: Option<&str>,
) -> Result<(LiveSocket, Option<i64>)> {
    let started_ms = unix_timestamp_millis();
    let deadline = Instant::now() + LIVE_CONNECT_TIMEOUT;
    let mut url = url::Url::parse(endpoint)?;
    let mut redirects = 0;
    let (socket, response) = loop {
        let mut request = url.as_str().into_client_request()?;
        request
            .headers_mut()
            .insert("Authorization", format!("Bearer {token}").parse()?);
        request
            .headers_mut()
            .insert("User-Agent", format!("nodeflare-agent/{VERSION}").parse()?);
        request
            .headers_mut()
            .insert(AGENT_PROTOCOL_HEADER, AGENT_PROTOCOL_VERSION.parse()?);
        request.headers_mut().insert(
            AGENT_CAPABILITIES_HEADER,
            agent_capabilities(remote_control).parse()?,
        );
        if let Some(instance) = instance {
            request
                .headers_mut()
                .insert(telemetry::AGENT_INSTANCE_HEADER, instance.parse()?);
        }
        let stream = connect_live_stream(&url, deadline)?;
        match client_tls(request, stream) {
            Ok(connected) => break connected,
            Err(tungstenite::HandshakeError::Failure(WebSocketError::Http(response)))
                if response.status() == 409 =>
            {
                return Err("Node already online or bound to another Agent (409). Use a separate node for each server or reset the Agent credentials to move it.".into());
            }
            Err(tungstenite::HandshakeError::Failure(WebSocketError::Http(response)))
                if response.status().is_redirection() && redirects < 3 =>
            {
                let location = response
                    .headers()
                    .get("location")
                    .ok_or("WebSocket redirect has no location")?
                    .to_str()?;
                let redirected = url.join(location)?;
                // Never forward the Agent token to a different origin.
                if redirected.origin() != url.origin() {
                    return Err("WebSocket redirect must stay on the configured origin".into());
                }
                url = redirected;
                redirects += 1;
            }
            Err(error) => return Err(format!("WebSocket handshake failed: {error}").into()),
        }
    };
    let ended_ms = unix_timestamp_millis();
    let clock_offset_ms = response
        .headers()
        .get("date")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| clock_offset_from_http_date(value, started_ms, ended_ms));
    if !response
        .headers()
        .get(AGENT_PROTOCOL_HEADER)
        .is_some_and(|value| value == AGENT_PROTOCOL_VERSION)
    {
        return Err(format!(
            "Agent/backend protocol mismatch: Agent expects {AGENT_PROTOCOL_VERSION}, backend returned {}; use matching versions and check proxy response headers",
            response.headers().get(AGENT_PROTOCOL_HEADER).and_then(|value| value.to_str().ok()).unwrap_or("<missing>")
        )
        .into());
    }
    Ok((socket, clock_offset_ms))
}

pub(crate) fn agent_capabilities(remote_control: bool) -> String {
    let mut capabilities = REQUIRED_AGENT_CAPABILITIES.to_vec();
    if remote_control {
        capabilities.push(telemetry::REMOTE_EXEC_CAPABILITY);
    }
    capabilities.join(",")
}

fn connect_live_stream(url: &url::Url, deadline: Instant) -> Result<TcpStream> {
    let host = url
        .host_str()
        .ok_or("WebSocket endpoint has no hostname")?
        .trim_start_matches('[')
        .trim_end_matches(']');
    let port = url
        .port_or_known_default()
        .ok_or("WebSocket endpoint has no port")?;
    let addresses = (host, port).to_socket_addrs()?.collect();
    let stream = network::connect_tcp(addresses, deadline)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(io::Error::new(ErrorKind::TimedOut, "WebSocket connection timed out").into());
    }
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(remaining))?;
    stream.set_write_timeout(Some(remaining))?;
    Ok(stream)
}

fn set_live_read_timeout(socket: &mut LiveSocket, timeout: Option<Duration>) -> io::Result<()> {
    match socket.get_mut() {
        tungstenite::stream::MaybeTlsStream::Plain(stream) => stream.set_read_timeout(timeout),
        tungstenite::stream::MaybeTlsStream::Rustls(stream) => {
            stream.sock.set_read_timeout(timeout)
        }
        // An unmatched TLS backend keeps running without a read timeout rather
        // than failing outright; the rustls-only feature set always matches an
        // arm above, so this is defensive.
        _ => Ok(()),
    }
}

fn set_live_write_timeout(socket: &mut LiveSocket, timeout: Option<Duration>) -> io::Result<()> {
    match socket.get_mut() {
        tungstenite::stream::MaybeTlsStream::Plain(stream) => stream.set_write_timeout(timeout),
        tungstenite::stream::MaybeTlsStream::Rustls(stream) => {
            stream.sock.set_write_timeout(timeout)
        }
        _ => Ok(()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LiveAck {
    #[serde(rename = "type")]
    pub(crate) message_type: String,
    pub(crate) ts: i64,
    pub(crate) persisted: bool,
    #[serde(rename = "persistenceError")]
    pub(crate) persistence_error: bool,
    #[serde(rename = "persistedThroughTs")]
    pub(crate) persisted_through_ts: i64,
    #[serde(rename = "nextPersistAfterMs")]
    pub(crate) next_persist_after_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveConfigMessage {
    #[serde(rename = "type")]
    message_type: String,
    ts: i64,
    config: RemoteConfig,
}

pub(crate) fn ack_persist_interval(ack: &LiveAck) -> Duration {
    Duration::from_millis(ack.next_persist_after_ms)
        .clamp(Duration::from_secs(1), Duration::from_secs(3600))
}

enum LiveRead {
    Ack(LiveAck),
    Config(RemoteConfig),
    RemoteTask(RemoteTaskMessage),
    TaskResultAck(String),
    Rejected(Vec<i64>),
    Activity,
    Closed,
    Pending,
}

fn read_live_ack(socket: &mut LiveSocket) -> Result<LiveRead> {
    match socket.read() {
        Ok(Message::Text(text)) => {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(text.as_ref()) else {
                return Ok(LiveRead::Pending);
            };
            match value.get("type").and_then(serde_json::Value::as_str) {
                Some("rejected_samples") => {
                    let Ok(timestamps) =
                        serde_json::from_value::<Vec<i64>>(value["timestamps"].clone())
                    else {
                        return Ok(LiveRead::Pending);
                    };
                    if timestamps.len() > telemetry::MAX_SAMPLES {
                        return Ok(LiveRead::Pending);
                    }
                    Ok(LiveRead::Rejected(timestamps))
                }
                Some("ack") => {
                    let Ok(ack) = serde_json::from_value::<LiveAck>(value) else {
                        return Ok(LiveRead::Pending);
                    };
                    if ack.message_type != "ack" || ack.ts <= 0 {
                        return Ok(LiveRead::Pending);
                    }
                    Ok(LiveRead::Ack(ack))
                }
                Some("config") => {
                    let Ok(message) = serde_json::from_value::<LiveConfigMessage>(value) else {
                        return Ok(LiveRead::Pending);
                    };
                    if message.message_type != "config" || message.ts <= 0 {
                        return Ok(LiveRead::Pending);
                    }
                    Ok(LiveRead::Config(message.config))
                }
                Some("remote_task") => {
                    let Ok(task) = serde_json::from_value::<RemoteTaskMessage>(value) else {
                        return Ok(LiveRead::Pending);
                    };
                    if task.message_type != "remote_task"
                        || !valid_remote_task_id(&task.task_id)
                        || task.command.trim().is_empty()
                        || task.command.len() > 16_384
                    {
                        return Ok(LiveRead::Pending);
                    }
                    Ok(LiveRead::RemoteTask(task))
                }
                Some("task_result_ack") => {
                    let Ok(ack) = serde_json::from_value::<TaskResultAckMessage>(value) else {
                        return Ok(LiveRead::Pending);
                    };
                    if ack.message_type != "task_result_ack" || !valid_remote_task_id(&ack.task_id)
                    {
                        return Ok(LiveRead::Pending);
                    }
                    Ok(LiveRead::TaskResultAck(ack.task_id))
                }
                _ => Ok(LiveRead::Pending),
            }
        }
        Ok(Message::Ping(payload)) => {
            socket.send(Message::Pong(payload))?;
            Ok(LiveRead::Activity)
        }
        Ok(Message::Pong(_)) => Ok(LiveRead::Activity),
        Ok(Message::Close(_)) => Ok(LiveRead::Closed),
        Ok(_) => Ok(LiveRead::Pending),
        Err(WebSocketError::Io(error))
            if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) =>
        {
            Ok(LiveRead::Pending)
        }
        Err(error) => Err(error.into()),
    }
}

fn accept_remote_task(
    socket: &mut LiveSocket,
    executor: &mut RemoteExecutor,
    task: RemoteTaskMessage,
) -> Result<()> {
    let task_id = task.task_id.clone();
    let rejected = executor.enqueue(task);
    socket.send(Message::Text(
        serde_json::json!({
            "type": "task_received",
            "task_id": task_id,
        })
        .to_string()
        .into(),
    ))?;
    if let Some(result) = rejected {
        socket.send(Message::Text(serde_json::to_string(&result)?.into()))?;
    }
    flush_remote_results(socket, executor)?;
    Ok(())
}

pub(crate) fn live_update_payload(
    reports: Vec<Report>,
    persist: bool,
    info: &mut Option<telemetry::Info>,
) -> Result<Vec<u8>> {
    let mut next_info = info.clone();
    let payload = telemetry::encode(&telemetry::Update::from_reports(
        reports,
        persist,
        &mut next_info,
    ))?;
    *info = next_info;
    Ok(payload)
}

pub(crate) fn live_batch_after(queue: &VecDeque<Report>, timestamp: i64) -> Vec<Report> {
    live_batch::batch_from(queue.iter().filter(|report| report.timestamp > timestamp))
}

/// Bounded exponential backoff for the live connection, with jitter derived
/// from the token so a fleet of agents that dropped together does not retry in
/// lockstep and hammer an unreachable server.
fn reconnect_delay(attempt: u32, token: &str) -> Duration {
    let base_ms = LIVE_RECONNECT_DELAY.as_millis() as u64;
    let backoff_ms = base_ms
        .saturating_mul(1_u64 << attempt.min(5))
        .min(LIVE_RECONNECT_MAX_DELAY.as_millis() as u64);
    let digest = Sha256::digest(token.as_bytes());
    let seed = u64::from(digest[0]) ^ (u64::from(attempt) << 8);
    let jitter_ms = seed % (backoff_ms / 4 + 1);
    Duration::from_millis(backoff_ms + jitter_ms)
}

struct ReconnectBackoff {
    attempt: u32,
    token: String,
}

impl ReconnectBackoff {
    fn new(token: &str) -> Self {
        Self {
            attempt: 0,
            token: token.to_string(),
        }
    }

    /// Reset after a confirmed round trip, not merely after a TCP connect, so a
    /// server that accepts then immediately drops connections cannot keep us at
    /// the shortest delay.
    fn reset(&mut self) {
        self.attempt = 0;
    }

    fn next_delay(&mut self) -> Duration {
        self.attempt = self.attempt.saturating_add(1);
        reconnect_delay(self.attempt, &self.token)
    }
}

impl LiveSender {
    fn run(&self, endpoint: &str, token: &str, remote_control: bool, clock: &SharedClock) {
        let mut backoff = ReconnectBackoff::new(token);
        let instance = agent_state_directory()
            .and_then(|dir| instance_id(&dir))
            .inspect_err(|error| eprintln!("Agent instance ID unavailable: {error}"))
            .ok();
        let mut remote_executor = match RemoteExecutor::new(remote_control) {
            Ok(executor) => executor,
            Err(error) => {
                eprintln!("remote executor disabled: {error}");
                RemoteExecutor::disabled("Agent 任务日志异常，远程执行已禁用")
            }
        };
        loop {
            match connect_live(
                endpoint,
                token,
                remote_executor.disabled_reason.is_none(),
                instance.as_deref(),
            ) {
                Ok((socket, offset_ms)) => {
                    observe_clock(clock, offset_ms);
                    match self.send_connected(socket, &mut remote_executor, &mut backoff) {
                        Ok(()) => return,
                        Err(error) => eprintln!("live connection interrupted: {error}"),
                    }
                }
                Err(error) => {
                    self.stats.live_connect_failed();
                    eprintln!("live connection failed: {error}");
                }
            }
            thread::sleep(backoff.next_delay());
        }
    }

    fn send_connected(
        &self,
        mut socket: LiveSocket,
        remote_executor: &mut RemoteExecutor,
        backoff: &mut ReconnectBackoff,
    ) -> Result<()> {
        // Replace the remaining handshake budget with the normal IO timeouts.
        set_live_read_timeout(&mut socket, Some(LIVE_HINT_READ_TIMEOUT))?;
        set_live_write_timeout(&mut socket, Some(LIVE_WRITE_TIMEOUT))?;
        remote_executor.reset_delivery();
        let mut info = None;
        // Only persisted samples survive as acknowledged across connections.
        let mut accepted_through = self.persisted_through();
        let mut next_send_at = Instant::now();
        let mut next_probe_at = next_send_at;
        let mut last_ping_at = next_send_at;
        let mut last_inbound_at = next_send_at;
        let (queue_lock, ready) = &self.pending;
        loop {
            flush_remote_results(&mut socket, remote_executor)?;
            let Ok(mut queue) = queue_lock.lock() else {
                return Ok(());
            };
            let (batch, persist, more_pending) = loop {
                let now = Instant::now();
                let persisted = self.persisted_through();
                let has_unsent = queue
                    .iter()
                    .any(|report| report.timestamp > accepted_through);
                let unpersisted = queue.iter().any(|report| report.timestamp > persisted);
                let persist = now >= next_probe_at && unpersisted;
                if persist || (has_unsent && now >= next_send_at) {
                    // Build (and serialize) the batch only once it is actually due;
                    // the wait below re-runs several times per second while idle.
                    let unsent = live_batch_after(&queue, accepted_through);
                    let last = unsent
                        .last()
                        .map_or(accepted_through, |report| report.timestamp);
                    let more_pending = queue.iter().any(|report| report.timestamp > last);
                    // A commit can be empty: samples already sent remain buffered by the server.
                    break (unsent, persist || more_pending, more_pending);
                }

                let wake_at = if has_unsent {
                    next_send_at.min(next_probe_at)
                } else if unpersisted {
                    next_probe_at
                } else {
                    now + Duration::from_millis(250)
                };
                let wait = wake_at
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(250));
                queue = match ready.wait_timeout(queue, wait) {
                    Ok((queue, _)) => queue,
                    Err(_) => return Ok(()),
                };
                drop(queue);

                if last_ping_at.elapsed() >= LIVE_KEEPALIVE_PING_INTERVAL {
                    if last_inbound_at.elapsed() >= LIVE_KEEPALIVE_TIMEOUT {
                        return Err("live keepalive timed out".into());
                    }
                    socket.send(Message::Ping(Vec::new().into()))?;
                    last_ping_at = Instant::now();
                }
                flush_remote_results(&mut socket, remote_executor)?;
                if let Some(ack) =
                    self.read_reply(&mut socket, remote_executor, &mut last_inbound_at, false)?
                {
                    next_probe_at = self.apply_ack(&ack, backoff, &mut accepted_through)?;
                }
                queue = match queue_lock.lock() {
                    Ok(queue) => queue,
                    Err(_) => return Ok(()),
                };
            };
            drop(queue);

            let wss_interval = self.send_interval.lock().map_or(
                Duration::from_secs(telemetry::MIN_UPLOAD_INTERVAL),
                |interval| *interval,
            );
            let batch_last = batch.last().map(|report| report.timestamp);
            let batch_len = batch.len();
            let payload = match live_update_payload(batch, persist, &mut info) {
                Ok(payload) => payload,
                Err(error) => {
                    eprintln!("live payload encode failed: {error}");
                    next_send_at = Instant::now() + wss_interval;
                    continue;
                }
            };
            socket.send(Message::Binary(payload.into()))?;
            self.stats.live_batch_sent(batch_len);
            if let Some(timestamp) = batch_last {
                accepted_through = accepted_through.max(timestamp);
            }
            next_send_at = Instant::now() + wss_interval;
            if persist
                && let Some(ack) =
                    self.read_reply(&mut socket, remote_executor, &mut last_inbound_at, true)?
            {
                next_probe_at = self.apply_ack(&ack, backoff, &mut accepted_through)?;
                if more_pending && batch_last.is_some_and(|ts| ack.persisted_through_ts >= ts) {
                    next_probe_at = Instant::now();
                }
            }
        }
    }

    fn read_reply(
        &self,
        socket: &mut LiveSocket,
        executor: &mut RemoteExecutor,
        last_inbound_at: &mut Instant,
        wait_for_ack: bool,
    ) -> Result<Option<LiveAck>> {
        let mut deadline = Instant::now() + LIVE_ACK_READ_TIMEOUT;
        loop {
            let timeout = if wait_for_ack {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err("live ACK timed out".into());
                }
                remaining
            } else {
                LIVE_HINT_READ_TIMEOUT
            };
            set_live_read_timeout(socket, Some(timeout))?;
            let reply = read_live_ack(socket)?;
            if !matches!(reply, LiveRead::Pending | LiveRead::Closed) {
                *last_inbound_at = Instant::now();
            }
            match reply {
                LiveRead::Closed => return Err("live socket closed".into()),
                LiveRead::Ack(ack) => return Ok(Some(ack)),
                LiveRead::Config(config) => {
                    if let Ok(mut target) = self.remote_config.lock() {
                        *target = Some(config);
                    }
                }
                LiveRead::RemoteTask(task) => accept_remote_task(socket, executor, task)?,
                LiveRead::TaskResultAck(id) => executor.acknowledge(&id),
                LiveRead::Rejected(values) => {
                    self.reject_live_samples(values);
                    deadline = Instant::now() + LIVE_ACK_READ_TIMEOUT;
                }
                LiveRead::Activity | LiveRead::Pending => {}
            }
            if !wait_for_ack {
                return Ok(None);
            }
        }
    }

    fn apply_ack(
        &self,
        ack: &LiveAck,
        backoff: &mut ReconnectBackoff,
        accepted_through: &mut i64,
    ) -> Result<Instant> {
        if ack.persistence_error {
            self.stats.live_persistence_failed();
            return Err("live persistence failed".into());
        }
        backoff.reset();
        let through = ack.persisted_through_ts;
        if ack.persisted && through > 0 {
            self.persisted_through.fetch_max(through, Ordering::AcqRel);
            if let Ok(mut queue) = self.pending.0.lock() {
                queue.retain(|report| report.timestamp > through);
            }
            *accepted_through = (*accepted_through).max(through);
        }
        Ok(Instant::now() + ack_persist_interval(ack))
    }

    // Only remember timestamps that are still queued. The collector removes these
    // same entries from the disk spool; rejection never advances the persisted ACK.
    fn reject_live_samples(&self, timestamps: Vec<i64>) {
        let timestamps: HashSet<_> = timestamps.into_iter().collect();
        if let (Ok(mut queue), Ok(mut discarded)) = (self.pending.0.lock(), self.rejected.lock()) {
            let mut known: HashSet<_> = discarded.iter().copied().collect();
            queue.retain(|report| {
                if timestamps.contains(&report.timestamp) {
                    if discarded.len() < LIVE_QUEUE_CAPACITY && known.insert(report.timestamp) {
                        discarded.push(report.timestamp);
                    }
                    false
                } else {
                    true
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queued_sender() -> LiveSender {
        let sender = LiveSender::new(3, Arc::default());
        for timestamp in 10..=12 {
            sender.send(&Report {
                timestamp,
                ..Report::default()
            });
        }
        sender
    }

    #[test]
    fn rejection_removes_only_matching_samples_and_reports_them_to_the_spool() {
        let sender = queued_sender();
        sender.reject_live_samples(vec![11, 11, 999]);
        assert_eq!(
            sender
                .pending
                .0
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.timestamp)
                .collect::<Vec<_>>(),
            vec![10, 12]
        );
        assert_eq!(sender.take_rejected(), vec![11]);
    }

    #[test]
    fn only_persisted_samples_are_removed_after_a_retry() {
        let sender = queued_sender();
        let mut backoff = ReconnectBackoff::new("test");
        backoff.next_delay();
        let mut accepted = 12;
        let mut ack = LiveAck {
            message_type: "ack".into(),
            ts: 12,
            persisted: false,
            persistence_error: true,
            persisted_through_ts: 11,
            next_persist_after_ms: 1000,
        };
        assert!(sender.apply_ack(&ack, &mut backoff, &mut accepted).is_err());
        assert_eq!(sender.persisted_through(), 0);
        assert_eq!(sender.pending.0.lock().unwrap().len(), 3);
        assert_eq!(backoff.attempt, 1);

        ack.persistence_error = false;
        sender.apply_ack(&ack, &mut backoff, &mut accepted).unwrap();
        assert_eq!(sender.pending.0.lock().unwrap().len(), 3);
        assert_eq!(sender.persisted_through(), 0);

        ack.persisted = true;
        sender.apply_ack(&ack, &mut backoff, &mut accepted).unwrap();
        assert_eq!(accepted, 12);
        assert_eq!(sender.persisted_through(), 11);
        let pending = sender.pending.0.lock().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].timestamp, 12);
        assert_eq!(backoff.attempt, 0);
    }
}
