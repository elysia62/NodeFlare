use super::super::{Database, SECRET_MASK, now};
use crate::models::{TelegramSettingsInput, TelegramSettingsView};
use anyhow::Result;
use sqlx::Row;

pub async fn telegram_settings(db: &Database) -> Result<Option<TelegramSettingsView>> {
    Ok(raw_telegram_settings(db).await?.map(|mut settings| {
        if !settings.bot_token.is_empty() {
            settings.bot_token = SECRET_MASK.to_string();
        }
        if !settings.chat_id.is_empty() {
            settings.chat_id = SECRET_MASK.to_string();
        }
        settings
    }))
}

pub async fn raw_telegram_settings(db: &Database) -> Result<Option<TelegramSettingsView>> {
    let row = sqlx::query(
        "SELECT bot_token, chat_id, message_thread_id, template FROM notification_telegram \
         WHERE id=1",
    )
    .fetch_optional(db.pool())
    .await?;
    let enabled = super::super::get_setting(db, "notification_telegram_enabled")
        .await?
        .is_none_or(|value| value != "false");
    row.map(|row| {
        Ok::<TelegramSettingsView, sqlx::Error>(TelegramSettingsView {
            enabled,
            bot_token: row.try_get("bot_token")?,
            chat_id: row.try_get("chat_id")?,
            message_thread_id: row.try_get("message_thread_id")?,
            template: row.try_get("template")?,
        })
    })
    .transpose()
    .map_err(Into::into)
}

pub async fn resolve_telegram_settings(
    db: &Database,
    mut input: TelegramSettingsInput,
) -> Result<TelegramSettingsInput> {
    let current = raw_telegram_settings(db).await?;
    input.bot_token = if input.bot_token.trim() == SECRET_MASK {
        current
            .as_ref()
            .map(|value| value.bot_token.clone())
            .unwrap_or_default()
    } else {
        input.bot_token.trim().to_string()
    };
    input.chat_id = if input.chat_id.trim() == SECRET_MASK {
        current
            .as_ref()
            .map(|value| value.chat_id.clone())
            .unwrap_or_default()
    } else {
        input.chat_id.trim().to_string()
    };
    input.template = input.template.trim().to_string();
    Ok(input)
}

pub async fn save_telegram_settings(db: &Database, input: &TelegramSettingsInput) -> Result<()> {
    let resolved = resolve_telegram_settings(db, input.clone()).await?;
    let mut transaction = db.begin_write().await?;
    sqlx::query(db.sql(
        "INSERT INTO notification_telegram(id, bot_token, chat_id, message_thread_id, template, \
         updated_at) VALUES (1, ?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET \
         bot_token=excluded.bot_token, chat_id=excluded.chat_id, \
         message_thread_id=excluded.message_thread_id, template=excluded.template, \
         updated_at=excluded.updated_at",
    ))
    .bind(&resolved.bot_token)
    .bind(&resolved.chat_id)
    .bind(resolved.message_thread_id)
    .bind(&resolved.template)
    .bind(now())
    .execute(&mut *transaction)
    .await?;
    sqlx::query(db.sql(
        "INSERT INTO settings(key,value) VALUES ('notification_telegram_enabled',?) \
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
    ))
    .bind(if resolved.enabled { "true" } else { "false" })
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(())
}
