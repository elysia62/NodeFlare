pub mod agent;
pub mod dashboard;
pub(crate) mod ingest;

use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct AgentConnection {
    pub connection_id: String,
    pub remote_control: bool,
    pub close: CancellationToken,
    pub sender: mpsc::Sender<AgentCommand>,
    pub ingest: Arc<Mutex<ingest::AgentIngest>>,
}

impl AgentConnection {
    pub fn signal_close(&self) {
        self.close.cancel();
    }
}

#[derive(Debug)]
pub enum AgentCommand {
    Text(String),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
}

#[derive(Debug, Clone)]
pub struct DashboardEvent {
    pub server_id: String,
    pub payload: axum::body::Bytes,
}
