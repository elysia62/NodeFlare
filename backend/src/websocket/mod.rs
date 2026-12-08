pub mod agent;
pub mod dashboard;
pub(crate) mod ingest;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{Mutex, Notify, mpsc};

#[derive(Clone)]
pub struct AgentConnection {
    pub connection_id: String,
    pub remote_control: bool,
    pub replaced: Arc<AtomicBool>,
    pub close: Arc<Notify>,
    pub sender: mpsc::Sender<AgentCommand>,
    pub ingest: Arc<Mutex<ingest::AgentIngest>>,
}

impl AgentConnection {
    pub fn signal_close(&self) {
        self.replaced.store(true, Ordering::Release);
        let _ = self.sender.try_send(AgentCommand::Close);
        self.close.notify_waiters();
    }
}

#[derive(Debug)]
pub enum AgentCommand {
    Text(String),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

#[derive(Debug, Clone)]
pub struct DashboardEvent {
    pub server_id: String,
    pub payload: axum::body::Bytes,
}
