use db::{
    DbError,
    db_context::{DbContext, setup_db},
    mcp_token_db,
    model::{McpAccess, User},
    user_db,
};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::time::Duration;
use tempfile::TempDir;

async fn setup() -> (TempDir, DbContext, User, User)
{
    let dir = tempfile::tempdir().unwrap();
    let db = setup_db(&dir.path().join("db.sqlite"), &dir.path().join("backups")).await;
    let alice = add_user(&db, "alice").await;
    let bob = add_user(&db, "bob").await;

    (dir, db, alice, bob)
}

async fn add_user(db: &DbContext, name: &str) -> User
{
    let id = user_db::add_user(db, name, &format!("{name}@example.com"), "password").await.unwrap();

    user_db::get_user_by_id(db, id).await.unwrap().unwrap()
}

async fn token_count(db: &DbContext) -> i64
{
    sqlx::query("SELECT COUNT(*) FROM mcp_tokens").fetch_one(db).await.unwrap().get(0)
}

#[tokio::test]
async fn round_trip_authenticates()
{
    let (_dir, db, alice, bob) = setup().await;

    let (token, raw) = mcp_token_db::create_token(&db, &alice, "  laptop ", McpAccess::Edit).await.unwrap();

    assert_eq!(token.name, "laptop");
    assert!(token.access == McpAccess::Edit);
    assert!(token.last_used.is_none());
    assert!(raw.starts_with("mesh_"));
    assert_eq!(raw.len(), 5 + 64);

    let (user, access) = mcp_token_db::authenticate(&db, &raw).await.unwrap().unwrap();

    assert_eq!(user.id, alice.id);
    assert_eq!(user.email, alice.email);
    assert!(access == McpAccess::Edit);

    let tokens = mcp_token_db::get_tokens(&db, &alice).await.unwrap();
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].id, token.id);
    assert!(tokens[0].last_used.is_some());
    assert!(mcp_token_db::get_tokens(&db, &bob).await.unwrap().is_empty());
}

#[tokio::test]
async fn raw_token_not_stored()
{
    let (_dir, db, alice, _bob) = setup().await;

    let (token, raw) = mcp_token_db::create_token(&db, &alice, "laptop", McpAccess::Delete).await.unwrap();

    let hash: String = sqlx::query("SELECT token_hash FROM mcp_tokens").fetch_one(&db).await.unwrap().get(0);
    assert_eq!(hash, format!("{:x}", Sha256::digest(raw.as_bytes())));

    let json = serde_json::to_string(&token).unwrap();
    assert!(!json.contains(&hash));
    assert!(!json.contains(&raw));
    assert!(json.contains("\"access\":\"Delete\""));
}

#[tokio::test]
async fn wrong_or_revoked_token_is_none()
{
    let (_dir, db, alice, _bob) = setup().await;

    let (token, raw) = mcp_token_db::create_token(&db, &alice, "laptop", McpAccess::Edit).await.unwrap();

    assert!(mcp_token_db::authenticate(&db, "mesh_wrong").await.unwrap().is_none());
    assert!(mcp_token_db::authenticate(&db, "").await.unwrap().is_none());

    mcp_token_db::delete_token(&db, &alice, token.id).await.unwrap();

    assert!(mcp_token_db::authenticate(&db, &raw).await.unwrap().is_none());
}

#[tokio::test]
async fn cannot_delete_other_users_token()
{
    let (_dir, db, alice, bob) = setup().await;

    let (token, raw) = mcp_token_db::create_token(&db, &alice, "laptop", McpAccess::Edit).await.unwrap();

    let result = mcp_token_db::delete_token(&db, &bob, token.id).await;

    assert!(matches!(result, Err(DbError::RowNotFound)));
    assert!(mcp_token_db::authenticate(&db, &raw).await.unwrap().is_some());
}

#[tokio::test]
async fn tokens_removed_with_user()
{
    let (_dir, db, alice, bob) = setup().await;

    let (_, raw) = mcp_token_db::create_token(&db, &alice, "laptop", McpAccess::Edit).await.unwrap();
    mcp_token_db::create_token(&db, &bob, "desktop", McpAccess::Edit).await.unwrap();

    user_db::delete_user(&db, alice.id).await.unwrap();

    assert_eq!(token_count(&db).await, 1);
    assert!(mcp_token_db::authenticate(&db, &raw).await.unwrap().is_none());
}

#[tokio::test]
async fn rejects_empty_or_long_name()
{
    let (_dir, db, alice, _bob) = setup().await;

    for name in ["", "   ", &"a".repeat(101)]
    {
        let result = mcp_token_db::create_token(&db, &alice, name, McpAccess::ReadOnly).await;
        assert!(matches!(result, Err(DbError::InvalidArgument(_))));
    }

    assert_eq!(token_count(&db).await, 0);
    mcp_token_db::create_token(&db, &alice, &"é".repeat(100), McpAccess::ReadOnly).await.unwrap();
}

#[tokio::test]
async fn unknown_access_reads_as_read_only()
{
    let (_dir, db, alice, _bob) = setup().await;

    let (_, raw) = mcp_token_db::create_token(&db, &alice, "laptop", McpAccess::Delete).await.unwrap();
    sqlx::query("UPDATE mcp_tokens SET token_access = 99").execute(&db).await.unwrap();

    let (_, access) = mcp_token_db::authenticate(&db, &raw).await.unwrap().unwrap();

    assert!(access == McpAccess::ReadOnly);
    assert!(mcp_token_db::get_tokens(&db, &alice).await.unwrap()[0].access == McpAccess::ReadOnly);
}

#[tokio::test]
async fn last_used_updates_at_most_once_a_minute()
{
    let (_dir, db, alice, _bob) = setup().await;

    let (_, raw) = mcp_token_db::create_token(&db, &alice, "laptop", McpAccess::Edit).await.unwrap();
    let recent = (chrono::Utc::now() - chrono::Duration::seconds(30)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let old = "2000-01-01T00:00:00Z".to_string();

    for (stored, should_change) in [(recent, false), (old, true)]
    {
        sqlx::query("UPDATE mcp_tokens SET token_last_used = ?").bind(&stored).execute(&db).await.unwrap();
        mcp_token_db::authenticate(&db, &raw).await.unwrap().unwrap();

        let last_used = mcp_token_db::get_tokens(&db, &alice).await.unwrap()[0].last_used.clone().unwrap();
        assert_eq!(last_used != stored, should_change);
    }
}

#[tokio::test]
async fn fresh_token_authenticates_while_database_is_write_locked()
{
    let (_dir, db, alice, _bob) = setup().await;

    let (_, raw) = mcp_token_db::create_token(&db, &alice, "laptop", McpAccess::Edit).await.unwrap();
    mcp_token_db::authenticate(&db, &raw).await.unwrap().unwrap();

    let mut writer = db.acquire().await.unwrap();
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *writer).await.unwrap();

    // Well below the 15 second busy timeout
    let result = tokio::time::timeout(Duration::from_secs(5), mcp_token_db::authenticate(&db, &raw)).await;

    sqlx::query("ROLLBACK").execute(&mut *writer).await.unwrap();

    assert!(result.expect("authentication waited for the write lock").unwrap().is_some());
}
