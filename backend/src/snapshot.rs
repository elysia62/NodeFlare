use crate::{
    AppState,
    routes::{ApiResponse, public::public_server},
};
use serde_json::value::{RawValue, to_raw_value};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const TTL: Duration = Duration::from_millis(500);

type Frame = (Instant, Arc<RawValue>);

#[derive(Default)]
pub struct ServerSnapshots {
    public: Mutex<Option<Frame>>,
    admin: Mutex<Option<Frame>>,
}

impl ServerSnapshots {
    pub async fn clear(&self) {
        self.public.lock().await.take();
        self.admin.lock().await.take();
    }

    pub async fn get(&self, state: &AppState, admin: bool) -> Result<Arc<RawValue>, ApiResponse> {
        let slot = if admin { &self.admin } else { &self.public };
        let mut cache = slot.lock().await;
        if let Some((at, servers)) = cache.as_ref()
            && at.elapsed() < TTL
        {
            return Ok(Arc::clone(servers));
        }
        let live = state.live_reports.read().await.clone();
        let mut servers = crate::db::queries::list_servers_with_live(&state.db, admin, &live)
            .await
            .map_err(ApiResponse::internal)?;
        if admin {
            let agents = state.agents.read().await;
            for server in &mut servers {
                server.remote_control = agents
                    .get(&server.id)
                    .filter(|agent| !agent.sender.is_closed())
                    .map(|agent| agent.remote_control);
            }
        }
        let servers: Arc<RawValue> = if admin {
            to_raw_value(&servers)
        } else {
            to_raw_value(&servers.into_iter().map(public_server).collect::<Vec<_>>())
        }
        .map_err(ApiResponse::internal)?
        .into();
        *cache = Some((Instant::now(), Arc::clone(&servers)));
        Ok(servers)
    }
}
