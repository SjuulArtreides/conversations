-- Per-user visibility for the fullscreen pull-request and Linear side rails; both enabled by default.
ALTER TABLE user_settings ADD COLUMN fullscreen_pr_rail INTEGER NOT NULL DEFAULT 1;
ALTER TABLE user_settings ADD COLUMN fullscreen_linear_rail INTEGER NOT NULL DEFAULT 1;
