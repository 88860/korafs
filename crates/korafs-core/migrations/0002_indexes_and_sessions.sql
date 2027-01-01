ALTER TABLE users ADD COLUMN session_version INTEGER NOT NULL DEFAULT 0;
ALTER TABLE upload_sessions ADD COLUMN conflict TEXT NOT NULL DEFAULT 'overwrite';
ALTER TABLE upload_sessions ADD COLUMN state TEXT NOT NULL DEFAULT 'uploading';

CREATE INDEX IF NOT EXISTS idx_shares_expires_at ON shares(expires_at);
CREATE INDEX IF NOT EXISTS idx_direct_tickets_last_active_at ON direct_tickets(last_active_at);
CREATE INDEX IF NOT EXISTS idx_direct_tickets_created_at ON direct_tickets(created_at);
CREATE INDEX IF NOT EXISTS idx_upload_sessions_expires_at ON upload_sessions(expires_at);
CREATE INDEX IF NOT EXISTS idx_tasks_status_updated_at ON tasks(status, updated_at);
