use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::{DbError, db_context::DbContext, model::{McpAccess, McpToken, User}, random_hex_32, time_now, user_db};

const MAX_NAME_LENGTH: usize = 100;
const LAST_USED_INTERVAL_SECONDS: i64 = 60;

fn hash_token(raw_token: &str) -> String {
    format!("{:x}", Sha256::digest(raw_token.as_bytes()))
}

/// Returns the new token along with its raw value. The raw value is not stored and cannot be retrieved again.
pub async fn create_token(db: &DbContext, user: &User, name: &str, access: McpAccess) -> Result<(McpToken, String), DbError> {
    let name = name.trim();

    if name.is_empty() || name.chars().count() > MAX_NAME_LENGTH {
        return Err(DbError::InvalidArgument(format!("Token name must be between 1 and {} characters long", MAX_NAME_LENGTH)));
    }

    let raw_token = format!("mesh_{}{}", random_hex_32(), random_hex_32());
    let now = time_now();

    let result = sqlx::query(
        "INSERT INTO mcp_tokens (token_user_id, token_name, token_hash, token_access, token_created_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(user.id)
    .bind(name)
    .bind(hash_token(&raw_token))
    .bind(access as i64)
    .bind(&now)
    .execute(db)
    .await?;

    let token = McpToken {
        id: result.last_insert_rowid(),
        name: name.to_string(),
        access,
        created_at: now,
        last_used: None,
    };

    Ok((token, raw_token))
}

pub async fn get_tokens(db: &DbContext, user: &User) -> Result<Vec<McpToken>, DbError> {
    let rows = sqlx::query(
        "SELECT token_id, token_name, token_access, token_created_at, token_last_used FROM mcp_tokens WHERE token_user_id = ? ORDER BY token_id",
    )
    .bind(user.id)
    .fetch_all(db)
    .await?;

    rows.into_iter()
        .map(|row| {
            Ok(McpToken {
                id: row.try_get("token_id")?,
                name: row.try_get("token_name")?,
                access: McpAccess::from(row.try_get::<i64, _>("token_access")?),
                created_at: row.try_get("token_created_at")?,
                last_used: row.try_get("token_last_used")?,
            })
        })
        .collect()
}

pub async fn delete_token(db: &DbContext, user: &User, token_id: i64) -> Result<(), DbError> {
    let result = sqlx::query("DELETE FROM mcp_tokens WHERE token_id = ? AND token_user_id = ?")
        .bind(token_id)
        .bind(user.id)
        .execute(db)
        .await?;

    if result.rows_affected() == 0 {
        return Err(DbError::RowNotFound);
    }

    Ok(())
}

pub async fn authenticate(db: &DbContext, raw_token: &str) -> Result<Option<(User, McpAccess)>, DbError> {
    let row = sqlx::query("SELECT token_id, token_user_id, token_access, token_last_used FROM mcp_tokens WHERE token_hash = ?")
        .bind(hash_token(raw_token))
        .fetch_optional(db)
        .await?;

    let Some(row) = row else {
        return Ok(None);
    };

    let Some(user) = user_db::get_user_by_id(db, row.try_get("token_user_id")?).await? else {
        return Ok(None);
    };

    // Timestamps share one fixed format, so comparing them as text orders them by time
    let stale_before = (chrono::Utc::now() - chrono::Duration::seconds(LAST_USED_INTERVAL_SECONDS))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    let last_used: Option<String> = row.try_get("token_last_used")?;

    // Even an UPDATE matching no rows takes the write lock, so only run it when the value is stale
    if last_used.is_none_or(|x| x <= stale_before) {
        let result = sqlx::query("UPDATE mcp_tokens SET token_last_used = ? WHERE token_id = ? AND (token_last_used IS NULL OR token_last_used <= ?)")
            .bind(time_now())
            .bind(row.try_get::<i64, _>("token_id")?)
            .bind(&stale_before)
            .execute(db)
            .await;

        // Bookkeeping only; a valid token stays valid if this fails
        if let Err(e) = result {
            eprintln!("Failed to update MCP token last used time: {}", e);
        }
    }

    Ok(Some((user, McpAccess::from(row.try_get::<i64, _>("token_access")?))))
}
