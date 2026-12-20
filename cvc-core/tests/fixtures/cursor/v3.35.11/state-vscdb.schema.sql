-- Schema only, generated from sqlite_master of a database Cursor (Grok Build desktop) 3.35.11 created; no rows were read.
CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);
CREATE TABLE composerHeaders (composerId TEXT PRIMARY KEY, workspaceId TEXT, createdAt INTEGER, lastUpdatedAt INTEGER, isArchived INTEGER, isSubagent INTEGER, recency INTEGER, checkpointAt INTEGER, subagentTypeName TEXT, value TEXT);
CREATE TABLE cursorDiskKV (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);
CREATE TABLE remoteAgentHeaders (sessionId TEXT PRIMARY KEY, hostKey TEXT, updatedAtMs INTEGER, value TEXT);
CREATE INDEX idx_composerHeaders_0 ON composerHeaders (workspaceId, isSubagent, isArchived, recency);
CREATE INDEX idx_composerHeaders_1 ON composerHeaders (recency, composerId);
CREATE INDEX idx_remoteAgentHeaders_0 ON remoteAgentHeaders (hostKey, updatedAtMs);
