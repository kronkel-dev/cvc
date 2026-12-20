-- Antigravity CLI 1.6.1: schema of conversation_summaries.db, structure only: generated from sqlite_master of the
-- database Antigravity CLI 1.6.1 keeps (opened with immutable=1). No rows were read or copied. The conversations_fts_*
-- shadow tables that FTS5 creates for the virtual table are left out, since creating the virtual table recreates them.
-- PRAGMA user_version = 3; the file header says WAL mode.
CREATE TABLE conversation_parents (conversation_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE `conversation_summaries` (`conversation_id` text,`title` text NOT NULL DEFAULT "",`preview` text NOT NULL DEFAULT "",`step_count` integer NOT NULL DEFAULT 0,`last_modified_time` datetime NOT NULL,`workspace_uris` text NOT NULL,`status` text NOT NULL DEFAULT "",`source` text NOT NULL DEFAULT "",`project_id` text NOT NULL DEFAULT "",`agent_name` text NOT NULL DEFAULT "",`parent_conversation_id` text NOT NULL DEFAULT "",`nesting_depth` integer NOT NULL DEFAULT 0,`battle_id` text NOT NULL DEFAULT "",`winning_conversation_id` text NOT NULL DEFAULT "",`not_fully_idle` numeric NOT NULL DEFAULT false,`killed` numeric NOT NULL DEFAULT false,`last_user_input_time` datetime NOT NULL,`last_user_input_step_index` integer NOT NULL DEFAULT -1,`app_data_dir` text NOT NULL DEFAULT "",`raw_summary` blob,`group_id` text NOT NULL DEFAULT "",PRIMARY KEY (`conversation_id`));
CREATE VIRTUAL TABLE conversations_fts USING fts5(
			conversation_id UNINDEXED,
			chunk_index UNINDEXED,
			chunk_first_step UNINDEXED,
			chunk_last_step UNINDEXED,
			last_modified_time UNINDEXED,
			step_count UNINDEXED,
			last_step_created_at UNINDEXED,
			archived UNINDEXED,
			user_step_byte_offsets UNINDEXED,
			agent_step_byte_offsets UNINDEXED,
			title,
			workspace,
			project,
			user_body,
			agent_body,
			tokenize = 'unicode61 remove_diacritics 2',
			prefix = '1 2 3'
		);
CREATE TABLE search_schema_version (
			version INTEGER PRIMARY KEY
		);
CREATE INDEX `idx_conversation_summaries_last_modified_time` ON `conversation_summaries`(`last_modified_time`);
CREATE INDEX `idx_conversation_summaries_last_user_input_time` ON `conversation_summaries`(`last_user_input_time`);
