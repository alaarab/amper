-- Games may already have an accounts table with additional progress fields.
CREATE TABLE IF NOT EXISTS accounts (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  created TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS password_accounts (
  account INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  username TEXT COLLATE NOCASE NOT NULL UNIQUE,
  password_hash TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS password_sessions (
  digest BLOB PRIMARY KEY NOT NULL CHECK(length(digest) = 32),
  account INTEGER NOT NULL REFERENCES password_accounts(account) ON DELETE CASCADE,
  expires INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS password_sessions_account ON password_sessions(account);
CREATE INDEX IF NOT EXISTS password_sessions_expires ON password_sessions(expires);
CREATE TABLE IF NOT EXISTS guest_sessions (
  digest BLOB PRIMARY KEY NOT NULL CHECK(length(digest) = 32),
  account INTEGER NOT NULL UNIQUE REFERENCES accounts(id) ON DELETE CASCADE,
  expires INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS guest_sessions_expires ON guest_sessions(expires);
