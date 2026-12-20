-- Schema only, generated from sqlite_master of a database Cursor (Grok Build desktop) 3.35.11 created; no rows were read.
CREATE TABLE ai_code_hashes (
        hash TEXT PRIMARY KEY,
        source TEXT NOT NULL,
        fileExtension TEXT,
        fileName TEXT,
        requestId TEXT,
        conversationId TEXT,
        timestamp INTEGER,
        model TEXT,
        createdAt INTEGER NOT NULL
      );
CREATE TABLE ai_deleted_files (
        gitPath TEXT NOT NULL,
        composerId TEXT,
        conversationId TEXT,
        model TEXT,
        deletedAt INTEGER NOT NULL,
        PRIMARY KEY (gitPath, deletedAt)
      );
CREATE TABLE conversation_summaries (
        conversationId TEXT PRIMARY KEY,
        title TEXT,
        tldr TEXT,
        overview TEXT,
        summaryBullets TEXT,
        model TEXT,
        mode TEXT,
        updatedAt INTEGER NOT NULL
      );
CREATE TABLE scored_commits (
        commitHash TEXT NOT NULL,
        branchName TEXT NOT NULL,
        scoredAt INTEGER NOT NULL, linesAdded INTEGER, linesDeleted INTEGER, tabLinesAdded INTEGER, tabLinesDeleted INTEGER, composerLinesAdded INTEGER, composerLinesDeleted INTEGER, humanLinesAdded INTEGER, humanLinesDeleted INTEGER, blankLinesAdded INTEGER, blankLinesDeleted INTEGER, commitMessage TEXT, commitDate TEXT, v1AiPercentage TEXT, v2AiPercentage TEXT,
        PRIMARY KEY (commitHash, branchName)
      );
CREATE TABLE tracked_file_content (
        gitPath TEXT PRIMARY KEY,
        content TEXT NOT NULL,
        conversationId TEXT,
        model TEXT,
        fileExtension TEXT,
        createdAt INTEGER NOT NULL
      );
CREATE TABLE tracking_state (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
      );
CREATE INDEX idx_ai_code_hashes_createdAt
      ON ai_code_hashes(createdAt)
    ;
CREATE INDEX idx_ai_deleted_files_deletedAt
      ON ai_deleted_files(deletedAt)
    ;
CREATE INDEX idx_conversation_summaries_updatedAt
      ON conversation_summaries(updatedAt)
    ;
CREATE INDEX idx_scored_commits_scoredAt
      ON scored_commits(scoredAt)
    ;
CREATE INDEX idx_tracked_file_content_createdAt
      ON tracked_file_content(createdAt)
    ;
