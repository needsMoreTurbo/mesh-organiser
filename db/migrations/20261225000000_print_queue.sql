CREATE TABLE print_queue (
    queue_id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    queue_user_id INTEGER NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
    queue_model_id INTEGER NOT NULL REFERENCES models(model_id) ON DELETE CASCADE,
    queue_position INTEGER NOT NULL,
    queue_quantity INTEGER NOT NULL DEFAULT 1,
    queue_notes TEXT,
    queue_status INTEGER NOT NULL DEFAULT 0,
    queue_added TEXT NOT NULL,
    queue_finished TEXT
);
CREATE INDEX idx_print_queue_user ON print_queue(queue_user_id, queue_status, queue_position);
CREATE INDEX idx_print_queue_model ON print_queue(queue_model_id);
