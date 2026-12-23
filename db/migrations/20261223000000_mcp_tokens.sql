CREATE TABLE mcp_tokens (
    token_id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    token_user_id INTEGER NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
    token_name TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    token_access INTEGER NOT NULL,
    token_created_at TEXT NOT NULL,
    token_last_used TEXT
);

CREATE INDEX idx_mcp_tokens_user_id ON mcp_tokens(token_user_id);
