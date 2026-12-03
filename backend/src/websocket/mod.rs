pub mod agent;
pub mod dashboard;
pub(crate) mod ingest;

use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};

#[derive(Clone)]
pub struct AgentConnection {
    pub connection_id: String,
    pub remote_control: bool,
    pub sender: mpsc::Sender<AgentCommand>,
    pub ingest: Arc<Mutex<ingest::AgentIngest>>,
}

#[derive(Debug)]
pub enum AgentCommand {
    Text(String),
    Pong(Vec<u8>),
    Close,
}

#[derive(Debug, Clone)]
pub struct DashboardEvent {
    pub server_id: String,
    pub payload: axum::body::Bytes,
}
