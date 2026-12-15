-- iPhone Manager persistent local state: battery history, photo archive resume index, backup repos, and port forwards.
CREATE TABLE IF NOT EXISTS iphone_battery_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    udid TEXT NOT NULL,
    recorded_at INTEGER NOT NULL,
    cycle_count INTEGER NOT NULL,
    nominal_mah INTEGER NOT NULL,
    design_mah INTEGER NOT NULL,
    health_percent REAL NOT NULL,
    current_percent INTEGER NOT NULL,
    temperature_c REAL,
    power_watts REAL
);
CREATE INDEX IF NOT EXISTS idx_iphone_battery_udid_time ON iphone_battery_history(udid, recorded_at DESC);

CREATE TABLE IF NOT EXISTS iphone_photo_archive (
    udid TEXT NOT NULL,
    remote_path TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    dest_path TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    captured_at INTEGER,
    archived_at INTEGER NOT NULL,
    PRIMARY KEY (udid, remote_path)
);

CREATE TABLE IF NOT EXISTS iphone_backup_repos (
    id TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    path TEXT NOT NULL UNIQUE,
    is_default INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS iphone_port_forwards (
    id TEXT PRIMARY KEY,
    udid TEXT NOT NULL,
    label TEXT NOT NULL,
    local_port INTEGER NOT NULL,
    device_port INTEGER NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
