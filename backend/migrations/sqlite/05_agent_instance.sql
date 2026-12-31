ALTER TABLE servers ADD COLUMN agent_instance TEXT NOT NULL DEFAULT '';
ALTER TABLE server_traffic_state ADD COLUMN baseline_pending INTEGER NOT NULL DEFAULT 0 CHECK(baseline_pending IN (0, 1));

-- Clear pre-upgrade expiry reminders, including undelivered retries.
DELETE FROM alert_states WHERE state_key IN (
  SELECT 'expiry:' || id FROM servers WHERE auto_renewal=1 AND billing_cycle>0
);
