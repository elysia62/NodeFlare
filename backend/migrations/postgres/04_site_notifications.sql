ALTER TABLE notification_outbox ALTER COLUMN state_key DROP NOT NULL;

CREATE TABLE notification_log (
  id TEXT PRIMARY KEY,
  created_at BIGINT NOT NULL,
  title TEXT NOT NULL,
  server_name TEXT NOT NULL,
  channel TEXT NOT NULL,
  failure TEXT NOT NULL
);
CREATE INDEX notification_log_time ON notification_log(created_at);
