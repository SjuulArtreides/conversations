-- Per-user visibility for the fullscreen pull-request and Linear side rails; both enabled by default.
ALTER TABLE user_settings ADD COLUMN IF NOT EXISTS fullscreen_pr_rail BOOLEAN NOT NULL DEFAULT TRUE;
ALTER TABLE user_settings ADD COLUMN IF NOT EXISTS fullscreen_linear_rail BOOLEAN NOT NULL DEFAULT TRUE;
