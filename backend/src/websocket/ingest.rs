use crate::db::{
    Database,
    queries::{self, AgentIdentity, PersistResult, TrafficState},
};
use crate::models::AgentReport;
use anyhow::{Result, ensure};
use nodeflare_telemetry::{MAX_BATCH_BYTES, MAX_SAMPLES, validated_report_len};

pub struct AgentIngest {
    identity: AgentIdentity,
    remote_ip: String,
    pending: Vec<AgentReport>,
    pending_bytes: usize,
    persisted_through: i64,
    traffic: TrafficState,
}

pub struct IngestResult {
    pub latest: Option<AgentReport>,
    pub samples: Vec<AgentReport>,
    pub acknowledgement: Option<PersistResult>,
    pub rejected: Vec<i64>,
}

impl AgentIngest {
    pub async fn new(db: &Database, identity: &AgentIdentity, remote_ip: &str) -> Result<Self> {
        let traffic = queries::agent_traffic_state(db, &identity.server_id).await?;
        Ok(Self {
            identity: identity.clone(),
            remote_ip: remote_ip.to_owned(),
            pending: Vec::new(),
            pending_bytes: 0,
            persisted_through: traffic.timestamp,
            traffic,
        })
    }

    pub async fn receive(
        &mut self,
        db: &Database,
        mut reports: Vec<AgentReport>,
        persist: bool,
        current: i64,
    ) -> Result<IngestResult> {
        ensure!(reports.len() <= MAX_SAMPLES, "too many telemetry samples");
        reports.sort_by_key(|report| report.timestamp);
        let mut rejected = Vec::new();
        let mut last_valid = None;
        let mut bytes = 0;
        reports.retain(|report| {
            let timestamp = report.timestamp;
            if last_valid == Some(timestamp) {
                return false;
            }
            let Some(length) = validated_report_len(report, current) else {
                if rejected.last() != Some(&timestamp) {
                    rejected.push(timestamp);
                }
                return false;
            };
            // A valid duplicate supersedes any rejection for the same timestamp.
            last_valid = Some(timestamp);
            if rejected.last() == Some(&timestamp) {
                rejected.pop();
            }
            if timestamp <= self.traffic.timestamp {
                return false;
            }
            bytes += length;
            true
        });
        if !rejected.is_empty() {
            tracing::warn!(server_id = %self.identity.server_id, count = rejected.len(), "discarded invalid telemetry samples");
        }
        ensure!(bytes <= MAX_BATCH_BYTES, "telemetry batch is too large");
        let mut acknowledgement = None;
        if !self.pending.is_empty()
            && (self.pending.len() + reports.len() > MAX_SAMPLES
                || self.pending_bytes.saturating_add(bytes) > MAX_BATCH_BYTES)
        {
            acknowledgement = Some(self.flush(db).await?);
        }
        let mut samples = Vec::with_capacity(reports.len());
        let mut latency = Vec::new();
        // Manual edits reconnect the agent. Within this connection TrafficState
        // remembers a rollover, even before the pending batch reaches the DB.
        for report in &reports {
            let mut live = report.clone();
            queries::apply_traffic(&mut live, &mut self.traffic, &self.identity);
            latency.extend(live.latency_results.iter().cloned());
            samples.push(live);
        }
        let mut latest = samples.last().cloned();
        if let Some(latest) = &mut latest {
            latest.latency_results = latency;
        }
        self.pending.extend(reports);
        self.pending_bytes = self.pending_bytes.saturating_add(bytes);
        if persist || self.pending_bytes >= MAX_BATCH_BYTES || self.pending.len() >= MAX_SAMPLES {
            acknowledgement = Some(self.flush(db).await?);
        }
        Ok(IngestResult {
            latest,
            samples,
            acknowledgement,
            rejected,
        })
    }

    pub async fn flush(&mut self, db: &Database) -> Result<PersistResult> {
        let Some(first) = self.pending.first() else {
            return Ok(PersistResult::new(
                &self.identity,
                self.persisted_through,
                Vec::new(),
            ));
        };
        let batch_id = format!("{}:{}", first.timestamp, self.traffic.timestamp);
        let result = queries::save_agent_batch(
            db,
            &self.identity,
            &batch_id,
            &self.pending,
            &self.remote_ip,
        )
        .await?;
        self.persisted_through = result.persisted_through;
        self.pending.clear();
        self.pending_bytes = 0;
        Ok(result)
    }
}
