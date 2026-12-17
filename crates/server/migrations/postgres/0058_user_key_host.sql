-- The host whose signed machine card carried this agent key when it was
-- published. A newer agent key from the same host replaces older ones.
ALTER TABLE browser_keys ADD COLUMN IF NOT EXISTS host_id TEXT;
