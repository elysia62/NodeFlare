ALTER TABLE notification_deliveries RENAME TO previous_deliveries;
ALTER TABLE notification_outbox RENAME TO previous_outbox;
DROP INDEX notification_outbox_due;
CREATE TABLE notification_outbox (
  id TEXT PRIMARY KEY,
  state_key TEXT REFERENCES alert_states(state_key) ON DELETE CASCADE,
  sequence INTEGER NOT NULL CHECK(sequence > 0),
  title TEXT NOT NULL,
  server_name TEXT NOT NULL,
  message TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
  next_attempt_at INTEGER NOT NULL,
  UNIQUE(state_key, sequence)
) WITHOUT ROWID;

CREATE INDEX notification_outbox_due ON notification_outbox(next_attempt_at, created_at);

CREATE TABLE notification_deliveries (
  notification_id TEXT NOT NULL REFERENCES notification_outbox(id) ON DELETE CASCADE,
  channel TEXT NOT NULL CHECK(channel IN ('telegram', 'custom', 'bark', 'discord', 'slack', 'wecom', 'dingtalk', 'feishu', 'ntfy', 'gotify')),
  delivered_at INTEGER NOT NULL,
  PRIMARY KEY(notification_id, channel)
) WITHOUT ROWID;

INSERT INTO notification_outbox SELECT * FROM previous_outbox;
INSERT INTO notification_deliveries SELECT * FROM previous_deliveries;
DROP TABLE previous_deliveries;
DROP TABLE previous_outbox;

CREATE TABLE notification_log (
  id TEXT PRIMARY KEY,
  created_at BIGINT NOT NULL,
  title TEXT NOT NULL,
  server_name TEXT NOT NULL,
  channel TEXT NOT NULL,
  failure TEXT NOT NULL
);
CREATE INDEX notification_log_time ON notification_log(created_at);
