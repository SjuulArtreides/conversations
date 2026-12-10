-- Per-user placement for the fullscreen session tab bar ("top", "left", or "right"); defaults to "top".
ALTER TABLE user_settings ADD COLUMN IF NOT EXISTS fullscreen_tab_position TEXT NOT NULL DEFAULT 'top';
