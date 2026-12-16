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

CREATE TABLE IF NOT EXISTS friend_profiles (
  account INTEGER PRIMARY KEY REFERENCES password_accounts(account) ON DELETE CASCADE,
  code TEXT COLLATE NOCASE NOT NULL UNIQUE,
  window INTEGER NOT NULL DEFAULT 0, attempts INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS friend_edges (
  src INTEGER NOT NULL REFERENCES password_accounts(account) ON DELETE CASCADE,
  dst INTEGER NOT NULL REFERENCES password_accounts(account) ON DELETE CASCADE,
  state TEXT NOT NULL CHECK(state IN ('pending','accepted','blocked')),
  PRIMARY KEY(src,dst), CHECK(src<>dst)
);
CREATE INDEX IF NOT EXISTS friend_inbox ON friend_edges(dst,src);
CREATE TABLE IF NOT EXISTS friend_sessions (
  digest BLOB PRIMARY KEY NOT NULL,
  account INTEGER NOT NULL REFERENCES password_accounts(account) ON DELETE CASCADE,
  game TEXT NOT NULL, expires INTEGER NOT NULL,
  login BLOB NOT NULL REFERENCES password_sessions(digest) ON DELETE CASCADE,
  seen INTEGER, active INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS friend_expiry ON friend_sessions(expires);
CREATE INDEX IF NOT EXISTS friend_login ON friend_sessions(login,active);

CREATE INDEX IF NOT EXISTS friend_active ON friend_sessions(account,active);

-- Remember recent contacts so a late Block cannot be defeated by a concurrent
-- cancellation, removal or block. An arbitrary numeric ID grants no access.
CREATE TABLE IF NOT EXISTS friend_known (
  viewer INTEGER NOT NULL REFERENCES password_accounts(account) ON DELETE CASCADE,
  contact INTEGER NOT NULL REFERENCES password_accounts(account) ON DELETE CASCADE,
  UNIQUE(viewer,contact)
);
CREATE TRIGGER IF NOT EXISTS friend_recent AFTER INSERT ON friend_edges
WHEN NEW.state='pending' BEGIN
  INSERT OR REPLACE INTO friend_known VALUES(NEW.src,NEW.dst),(NEW.dst,NEW.src);
  DELETE FROM friend_known WHERE rowid IN
    (SELECT rowid FROM friend_known WHERE viewer=NEW.src ORDER BY rowid DESC LIMIT -1 OFFSET 500);
  DELETE FROM friend_known WHERE rowid IN
    (SELECT rowid FROM friend_known WHERE viewer=NEW.dst ORDER BY rowid DESC LIMIT -1 OFFSET 500);
END;
